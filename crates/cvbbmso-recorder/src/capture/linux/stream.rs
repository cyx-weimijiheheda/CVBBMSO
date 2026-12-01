//! Keep native capture event loops progressing independently of sampling.

use crate::{
    RecordingError,
    capture::{Frame, FrameSlot},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

pub(super) struct Capture {
    slot: Arc<FrameSlot>,
    stop: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
}

impl Capture {
    pub(super) fn spawn(
        name: &str,
        consume: impl FnOnce(&Arc<FrameSlot>, Arc<AtomicBool>) -> Result<(), RecordingError>
        + Send
        + 'static,
    ) -> Result<Self, RecordingError> {
        let slot = Arc::new(FrameSlot::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (finished, done) = mpsc::channel();
        let target = Arc::clone(&slot);
        let stopping = Arc::clone(&stop);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                if let Err(error) = consume(&target, stopping) {
                    target.stop(error.to_string());
                }
                let _ = finished.send(());
            })
            .map_err(|error| RecordingError::Platform(Some(error)))?;
        Ok(Self { slot, stop, done })
    }

    pub(super) fn next(&self, timeout_ms: u32) -> Result<Option<Frame>, RecordingError> {
        self.slot.next(Duration::from_millis(u64::from(timeout_ms)))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}
