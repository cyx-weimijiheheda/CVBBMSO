//! Software H.264 encoding independent of the display server and GPU driver.

use std::{io, time::Duration};

use openh264::{
    OpenH264API, Timestamp,
    encoder::{BitRate, EncoderConfig, FrameRate, IntraFramePeriod},
    formats::YUVSlices,
};

use super::Nv12Frame;
use crate::{
    RecordingError,
    container::{AvcConfig, Sample, annex_b_nals, length_prefixed, nal_type},
};

pub(crate) const DEFAULT_BITRATE: u32 = 4_000_000;

pub(crate) struct Encoder {
    inner: openh264::encoder::Encoder,
    config: AvcConfig,
    width: usize,
    height: usize,
    planar: Vec<u8>,
}

impl Encoder {
    pub(crate) fn open(
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self, RecordingError> {
        let blank = Nv12Frame::new(width, height)?;
        if fps == 0 || fps > 240 {
            return Err(failure("invalid encoding frame rate"));
        }
        #[allow(clippy::cast_precision_loss)]
        let frame_rate = FrameRate::from_hz(fps as f32);
        let options = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(frame_rate)
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 2));
        let mut inner =
            openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), options)
                .map_err(failure)?;
        let mut planar = vec![128; blank.as_bytes().len()];
        planar[..blank.luma_length].fill(16);
        let first = inner
            .encode(&planes(&planar, blank.width, blank.height))
            .map_err(failure)?
            .to_vec();
        let units = annex_b_nals(&first);
        let sequence = units
            .iter()
            .find(|unit| nal_type(unit) == 7)
            .ok_or_else(|| failure("missing SPS"))?;
        let picture = units
            .iter()
            .find(|unit| nal_type(unit) == 8)
            .ok_or_else(|| failure("missing PPS"))?;
        let config = AvcConfig::new(sequence.to_vec(), picture.to_vec())
            .map_err(failure)?
            .with_centered_chroma()
            .map_err(failure)?;
        inner.force_intra_frame();
        Ok(Self {
            inner,
            config,
            width: blank.width,
            height: blank.height,
            planar,
        })
    }

    pub(crate) fn force_keyframe(&mut self) {
        self.inner.force_intra_frame();
    }

    pub(crate) fn encode(
        &mut self,
        frame: &Nv12Frame,
        at: Duration,
    ) -> Result<Vec<Sample>, RecordingError> {
        if (frame.width, frame.height) != (self.width, self.height) {
            return Err(failure("encoder dimensions changed"));
        }
        let timestamp_ms = u64::try_from(at.as_millis()).map_err(failure)?;
        i64::try_from(timestamp_ms).map_err(failure)?;
        let luma = self.width * self.height;
        self.planar[..luma].copy_from_slice(&frame.bytes[..luma]);
        for (index, pair) in frame.bytes[luma..].as_chunks::<2>().0.iter().enumerate() {
            self.planar[luma + index] = pair[0];
            self.planar[luma + luma / 4 + index] = pair[1];
        }
        let bytes = self
            .inner
            .encode_at(
                &planes(&self.planar, self.width, self.height),
                Timestamp::from_millis(timestamp_ms),
            )
            .map_err(failure)?
            .to_vec();
        let data = length_prefixed(&annex_b_nals(&bytes)).map_err(failure)?;
        Ok(Sample::from_access_unit(&data, timestamp_ms, false)
            .map_err(failure)?
            .into_iter()
            .collect())
    }

    pub(crate) fn config(&self) -> AvcConfig {
        self.config.clone()
    }

    #[expect(
        clippy::unused_self,
        reason = "matches the stateful platform encoder boundary"
    )]
    pub(crate) fn flush(&mut self) -> Vec<Sample> {
        // OpenH264 emits each access unit synchronously and uses no B frames.
        Vec::new()
    }
}

fn planes(bytes: &[u8], width: usize, height: usize) -> YUVSlices<'_> {
    let luma = width * height;
    YUVSlices::new(
        (
            &bytes[..luma],
            &bytes[luma..luma + luma / 4],
            &bytes[luma + luma / 4..],
        ),
        (width, height),
        (width, width / 2, width / 2),
    )
}

fn failure(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> RecordingError {
    RecordingError::Encoder(Some(io::Error::other(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_decodable_keyframes_and_stable_segment_configuration() {
        let mut encoder = Encoder::open(64, 36, 5, DEFAULT_BITRATE).expect("encoder");
        let mut frame = Nv12Frame::new(64, 36).expect("frame");
        frame.convert_bgra(&vec![128; 64 * 36 * 4]).expect("pixels");
        let first = encoder.encode(&frame, Duration::ZERO).expect("encode");
        assert_eq!(first.len(), 1);
        assert!(first[0].is_idr().expect("IDR"));
        assert_eq!(first[0].timestamp_ms, 0);
        let next = Encoder::open(64, 36, 5, DEFAULT_BITRATE).expect("next encoder");
        assert_eq!(encoder.config(), next.config());
        encoder.force_keyframe();
        let forced = encoder
            .encode(&frame, Duration::from_millis(200))
            .expect("encode forced");
        assert!(forced[0].is_idr().expect("forced IDR"));
        assert_eq!(encoder.flush(), []);
    }
}
