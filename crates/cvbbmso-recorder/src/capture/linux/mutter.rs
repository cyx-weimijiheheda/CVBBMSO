//! GNOME display identity and lifetime of a native Mutter screen-cast session.

use crate::RecordingError;
use futures_util::StreamExt;
use std::{collections::HashMap, io, sync::mpsc, time::Duration};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

type Properties = HashMap<String, OwnedVariant>;
type MonitorId = (String, String, String, String);
type Mode = (String, i32, i32, f64, f64, Vec<f64>, Properties);
type Monitor = (MonitorId, Vec<Mode>, Properties);
type LogicalMonitor = (i32, i32, f64, u32, bool, Vec<MonitorId>, Properties);
type DisplayState = (u32, Vec<Monitor>, Vec<LogicalMonitor>, Properties);

pub(super) fn detect(hint: Option<&crate::DisplayHint>) -> Result<String, RecordingError> {
    let runtime = runtime()?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), async {
            let connection = Connection::session().await.map_err(failure)?;
            let proxy = Proxy::new(
                &connection,
                "org.gnome.Mutter.DisplayConfig",
                "/org/gnome/Mutter/DisplayConfig",
                "org.gnome.Mutter.DisplayConfig",
            )
            .await
            .map_err(failure)?;
            let (_, _, logical, _): DisplayState =
                proxy.call("GetCurrentState", &()).await.map_err(failure)?;
            let primary = logical
                .iter()
                .find(|monitor| monitor.4)
                .and_then(|monitor| monitor.5.first())
                .map(|monitor| monitor.0.as_str());
            let name = primary
                .or_else(|| {
                    hint.and_then(|hint| {
                        logical
                            .iter()
                            .find(|monitor| (monitor.0, monitor.1) == (hint.x, hint.y))
                            .and_then(|monitor| monitor.5.first())
                            .map(|monitor| monitor.0.as_str())
                    })
                })
                .or_else(|| {
                    (logical.len() == 1)
                        .then(|| logical[0].5.first().map(|monitor| monitor.0.as_str()))
                        .flatten()
                })
                .filter(|name| {
                    logical
                        .iter()
                        .any(|monitor| monitor.5.iter().any(|monitor| monitor.0 == *name))
                })
                .ok_or_else(|| failure("cannot identify the primary GNOME monitor"))?;
            Ok(format!("mutter:{name}"))
        })
        .await
        .map_err(failure)?
    })
}

pub(super) struct Session {
    pub(super) node: u32,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    done: mpsc::Receiver<()>,
    closed: mpsc::Receiver<String>,
}

impl Session {
    pub(super) fn open(connector: &str) -> Result<Self, RecordingError> {
        let connector = connector.to_owned();
        let (ready, node) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let (closed, failures) = mpsc::channel();
        let (stop, stopping) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("cvbbmso-mutter".into())
            .spawn(move || {
                let result = runtime()
                    .and_then(|runtime| runtime.block_on(serve(&connector, &ready, stopping)));
                if let Err(error) = result {
                    let message = error.to_string();
                    let _ = ready.send(Err(message.clone()));
                    let _ = closed.send(message);
                }
                let _ = finished.send(());
            })
            .map_err(|error| RecordingError::Platform(Some(error)))?;
        let node = node
            .recv_timeout(Duration::from_secs(5))
            .map_err(failure)?
            .map_err(failure)?;
        Ok(Self {
            node,
            stop: Some(stop),
            done,
            closed: failures,
        })
    }

    pub(super) fn check(&self) -> Result<(), RecordingError> {
        match self.closed.try_recv() {
            Ok(error) => Err(failure(error)),
            Err(mpsc::TryRecvError::Empty) => Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => Err(failure("Mutter capture session ended")),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

async fn serve(
    connector: &str,
    ready: &mpsc::Sender<Result<u32, String>>,
    stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), RecordingError> {
    let connection = Connection::session().await.map_err(failure)?;
    let proxy = Proxy::new(
        &connection,
        "org.gnome.Mutter.ScreenCast",
        "/org/gnome/Mutter/ScreenCast",
        "org.gnome.Mutter.ScreenCast",
    )
    .await
    .map_err(failure)?;
    let path: OwnedObjectPath = tokio::time::timeout(
        Duration::from_secs(3),
        proxy.call("CreateSession", &(HashMap::<&str, Variant<'_>>::new(),)),
    )
    .await
    .map_err(failure)?
    .map_err(failure)?;
    let session = Proxy::new(
        &connection,
        "org.gnome.Mutter.ScreenCast",
        path,
        "org.gnome.Mutter.ScreenCast.Session",
    )
    .await
    .map_err(failure)?;
    let mut closed = session.receive_signal("Closed").await.map_err(failure)?;
    let path: OwnedObjectPath = session
        .call(
            "RecordMonitor",
            &(connector, HashMap::from([("cursor-mode", Variant::U32(0))])),
        )
        .await
        .map_err(failure)?;
    let stream = Proxy::new(
        &connection,
        "org.gnome.Mutter.ScreenCast",
        path,
        "org.gnome.Mutter.ScreenCast.Stream",
    )
    .await
    .map_err(failure)?;
    let mut added = stream
        .receive_signal("PipeWireStreamAdded")
        .await
        .map_err(failure)?;
    let _: () = session.call("Start", &()).await.map_err(failure)?;
    let announced = tokio::time::timeout(Duration::from_secs(3), added.next())
        .await
        .map_err(failure)?
        .ok_or_else(|| failure("Mutter omitted the PipeWire stream"))?;
    let (node,): (u32,) = announced.body().deserialize().map_err(failure)?;
    ready.send(Ok(node)).map_err(failure)?;
    let result = tokio::select! { _ = stop => Ok(()), _ = closed.next() => Err(failure("Mutter closed the screen-cast session")) };
    let stopped: Result<Result<(), zbus::Error>, _> =
        tokio::time::timeout(Duration::from_secs(2), session.call("Stop", &())).await;
    if result.is_ok() {
        stopped.map_err(failure)?.map_err(failure)?;
    }
    result
}

fn runtime() -> Result<tokio::runtime::Runtime, RecordingError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| RecordingError::Platform(Some(error)))
}
fn failure(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> RecordingError {
    RecordingError::Platform(Some(io::Error::other(error)))
}
