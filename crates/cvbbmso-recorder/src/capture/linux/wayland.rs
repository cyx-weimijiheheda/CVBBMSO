//! Output discovery and shared-memory capture on Wayland compositors.

use std::{
    collections::BTreeMap,
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::fs::FileExt,
    },
    time::{Duration, Instant},
};

use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool},
};
use wayland_protocols::{
    ext::{
        image_capture_source::v1::client::{
            ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
            ext_image_copy_capture_session_v1,
        },
    },
    xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1},
};
use wayland_protocols_plasma::{
    output_order::v1::client::kde_output_order_v1,
    screencast::v1::client::{zkde_screencast_stream_unstable_v1, zkde_screencast_unstable_v1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

use crate::{
    RecordingError,
    capture::{Frame, Rotation, rotate},
};

#[derive(Default)]
struct Output {
    proxy: Option<wl_output::WlOutput>,
    name: Option<String>,
    bounds: (i32, i32, i32, i32),
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent protocol synchronization and buffer flags"
)]
struct State {
    outputs: BTreeMap<u32, Output>,
    primary: Vec<String>,
    syncing: bool,
    shm: Option<wl_shm::WlShm>,
    xdg: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    wlr: Option<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1>,
    ext: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
    sources:
        Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,
    kwin: Option<zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1>,
    node: Option<u32>,
    width: u32,
    height: u32,
    stride: u32,
    format: Option<wl_shm::Format>,
    constraints: bool,
    ready: bool,
    inverted: bool,
    transform: u32,
    buffer: Option<wl_buffer::WlBuffer>,
    file: Option<File>,
    failure: Option<String>,
}

pub(super) struct Desktop {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    output: Option<wl_output::WlOutput>,
    session: Option<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1>,
    ext_frame: Option<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1>,
    wlr_frame: Option<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1>,
    kwin_stream: Option<zkde_screencast_stream_unstable_v1::ZkdeScreencastStreamUnstableV1>,
}

impl Desktop {
    pub(super) fn discover() -> Result<Self, RecordingError> {
        let connection = Connection::connect_to_env().map_err(failure)?;
        let queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut desktop = Self {
            connection,
            queue,
            state: State::default(),
            output: None,
            session: None,
            ext_frame: None,
            wlr_frame: None,
            kwin_stream: None,
        };
        desktop.sync()?;
        if let Some(manager) = &desktop.state.xdg {
            for (id, output) in &desktop.state.outputs {
                if let Some(output) = &output.proxy {
                    manager.get_xdg_output(output, &desktop.queue.handle(), *id);
                }
            }
            desktop.sync()?;
        }
        Ok(desktop)
    }

    pub(super) fn source(
        &self,
        hint: Option<&crate::DisplayHint>,
    ) -> Result<String, RecordingError> {
        let name = self
            .state
            .primary
            .first()
            .map(String::as_str)
            .or_else(|| {
                hint.and_then(|hint| {
                    self.state
                        .outputs
                        .values()
                        .find(|output| output.bounds == (hint.x, hint.y, hint.width, hint.height))
                        .and_then(|output| output.name.as_deref())
                })
            })
            .or_else(|| {
                (self.state.outputs.len() == 1)
                    .then(|| {
                        self.state
                            .outputs
                            .values()
                            .next()
                            .and_then(|output| output.name.as_deref())
                    })
                    .flatten()
            })
            .filter(|name| {
                self.state
                    .outputs
                    .values()
                    .any(|output| output.name.as_deref() == Some(name))
            })
            .ok_or_else(|| failure("cannot identify the exam display in this Wayland session"))?;
        let backend = if self.state.ext.is_some() && self.state.sources.is_some() {
            "ext"
        } else if self.state.wlr.is_some() {
            "wlr"
        } else if self.state.kwin.is_some() {
            "kwin"
        } else {
            return Err(failure("compositor has no native capture protocol"));
        };
        Ok(format!("{backend}:{name}"))
    }

    pub(super) fn open(source: &str) -> Result<Self, RecordingError> {
        let (backend, name) = source
            .split_once(':')
            .ok_or_else(|| failure("invalid Wayland source"))?;
        let mut desktop = Self::discover()?;
        let output = desktop
            .state
            .outputs
            .values()
            .find(|output| output.name.as_deref() == Some(name))
            .and_then(|output| output.proxy.clone())
            .ok_or_else(|| failure("captured Wayland output was removed"))?;
        let qh = desktop.queue.handle();
        match backend {
            "ext" => {
                let manager = desktop
                    .state
                    .ext
                    .as_ref()
                    .ok_or_else(|| failure("image-copy protocol disappeared"))?;
                let source = desktop
                    .state
                    .sources
                    .as_ref()
                    .ok_or_else(|| failure("output-source protocol disappeared"))?
                    .create_source(&output, &qh, ());
                desktop.session = Some(manager.create_session(
                    &source,
                    ext_image_copy_capture_manager_v1::Options::empty(),
                    &qh,
                    (),
                ));
                source.destroy();
            }
            "wlr" if desktop.state.wlr.is_some() => {}
            "kwin" => {
                let manager = desktop
                    .state
                    .kwin
                    .as_ref()
                    .ok_or_else(|| failure("KWin screen-cast permission is unavailable"))?;
                desktop.kwin_stream = Some(manager.stream_output(&output, 1, &qh, ()));
            }
            _ => return Err(failure("unsupported Wayland capture source")),
        }
        desktop.output = Some(output);
        desktop.connection.flush().map_err(failure)?;
        Ok(desktop)
    }

    pub(super) fn pipewire_node(&mut self) -> Result<u32, RecordingError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(node) = self.state.node {
                return Ok(node);
            }
            self.check()?;
            if Instant::now() >= deadline {
                return Err(failure("KWin did not provide a capture stream"));
            }
            self.pump(Duration::from_millis(50))?;
        }
    }

    pub(super) fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<Frame>, RecordingError> {
        self.check()?;
        let qh = self.queue.handle();
        if self.session.is_none() && self.wlr_frame.is_none() && self.kwin_stream.is_none() {
            let output = self
                .output
                .as_ref()
                .ok_or_else(|| failure("no capture output"))?;
            self.state.format = None;
            self.wlr_frame = Some(
                self.state
                    .wlr
                    .as_ref()
                    .ok_or_else(|| failure("no capture manager"))?
                    .capture_output(0, output, &qh, ()),
            );
        }
        self.pump(Duration::from_millis(u64::from(timeout_ms)))?;
        self.check()?;
        if let Some(session) = &self.session
            && self.state.constraints
            && self.ext_frame.is_none()
        {
            self.state.allocate(&qh)?;
            let frame = session.create_frame(&qh, ());
            frame.attach_buffer(
                self.state
                    .buffer
                    .as_ref()
                    .ok_or_else(|| failure("missing capture buffer"))?,
            );
            frame.damage_buffer(
                0,
                0,
                i32::try_from(self.state.width).map_err(failure)?,
                i32::try_from(self.state.height).map_err(failure)?,
            );
            frame.capture();
            self.ext_frame = Some(frame);
            self.connection.flush().map_err(failure)?;
        }
        if !self.state.ready {
            return Ok(None);
        }
        self.state.ready = false;
        let length = self.state.length()?;
        let mut bytes = vec![0; length];
        self.state
            .file
            .as_ref()
            .ok_or_else(|| failure("missing capture memory"))?
            .read_exact_at(&mut bytes, 0)
            .map_err(failure)?;
        let frame = compact(
            &bytes,
            self.state.width,
            self.state.height,
            self.state.stride,
            self.state
                .format
                .ok_or_else(|| failure("missing pixel format"))?,
            self.state.inverted,
            self.state.transform,
        )?;
        if let Some(frame) = self.ext_frame.take() {
            frame.destroy();
        }
        if let Some(frame) = self.wlr_frame.take() {
            frame.destroy();
        }
        if let Some(buffer) = self.state.buffer.take() {
            buffer.destroy();
        }
        self.state.file = None;
        Ok(Some(frame))
    }

    pub(super) fn check(&self) -> Result<(), RecordingError> {
        match &self.state.failure {
            Some(message) => Err(failure(message.clone())),
            None => Ok(()),
        }
    }

    pub(super) fn pump(&mut self, wait: Duration) -> Result<(), RecordingError> {
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(failure)?;
        self.connection.flush().map_err(failure)?;
        if let Some(guard) = self.queue.prepare_read() {
            let mut fd = libc::pollfd {
                fd: self.connection.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let millis = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
            // SAFETY: poll borrows one live descriptor for the bounded call and
            // writes only this stack-allocated pollfd.
            let result = unsafe { libc::poll(&raw mut fd, 1, millis) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(failure(error));
                }
            } else if result > 0 {
                guard.read().map_err(failure)?;
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(failure)?;
        self.check()
    }

    fn sync(&mut self) -> Result<(), RecordingError> {
        self.state.syncing = true;
        self.connection.display().sync(&self.queue.handle(), ());
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.state.syncing {
            if Instant::now() >= deadline {
                return Err(failure("Wayland display query timed out"));
            }
            self.pump(Duration::from_millis(50))?;
        }
        Ok(())
    }
}

impl State {
    fn length(&self) -> Result<usize, RecordingError> {
        let length = u64::from(self.stride) * u64::from(self.height);
        if self.width == 0
            || self.height == 0
            || u64::from(self.stride) < u64::from(self.width) * 4
            || length > 512 * 1024 * 1024
        {
            return Err(failure("invalid Wayland frame dimensions"));
        }
        usize::try_from(length).map_err(failure)
    }

    fn allocate(&mut self, qh: &QueueHandle<Self>) -> Result<(), RecordingError> {
        let length = self.length()?;
        let shm = self
            .shm
            .as_ref()
            .ok_or_else(|| failure("compositor has no shared-memory interface"))?;
        // SAFETY: the constant name is NUL-terminated; memfd_create has no
        // borrowed pointer after returning and creates an owned descriptor.
        let fd = unsafe { libc::memfd_create(c"cvbbmso-capture".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(failure(io::Error::last_os_error()));
        }
        // SAFETY: fd was just created and has exactly one owner.
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(u64::try_from(length).map_err(failure)?)
            .map_err(failure)?;
        let pool = shm.create_pool(
            file.as_fd(),
            i32::try_from(length).map_err(failure)?,
            qh,
            (),
        );
        let buffer = pool.create_buffer(
            0,
            i32::try_from(self.width).map_err(failure)?,
            i32::try_from(self.height).map_err(failure)?,
            i32::try_from(self.stride).map_err(failure)?,
            self.format
                .ok_or_else(|| failure("no supported shared-memory pixel format"))?,
            qh,
            (),
        );
        pool.destroy();
        self.file = Some(file);
        self.buffer = Some(buffer);
        Ok(())
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_output" => {
                    let proxy = registry.bind(name, version.min(4), qh, name);
                    state.outputs.insert(
                        name,
                        Output {
                            proxy: Some(proxy),
                            name: None,
                            bounds: (0, 0, 0, 0),
                        },
                    );
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "zxdg_output_manager_v1" => {
                    state.xdg = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "zwlr_screencopy_manager_v1" if version >= 3 => {
                    state.wlr = Some(registry.bind(name, 3, qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.ext = Some(registry.bind(name, 1, qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.sources = Some(registry.bind(name, 1, qh, ()));
                }
                "zkde_screencast_unstable_v1" => {
                    state.kwin = Some(registry.bind(name, screencast_version(version), qh, ()));
                }
                "kde_output_order_v1" => {
                    let _: kde_output_order_v1::KdeOutputOrderV1 = registry.bind(name, 1, qh, ());
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } if state.outputs.remove(&name).is_some() => {
                state.failure = Some("Wayland display topology changed".into());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.syncing = false;
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(output) = state.outputs.get_mut(id)
        {
            output.name = Some(name);
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(output) = state.outputs.get_mut(id) {
            match event {
                zxdg_output_v1::Event::Name { name } => output.name = Some(name),
                zxdg_output_v1::Event::LogicalPosition { x, y } => {
                    output.bounds.0 = x;
                    output.bounds.1 = y;
                }
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    output.bounds.2 = width;
                    output.bounds.3 = height;
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<kde_output_order_v1::KdeOutputOrderV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &kde_output_order_v1::KdeOutputOrderV1,
        event: kde_output_order_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kde_output_order_v1::Event::Output { output_name } = event {
            state.primary.push(output_name);
        }
    }
}

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        frame: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                state.format = format.into_result().ok();
                state.width = width;
                state.height = height;
                state.stride = stride;
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => match state.allocate(qh) {
                Ok(()) => {
                    if let Some(buffer) = &state.buffer {
                        frame.copy(buffer);
                    }
                }
                Err(error) => state.failure = Some(error.to_string()),
            },
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                state.inverted = flags
                    .into_result()
                    .is_ok_and(|flags| flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert));
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => {
                state.failure = Some("compositor rejected screen capture".into());
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.width = width;
                state.height = height;
                state.stride = width.checked_mul(4).unwrap_or(0);
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format:
                    WEnum::Value(
                        format @ (wl_shm::Format::Argb8888
                        | wl_shm::Format::Xrgb8888
                        | wl_shm::Format::Abgr8888
                        | wl_shm::Format::Xbgr8888),
                    ),
            } => {
                state.format = Some(format);
            }
            ext_image_copy_capture_session_v1::Event::Done => state.constraints = true,
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.failure = Some("capture source stopped".into());
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Ready => state.ready = true,
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                state.transform = match transform {
                    WEnum::Value(value) => u32::from(value),
                    WEnum::Unknown(value) => value,
                }
            }
            ext_image_copy_capture_frame_v1::Event::Failed { .. } => {
                state.failure = Some("compositor rejected image capture".into());
            }
            _ => {}
        }
    }
}

impl Dispatch<zkde_screencast_stream_unstable_v1::ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &zkde_screencast_stream_unstable_v1::ZkdeScreencastStreamUnstableV1,
        event: zkde_screencast_stream_unstable_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zkde_screencast_stream_unstable_v1::Event::Created { node } => state.node = Some(node),
            zkde_screencast_stream_unstable_v1::Event::Failed { error } => {
                state.failure = Some(error);
            }
            zkde_screencast_stream_unstable_v1::Event::Closed => {
                state.failure = Some("KWin capture closed".into());
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
delegate_noop!(State: ignore zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ignore ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ext_image_capture_source_v1::ExtImageCaptureSourceV1);
delegate_noop!(State: ignore zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1);

fn compact(
    bytes: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: wl_shm::Format,
    inverted: bool,
    transform: u32,
) -> Result<Frame, RecordingError> {
    if transform > 7 {
        return Err(failure("unknown capture buffer transform"));
    }
    let width_bytes = usize::try_from(u64::from(width) * 4).map_err(failure)?;
    let stride = usize::try_from(stride).map_err(failure)?;
    let rows = usize::try_from(height).map_err(failure)?;
    if stride < width_bytes
        || bytes.len()
            != stride
                .checked_mul(rows)
                .ok_or_else(|| failure("image size overflow"))?
    {
        return Err(failure("invalid shared-memory image layout"));
    }
    let swap = match format {
        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => false,
        wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => true,
        _ => return Err(failure("unsupported shared-memory pixel format")),
    };
    let mut pixels = Vec::with_capacity(width_bytes * rows);
    for y in 0..rows {
        let row = if inverted { rows - y - 1 } else { y };
        pixels.extend_from_slice(&bytes[row * stride..row * stride + width_bytes]);
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if swap {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    let rotation = match transform % 4 {
        0 => Rotation::None,
        1 => Rotation::Clockwise90,
        2 => Rotation::Half,
        _ => Rotation::Clockwise270,
    };
    let (mut pixels, width, height) = rotate(&pixels, width, height, rotation);
    if transform >= 4 {
        let columns = usize::try_from(width).map_err(failure)?;
        for row in pixels.chunks_exact_mut(columns * 4) {
            row.as_chunks_mut::<4>().0.reverse();
        }
    }
    Ok(Frame {
        width,
        height,
        pixels,
    })
}

fn failure(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> RecordingError {
    RecordingError::Platform(Some(io::Error::other(error)))
}

// KWin may advertise a newer protocol than the generated client understands.
// Binding it would allow events absent from our event decoder.
fn screencast_version(advertised: u32) -> u32 {
    advertised.min(zkde_screencast_unstable_v1::ZkdeScreencastUnstableV1::interface().version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kwin_six_negotiates_the_generated_protocol_version() {
        assert_eq!(screencast_version(6), 4);
        assert_eq!(screencast_version(1), 1);
    }
}
