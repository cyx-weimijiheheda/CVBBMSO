//! Thread-confined capture, encoding and segment rotation.

use std::{
    io,
    ops::ControlFlow,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cvbbmso_protocol::RecordingPolicy;
use time::OffsetDateTime;
use tokio::sync::oneshot;

use crate::{
    RecorderEvent, RecordingError,
    capture::{self, SampledFrame},
    container::{AvcConfig, MkvWriter, Sample},
    encode::Nv12Frame,
    store::{MAX_SEGMENT_BYTES, SegmentStore},
};

use super::events::Events;

mod input;

use input::VideoInput;

pub(super) struct Job {
    pub(super) source: Option<crate::CaptureSource>,
    pub(super) store: SegmentStore,
    pub(super) policy: RecordingPolicy,
    pub(super) events: Arc<Events>,
}

pub(super) struct Outcome {
    pub(super) store: SegmentStore,
    pub(super) result: Result<(), RecordingError>,
    pub(super) faulted: bool,
}

type FrameSink<'a> = dyn FnMut(SampledFrame) -> Result<ControlFlow<()>, RecordingError> + 'a;

impl Job {
    pub(super) fn platform(self, stop: &AtomicBool, ready: oneshot::Sender<()>) -> Outcome {
        let source = self.source.clone();
        self.run::<NativeEncoder>(stop, ready, |policy, stop, started, sink| {
            let source = source.as_ref().ok_or_else(|| {
                RecordingError::Platform(Some(io::Error::other(
                    "finalization-only recording cannot capture",
                )))
            })?;
            capture::run_started(policy, source, stop, started, sink)
        })
    }

    pub(super) fn run<E: VideoEncoder>(
        mut self,
        stop: &AtomicBool,
        ready: oneshot::Sender<()>,
        capture: impl FnOnce(
            RecordingPolicy,
            &AtomicBool,
            &mut dyn FnMut(),
            &mut FrameSink<'_>,
        ) -> Result<(), RecordingError>,
    ) -> Outcome {
        let mut started = false;
        let mut ready = Some(ready);
        let result = self.store.existing_video_layout().and_then(|layout| {
            let mut recording = Recording::<E> {
                store: &mut self.store,
                events: &self.events,
                policy: self.policy,
                layout,
                input: None,
                segment: None,
            };
            let captured = capture(
                self.policy,
                stop,
                &mut || {
                    if let Some(ready) = ready.take() {
                        started = true;
                        let _ = ready.send(());
                    }
                },
                &mut |frame| recording.sample(&frame),
            );
            // The runtime receives mid-session faults through its event stream.
            // Errors during startup or the requested final drain are returned
            // to the caller, which is already waiting for their outcome.
            if let Err(error) = captured {
                if started {
                    // A lost display does not invalidate already encoded frames.
                    // Encoder/storage faults must not publish a suspect segment.
                    let sealed = if matches!(&error, RecordingError::Platform(_)) {
                        recording.seal_segment()
                    } else {
                        Ok(())
                    };
                    stop.store(true, Ordering::Release);
                    recording.events.send(RecorderEvent::Fault(error));
                    sealed?;
                    return Ok(true);
                }
                return Err(error);
            }
            recording.seal_segment()?;
            Ok(false)
        });
        let faulted = !matches!(result, Ok(false));
        Outcome {
            store: self.store,
            result: result.map(|_| ()),
            faulted,
        }
    }
}

// Both platform adapters have this interface. Tests can drive the same roll
// and seal logic with an encoder whose asynchronous output is deterministic.
pub(super) trait VideoEncoder: Sized {
    fn open(width: u32, height: u32, fps: u32) -> Result<Self, RecordingError>;
    fn force_keyframe(&mut self) -> Result<(), RecordingError>;
    fn encode(&mut self, frame: &Nv12Frame, at: Duration) -> Result<Vec<Sample>, RecordingError>;
    fn flush(&mut self) -> Result<Vec<Sample>, RecordingError>;
    fn config(&self) -> Result<AvcConfig, RecordingError>;
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(super) type NativeEncoder = crate::encode::Encoder;

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
impl VideoEncoder for NativeEncoder {
    fn open(width: u32, height: u32, fps: u32) -> Result<Self, RecordingError> {
        Self::open(width, height, fps, crate::encode::DEFAULT_BITRATE)
    }

    fn force_keyframe(&mut self) -> Result<(), RecordingError> {
        #[cfg(target_os = "linux")]
        {
            self.force_keyframe();
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        self.force_keyframe()
    }

    fn encode(&mut self, frame: &Nv12Frame, at: Duration) -> Result<Vec<Sample>, RecordingError> {
        self.encode(frame, at)
    }

    fn flush(&mut self) -> Result<Vec<Sample>, RecordingError> {
        #[cfg(target_os = "linux")]
        {
            Ok(self.flush())
        }
        #[cfg(not(target_os = "linux"))]
        self.flush()
    }

    fn config(&self) -> Result<AvcConfig, RecordingError> {
        #[cfg(target_os = "linux")]
        {
            Ok(self.config())
        }
        #[cfg(not(target_os = "linux"))]
        self.config()
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
enum NativeEncoder {}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl VideoEncoder for NativeEncoder {
    fn open(_width: u32, _height: u32, _fps: u32) -> Result<Self, RecordingError> {
        Err(RecordingError::Encoder(None))
    }

    fn force_keyframe(&mut self) -> Result<(), RecordingError> {
        match *self {}
    }

    fn encode(&mut self, _frame: &Nv12Frame, _at: Duration) -> Result<Vec<Sample>, RecordingError> {
        match *self {}
    }

    fn flush(&mut self) -> Result<Vec<Sample>, RecordingError> {
        match *self {}
    }

    fn config(&self) -> Result<AvcConfig, RecordingError> {
        match *self {}
    }
}

type VideoLayout = (u32, u32, AvcConfig);

struct Recording<'a, E> {
    store: &'a mut SegmentStore,
    events: &'a Arc<Events>,
    policy: RecordingPolicy,
    layout: Option<VideoLayout>,
    input: Option<VideoInput>,
    segment: Option<Segment<E>>,
}

impl<E: VideoEncoder> Recording<'_, E> {
    fn sample(&mut self, sample: &SampledFrame) -> Result<ControlFlow<()>, RecordingError> {
        let sampled_at = OffsetDateTime::now_utc();
        let duration = Duration::from_secs(u64::from(self.policy.segment_duration_secs));
        if self
            .segment
            .as_ref()
            .is_some_and(|segment| sample.elapsed.saturating_sub(segment.origin) >= duration)
        {
            self.seal_segment()?;
        }

        let frame = &sample.frame;
        if self.input.is_none() {
            let dimensions = self
                .layout
                .as_ref()
                .map(|&(width, height, _)| (width, height));
            self.input = Some(VideoInput::new(frame, dimensions)?);
        }
        let Some(input) = self.input.as_mut() else {
            return Err(encode_error("missing encoder input"));
        };
        input.convert(frame)?;
        if self.segment.is_none() {
            let (width, height) = input.dimensions;
            let mut encoder = E::open(width, height, self.policy.fps)?;
            encoder.force_keyframe()?;
            self.segment = Some(Segment {
                encoder,
                dimensions: (width, height),
                origin: sample.elapsed,
                start_at: sampled_at,
                end_at: sampled_at,
                writer: None,
                buffered: 0,
            });
        }
        let Some(segment) = &mut self.segment else {
            return Err(encode_error("missing active segment"));
        };
        let relative = sample.elapsed.saturating_sub(segment.origin);
        let samples = segment.encoder.encode(&input.nv12, relative)?;
        segment.push(samples, &mut self.layout)?;
        segment.end_at = segment.end_at.max(sampled_at);
        Ok(ControlFlow::Continue(()))
    }

    fn seal_segment(&mut self) -> Result<(), RecordingError> {
        if let Some(mut segment) = self.segment.take() {
            let drained = segment.encoder.flush()?;
            segment.push(drained, &mut self.layout)?;
            let writer = segment
                .writer
                .ok_or_else(|| encode_error("encoder produced no samples"))?;
            let bytes = writer.finish().map_err(container_error)?;
            let meta = self
                .store
                .write_segment(&bytes, segment.start_at, segment.end_at)?;
            self.events.send(RecorderEvent::SegmentFinalized(meta));
        }
        Ok(())
    }
}

struct Segment<E> {
    encoder: E,
    dimensions: (u32, u32),
    origin: Duration,
    start_at: OffsetDateTime,
    end_at: OffsetDateTime,
    writer: Option<MkvWriter>,
    buffered: u64,
}

impl<E: VideoEncoder> Segment<E> {
    fn push(
        &mut self,
        samples: Vec<Sample>,
        layout: &mut Option<VideoLayout>,
    ) -> Result<(), RecordingError> {
        for sample in samples {
            let (width, height) = self.dimensions;
            let writer = match &mut self.writer {
                Some(writer) => writer,
                slot => {
                    if !sample.is_idr().map_err(container_error)? {
                        return Err(encode_error("segment does not begin with an IDR frame"));
                    }
                    let config = self.encoder.config()?;
                    match layout {
                        Some((_, _, expected)) if *expected != config => {
                            return Err(encode_error(
                                "AVC configuration disagrees with the sealed recording",
                            ));
                        }
                        Some(_) => {}
                        None => *layout = Some((width, height, config.clone())),
                    }
                    slot.insert(MkvWriter::new(config, width, height))
                }
            };
            // Budget each packet and its container overhead before retaining it.
            self.buffered = self.buffered.saturating_add(sample.data.len() as u64 + 32);
            if self.buffered > MAX_SEGMENT_BYTES {
                return Err(encode_error("encoded segment exceeds the buffering limit"));
            }
            writer.push(sample).map_err(container_error)?;
        }
        Ok(())
    }
}

fn encode_error(message: &'static str) -> RecordingError {
    RecordingError::Encoder(Some(io::Error::new(io::ErrorKind::InvalidData, message)))
}

fn container_error(error: crate::container::ContainerError) -> RecordingError {
    RecordingError::Encoder(Some(io::Error::new(io::ErrorKind::InvalidData, error)))
}
