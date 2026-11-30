//! One validated display binding for an exam recording.

use crate::RecordingError;

/// Bounds of the display containing the controlled exam window.
///
/// Coordinates are compositor logical units on Wayland and root-image pixels
/// on X11. They are a selection hint only when the desktop has no primary.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "window geometry is needed only by Linux display selection"
    )
)]
pub struct DisplayHint {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl DisplayHint {
    /// Validates display bounds obtained from the native window toolkit.
    ///
    /// # Errors
    /// Returns [`RecordingError::Platform`] for empty or overflowing bounds.
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Result<Self, RecordingError> {
        if width <= 0
            || height <= 0
            || x.checked_add(width).is_none()
            || y.checked_add(height).is_none()
        {
            return Err(RecordingError::Platform(Some(std::io::Error::other(
                "invalid display bounds",
            ))));
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

/// Display identity chosen before connecting an active exam.
///
/// The binding is kept across recording retries; moving the exam window does
/// not silently change the captured monitor.
#[derive(Debug, Clone)]
pub struct CaptureSource {
    #[cfg(target_os = "linux")]
    pub(crate) output: String,
}

impl CaptureSource {
    /// Checks permission and receives a real image without saving it to disk.
    ///
    /// This blocks while opening the native backend and waiting up to five
    /// seconds for its first frame. Async callers must use a blocking worker.
    ///
    /// # Errors
    /// Returns [`RecordingError::Platform`] if capture is unavailable or no
    /// image arrives before the first-frame deadline.
    pub fn check(&self) -> Result<(), RecordingError> {
        crate::capture::probe(self)
    }

    /// Resolves the system primary display, using the window's output when the
    /// desktop has no primary-output designation.
    ///
    /// `window_display` must describe the controlled window's display as
    /// reported by its desktop toolkit. This performs blocking platform queries;
    /// async callers must use a blocking worker.
    ///
    /// # Errors
    /// Returns [`RecordingError::Platform`] when the session, display identity,
    /// permissions, or capture protocol cannot be verified.
    pub fn detect(window_display: Option<&DisplayHint>) -> Result<Self, RecordingError> {
        #[cfg(target_os = "linux")]
        {
            crate::capture::linux::detect(window_display).map(|output| Self { output })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = window_display;
            Ok(Self {})
        }
    }
}
