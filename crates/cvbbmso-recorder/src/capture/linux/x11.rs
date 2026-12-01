//! `XRandR` primary-output capture through MIT-SHM 1.2.

use std::{io, os::fd::AsRawFd, ptr::NonNull};

use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shm::ConnectionExt as _,
        xproto::{ImageFormat, ImageOrder},
    },
    rust_connection::RustConnection,
};

use crate::{RecordingError, capture::Frame};

pub(super) struct Desktop {
    pub(super) output_name: String,
    connection: RustConnection,
    root: u32,
    output: u32,
    crtc: u32,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    segment: u32,
    mapping: Mapping,
}

struct ActiveOutput {
    id: u32,
    crtc: u32,
    name: String,
    bounds: (i32, i32, i32, i32),
}

impl Desktop {
    pub(super) fn open(
        window_output: Option<&str>,
        prefer_primary: bool,
        window_hint: Option<&crate::DisplayHint>,
    ) -> Result<Self, RecordingError> {
        let (connection, screen_index) = x11rb::connect(None).map_err(failure)?;
        validate_pixels(&connection, screen_index)?;
        let root = connection.setup().roots[screen_index].root;
        let primary = connection
            .randr_get_output_primary(root)
            .map_err(failure)?
            .reply()
            .map_err(failure)?
            .output;
        let resources = connection
            .randr_get_screen_resources_current(root)
            .map_err(failure)?
            .reply()
            .map_err(failure)?;
        let mut active = Vec::new();
        for output in resources.outputs {
            let info = connection
                .randr_get_output_info(output, resources.config_timestamp)
                .map_err(failure)?
                .reply()
                .map_err(failure)?;
            if info.crtc != 0 {
                let geometry = connection
                    .randr_get_crtc_info(info.crtc, resources.config_timestamp)
                    .map_err(failure)?
                    .reply()
                    .map_err(failure)?;
                active.push(ActiveOutput {
                    id: output,
                    crtc: info.crtc,
                    name: String::from_utf8(info.name).map_err(failure)?,
                    bounds: (
                        i32::from(geometry.x),
                        i32::from(geometry.y),
                        i32::from(geometry.width),
                        i32::from(geometry.height),
                    ),
                });
            }
        }
        let chosen = active
            .iter()
            .find(|output| prefer_primary && output.id == primary)
            .or_else(|| {
                active
                    .iter()
                    .find(|output| Some(output.name.as_str()) == window_output)
            })
            .or_else(|| {
                window_hint.and_then(|hint| {
                    active
                        .iter()
                        .find(|output| output.bounds == (hint.x, hint.y, hint.width, hint.height))
                })
            })
            .or_else(|| {
                (prefer_primary && window_output.is_none() && active.len() == 1).then(|| &active[0])
            })
            .ok_or_else(|| failure("cannot determine the X11 recording display"))?;
        let (output, crtc, output_name) = (chosen.id, chosen.crtc, chosen.name.clone());
        let info = connection
            .randr_get_crtc_info(crtc, resources.config_timestamp)
            .map_err(failure)?
            .reply()
            .map_err(failure)?;
        let (width, height) = (info.width, info.height);
        if width == 0 || height == 0 {
            return Err(failure("empty X11 display"));
        }
        let length = usize::from(width)
            .checked_mul(usize::from(height))
            .and_then(|size| size.checked_mul(4))
            .ok_or_else(|| failure("X11 frame size overflow"))?;
        let (segment, mapping) = shared_mapping(&connection, length)?;
        Ok(Self {
            output_name,
            connection,
            root,
            output,
            crtc,
            x: info.x,
            y: info.y,
            width,
            height,
            segment,
            mapping,
        })
    }

