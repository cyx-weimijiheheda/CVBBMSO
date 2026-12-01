//! Linux display capture, dispatched by the actual desktop session.

use super::Frame;
use crate::{CaptureSource, RecordingError};

mod mutter;
mod pipewire;
mod stream;
mod wayland;
mod x11;

pub(crate) struct Desktop(Backend);

enum Backend {
    X11(Box<x11::Desktop>),
    Copy(stream::Capture),
    Kwin {
        capture: stream::Capture,
        owner: Box<wayland::Desktop>,
    },
    Mutter {
        capture: stream::Capture,
        owner: mutter::Session,
    },
}

impl Desktop {
    pub(crate) fn open(fps: u32, source: &CaptureSource) -> Result<Self, RecordingError> {
        if source.output.starts_with("mutter:") {
            let owner = mutter::Session::open(source.output.trim_start_matches("mutter:"))?;
            return Ok(Self(Backend::Mutter {
                capture: pipewire::open(owner.node, fps)?,
                owner,
            }));
        }
        if source.output.starts_with("kwin:") {
            let mut owner = Box::new(wayland::Desktop::open(&source.output)?);
            let node = owner.pipewire_node()?;
            return Ok(Self(Backend::Kwin {
                capture: pipewire::open(node, fps)?,
                owner,
            }));
        }
        if source.output.starts_with("ext:") || source.output.starts_with("wlr:") {
            let output = source.output.clone();
            return stream::Capture::spawn("cvbbmso-wayland", move |slot, stop| {
                let mut desktop = wayland::Desktop::open(&output)?;
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    if let Some(frame) = desktop.next_frame(50)? {
                        slot.store(frame);
                    }
                }
                Ok(())
            })
            .map(Backend::Copy)
            .map(Self);
        }
        // DISPLAY commonly exists inside Wayland sessions. XWayland's root
        // image is not the compositor desktop and must never certify capture.
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland")
        {
            return Err(RecordingError::Platform(Some(std::io::Error::other(
                "Wayland capture requires a compositor source",
            ))));
        }
        x11::Desktop::open(Some(&source.output), false, None)
            .map(Box::new)
            .map(Backend::X11)
            .map(Self)
    }

    pub(crate) fn next_frame(&mut self, timeout_ms: u32) -> Result<Option<Frame>, RecordingError> {
        match &mut self.0 {
            Backend::X11(desktop) => desktop.next_frame().map(Some),
            Backend::Copy(desktop) => desktop.next(timeout_ms),
            Backend::Kwin { capture, owner } => {
                owner.pump(std::time::Duration::ZERO)?;
                capture.next(timeout_ms)
            }
            Backend::Mutter { capture, owner } => {
                owner.check()?;
                capture.next(timeout_ms)
            }
        }
    }
}

pub(crate) fn detect(window_output: Option<&crate::DisplayHint>) -> Result<String, RecordingError> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland")
    {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("GNOME"))
        {
            return mutter::detect(window_output);
        }
        return wayland::Desktop::discover()?.source(window_output);
    }
    let desktop = x11::Desktop::open(None, true, window_output)?;
    Ok(desktop.output_name.clone())
}
