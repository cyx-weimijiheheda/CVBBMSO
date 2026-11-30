//! `PipeWire` raw-video consumer owned by one compositor capture session.

use crate::{
    RecordingError,
    capture::{Frame, FrameSlot},
};
use pipewire::{self as pw, properties::properties, spa};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) fn open(node: u32, fps: u32) -> Result<super::stream::Capture, RecordingError> {
    super::stream::Capture::spawn("cvbbmso-pipewire", move |slot, stop| {
        consume(node, fps, slot, stop)
    })
}

struct Video {
    format: spa::param::video::VideoInfoRaw,
    slot: Arc<FrameSlot>,
}

fn consume(
    node: u32,
    fps: u32,
    slot: &Arc<FrameSlot>,
    stop: Arc<AtomicBool>,
) -> Result<(), RecordingError> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(failure)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(failure)?;
    let core = context.connect_rc(None).map_err(failure)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "CVBBMSO screen recording",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(failure)?;
    let video = Video {
        format: spa::param::video::VideoInfoRaw::default(),
        slot: Arc::clone(slot),
    };
    let _listener = stream
        .add_local_listener_with_user_data(video)
        .state_changed(|_, video, old, new| {
            if let pw::stream::StreamState::Error(error) = new {
                video.slot.stop(error.clone());
            } else if matches!(
                old,
                pw::stream::StreamState::Streaming | pw::stream::StreamState::Paused
            ) && matches!(new, pw::stream::StreamState::Unconnected)
            {
                video.slot.stop("PipeWire capture disconnected".into());
            }
        })
        .param_changed(|_, video, id, param| {
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Some(param) = param
                && let Err(error) = video.format.parse(param)
            {
                video
                    .slot
                    .stop(format!("invalid PipeWire video format: {error}"));
            }
        })
        .process(|stream, video| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(data) = buffer.datas_mut().first_mut() else {
                video.slot.stop("PipeWire returned no image plane".into());
                return;
            };
            let (offset, size, stride) = (
                data.chunk().offset(),
                data.chunk().size(),
                data.chunk().stride(),
            );
            if size == 0 {
                return;
            }
            let Some(bytes) = data.data() else {
                video
                    .slot
                    .stop("PipeWire did not map a CPU-readable image".into());
                return;
            };
            match image(bytes, offset, size, stride, &video.format) {
                Ok(frame) => video.slot.store(frame),
                Err(error) => video.slot.stop(error.to_string()),
            }
        })
        .register()
        .map_err(failure)?;
    let bytes = format_params(fps)?;
    let pod = spa::pod::Pod::from_bytes(&bytes)
        .ok_or_else(|| failure("invalid video negotiation pod"))?;
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut [pod],
        )
        .map_err(failure)?;
    let stopping_loop = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stop.load(Ordering::Acquire) {
            stopping_loop.quit();
        }
    });
    timer
        .update_timer(
            Some(Duration::from_millis(50)),
            Some(Duration::from_millis(50)),
        )
        .into_result()
        .map_err(failure)?;
    mainloop.run();
    Ok(())
}

fn format_params(fps: u32) -> Result<Vec<u8>, RecordingError> {
    let object = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: fps, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: fps, denom: 1 }
        )
    );
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map_err(failure)?
    .0
    .into_inner();
    Ok(bytes)
}

fn image(
    bytes: &[u8],
    offset: u32,
    size: u32,
    stride: i32,
    format: &spa::param::video::VideoInfoRaw,
) -> Result<Frame, RecordingError> {
    let width = format.size().width;
    let height = format.size().height;
    let row = usize::try_from(u64::from(width) * 4).map_err(failure)?;
    let stride = usize::try_from(stride).map_err(failure)?;
    let rows = usize::try_from(height).map_err(failure)?;
    let length = row
        .checked_mul(rows)
        .filter(|size| *size > 0 && *size <= 512 * 1024 * 1024)
        .ok_or_else(|| failure("invalid PipeWire image dimensions"))?;
    let offset = usize::try_from(offset).map_err(failure)?;
    let size = usize::try_from(size).map_err(failure)?;
    let end = offset
        .checked_add(size)
        .ok_or_else(|| failure("PipeWire image offset overflow"))?;
    let bytes = bytes
        .get(offset..end)
        .ok_or_else(|| failure("PipeWire image exceeds mapped buffer"))?;
    let needed = stride
        .checked_mul(rows.saturating_sub(1))
        .and_then(|length| length.checked_add(row))
        .ok_or_else(|| failure("PipeWire stride overflow"))?;
    if stride < row || bytes.len() < needed {
        return Err(failure("PipeWire image has a short stride or plane"));
    }
    let swap = match format.format() {
        spa::param::video::VideoFormat::BGRx | spa::param::video::VideoFormat::BGRA => false,
        spa::param::video::VideoFormat::RGBx | spa::param::video::VideoFormat::RGBA => true,
        _ => return Err(failure("unsupported PipeWire video format")),
    };
    let mut pixels = Vec::with_capacity(length);
    for y in 0..rows {
        pixels.extend_from_slice(&bytes[y * stride..y * stride + row]);
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if swap {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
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