    pub(super) fn next_frame(&mut self) -> Result<Frame, RecordingError> {
        let output = self
            .connection
            .randr_get_output_info(self.output, 0)
            .map_err(failure)?
            .reply()
            .map_err(failure)?;
        let geometry = self
            .connection
            .randr_get_crtc_info(self.crtc, 0)
            .map_err(failure)?
            .reply()
            .map_err(failure)?;
        if output.crtc != self.crtc
            || (geometry.x, geometry.y, geometry.width, geometry.height)
                != (self.x, self.y, self.width, self.height)
        {
            return Err(failure("captured X11 display layout changed"));
        }
        let reply = self
            .connection
            .shm_get_image(
                self.root,
                self.x,
                self.y,
                self.width,
                self.height,
                u32::MAX,
                u8::from(ImageFormat::Z_PIXMAP),
                self.segment,
                0,
            )
            .map_err(failure)?
            .reply()
            .map_err(failure)?;
        if usize::try_from(reply.size).map_err(failure)? != self.mapping.length {
            return Err(failure("unexpected X11 image size"));
        }
        // SAFETY: the mapping is live and sized for this complete image. The
        // synchronous reply finishes the server write; no new capture request
        // is issued until this copy is complete on the owning thread.
        let mut pixels = unsafe {
            std::slice::from_raw_parts(self.mapping.pointer.as_ptr(), self.mapping.length)
        }
        .to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        Ok(Frame {
            width: u32::from(self.width),
            height: u32::from(self.height),
            pixels,
        })
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.connection.shm_detach(self.segment);
        let _ = self.connection.flush();
    }
}

struct Mapping {
    pointer: NonNull<u8>,
    length: usize,
}

impl Mapping {
    fn new(fd: std::os::fd::RawFd, length: usize) -> Result<Self, RecordingError> {
        // SAFETY: fd is the server-provided shared-memory object, with the
        // requested nonzero length. This module owns and releases the mapping.
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if pointer == libc::MAP_FAILED {
            return Err(failure(io::Error::last_os_error()));
        }
        let pointer =
            NonNull::new(pointer.cast()).ok_or_else(|| failure("null shared-memory mapping"))?;
        Ok(Self { pointer, length })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this is the unchanged pointer and length returned by mmap;
        // the owning capture thread has stopped reading before dropping it.
        unsafe {
            libc::munmap(self.pointer.as_ptr().cast(), self.length);
        }
    }
}

fn shared_mapping(
    connection: &RustConnection,
    length: usize,
) -> Result<(u32, Mapping), RecordingError> {
    let version = connection
        .shm_query_version()
        .map_err(failure)?
        .reply()
        .map_err(failure)?;
    if (version.major_version, version.minor_version) < (1, 2) {
        return Err(failure("MIT-SHM 1.2 is required"));
    }
    let segment = connection.generate_id().map_err(failure)?;
    let shared = connection
        .shm_create_segment(segment, u32::try_from(length).map_err(failure)?, false)
        .map_err(failure)?
        .reply()
        .map_err(failure)?;
    let fd = shared.shm_fd;
    let mapping = Mapping::new(fd.as_raw_fd(), length)?;
    Ok((segment, mapping))
}

fn validate_pixels(connection: &RustConnection, screen_index: usize) -> Result<(), RecordingError> {
    let screen = &connection.setup().roots[screen_index];
    let format = connection
        .setup()
        .pixmap_formats
        .iter()
        .find(|format| format.depth == screen.root_depth)
        .ok_or_else(|| failure("missing screen pixel format"))?;
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|depth| &depth.visuals)
        .find(|visual| visual.visual_id == screen.root_visual)
        .ok_or_else(|| failure("missing root visual"))?;
    if format.bits_per_pixel != 32
        || connection.setup().image_byte_order != ImageOrder::LSB_FIRST
        || (visual.red_mask, visual.green_mask, visual.blue_mask)
            != (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
    {
        return Err(failure("unsupported X11 pixel layout"));
    }
    Ok(())
}

fn failure(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> RecordingError {
    RecordingError::Platform(Some(io::Error::other(error)))
}
