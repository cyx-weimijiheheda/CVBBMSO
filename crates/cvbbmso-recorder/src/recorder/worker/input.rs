//! Sizes and prepares the captured BGRA image for the encoding track.

use std::io;

use crate::{RecordingError, capture::Frame, encode::Nv12Frame};

use super::encode_error;

const DEFAULT_HEIGHT: u32 = 360;
// The MP4 visual sample entry stores dimensions as u16.
const MAX_TRACK_DIMENSION: u32 = 65_534;
const BGRA_CHANNELS: usize = 4;

fn default_dimensions(source: (u32, u32)) -> (u32, u32) {
    let (width, height) = fit(source, (MAX_TRACK_DIMENSION, DEFAULT_HEIGHT));
    (width.next_multiple_of(2), height.next_multiple_of(2))
}

pub(super) struct VideoInput {
    source: (u32, u32),
    source_len: usize,
    pub(super) dimensions: (u32, u32),
    visible: (u32, u32),
    canvas: Vec<u8>,
    pub(super) nv12: Nv12Frame,
}

impl VideoInput {
    pub(super) fn new(
        frame: &Frame,
        sealed_dimensions: Option<(u32, u32)>,
    ) -> Result<Self, RecordingError> {
        let source = (frame.width, frame.height);
        let source_len = bgra_bytes(source)?;
        if frame.pixels.len() != source_len {
            return Err(encode_error("invalid BGRA buffer size"));
        }
        let dimensions = sealed_dimensions.unwrap_or_else(|| default_dimensions(source));
        let nv12 = Nv12Frame::new(dimensions.0, dimensions.1)?;
        let mut canvas = Vec::new();
        if source != dimensions {
            let bytes = bgra_bytes(dimensions)?;
            canvas.try_reserve_exact(bytes).map_err(io::Error::other)?;
            canvas.resize(bytes, 0);
        }
        Ok(Self {
            source,
            source_len,
            dimensions,
            visible: fit(source, dimensions),
            canvas,
            nv12,
        })
    }

    pub(super) fn convert(&mut self, frame: &Frame) -> Result<(), RecordingError> {
        if (frame.width, frame.height) != self.source {
            return Err(RecordingError::Platform(Some(io::Error::other(
                "primary display dimensions changed during capture",
            ))));
        }
        if frame.pixels.len() != self.source_len {
            return Err(encode_error("invalid BGRA buffer size"));
        }
        if self.canvas.is_empty() {
            return self.nv12.convert_bgra(&frame.pixels);
        }

        let (width, height) = (self.visible.0 as usize, self.visible.1 as usize);
        let (source_width, source_height) = (frame.width as usize, frame.height as usize);
        let source_stride = source_width * BGRA_CHANNELS;
        let canvas_stride = self.dimensions.0 as usize * BGRA_CHANNELS;
        let left = (self.dimensions.0 as usize - width) / 2 * BGRA_CHANNELS;
        let top = (self.dimensions.1 as usize - height) / 2;
        for (y, row) in self
            .canvas
            .chunks_exact_mut(canvas_stride)
            .skip(top)
            .take(height)
            .enumerate()
        {
            let target = &mut row[left..left + width * BGRA_CHANNELS];
            if self.visible == self.source {
                let start = y * source_stride;
                target.copy_from_slice(&frame.pixels[start..start + source_stride]);
            } else {
                let first_row = scale_edge(y, source_height, height);
                let next_row = scale_edge(y + 1, source_height, height);
                let rows = &frame.pixels[first_row * source_stride..next_row * source_stride];
                scale_row(rows, source_stride, target, width);
            }
        }
        self.nv12.convert_bgra(&self.canvas)
    }
}

/// Fits the image to the canvas without enlarging it. Ceil the non-limiting
/// axis to the next pixel so the caller can pad the same geometry on restart.
fn fit(source: (u32, u32), canvas: (u32, u32)) -> (u32, u32) {
    let (source_width, source_height) = (u64::from(source.0), u64::from(source.1));
    let width = source.0.min(canvas.0);
    let height = source.1.min(canvas.1);
    let scaled_width = source_width * u64::from(height);
    let scaled_height = source_height * u64::from(width);
    if scaled_width <= scaled_height {
        // Even rounded up, scaled_width / source_height is at most width.
        #[allow(clippy::cast_possible_truncation)]
        let fitted_width = scaled_width.div_ceil(source_height) as u32;
        (fitted_width, height)
    } else {
        // Even rounded up, scaled_height / source_width is at most height.
        #[allow(clippy::cast_possible_truncation)]
        let fitted_height = scaled_height.div_ceil(source_width) as u32;
        (width, fitted_height)
    }
}

fn scale_edge(edge: usize, source: usize, target: usize) -> usize {
    // The axes fit u32 and the edge is at most the nonzero target length.
    // The product fits u64, and the quotient is at most source.
    let scaled = edge as u64 * source as u64 / target as u64;
    #[allow(clippy::cast_possible_truncation)]
    let scaled = scaled as usize;
    scaled
}

/// Box filter over the source pixels that map to each output pixel.
fn scale_row(source: &[u8], stride: usize, target: &mut [u8], width: usize) {
    let rows = source.len() / stride;
    let source_width = stride / BGRA_CHANNELS;
    let (pixels, _) = target.as_chunks_mut::<BGRA_CHANNELS>();
    for (x, pixel) in pixels.iter_mut().enumerate() {
        let first = scale_edge(x, source_width, width);
        let next = scale_edge(x + 1, source_width, width);
        let mut sums = [0_u64; 3];
        for row in source.chunks_exact(stride) {
            let columns = &row[first * BGRA_CHANNELS..next * BGRA_CHANNELS];
            let (samples, _) = columns.as_chunks::<BGRA_CHANNELS>();
            for sample in samples {
                for (sum, channel) in sums.iter_mut().zip(sample) {
                    *sum += u64::from(*channel);
                }
            }
        }
        let count = ((next - first) * rows) as u64;
        for (channel, sum) in pixel.iter_mut().zip(sums) {
            // Only downscaling is allowed, so every box contains pixels.
            // Its rounded average is at most the largest u8 channel value.
            #[allow(clippy::cast_possible_truncation)]
            let average = ((sum + count / 2) / count) as u8;
            *channel = average;
        }
    }
}

fn bgra_bytes((width, height): (u32, u32)) -> Result<usize, RecordingError> {
    if width == 0 || height == 0 {
        return Err(encode_error("BGRA frame dimensions must be nonzero"));
    }
    let pixels = u64::from(width) * u64::from(height);
    // Leave room to sum and round all possible source pixels into one box.
    if pixels > u64::MAX / 256 {
        return Err(encode_error("BGRA frame size overflows"));
    }
    let length = isize::try_from(pixels * BGRA_CHANNELS as u64)
        .map_err(|_| encode_error("BGRA frame size overflows"))?;
    Ok(length.cast_unsigned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dimensions_fit_the_source_and_track() {
        for (source, expected) in [
            ((1920, 1080), (640, 360)),
            ((1080, 1920), (204, 360)),
            ((641, 481), (480, 360)),
            ((319, 239), (320, 240)),
            ((1, 1), (2, 2)),
            ((1, u32::MAX), (2, 360)),
            ((u32::MAX, 1), (65_534, 2)),
            ((u32::MAX, u32::MAX), (360, 360)),
        ] {
            assert_eq!(default_dimensions(source), expected);
        }
    }

    #[test]
    fn scale_edges_cover_the_source_with_nonempty_boxes() {
        let edges = (0..=3).map(|edge| scale_edge(edge, 8, 3));
        assert!(edges.eq([0, 2, 5, 8]));
        let largest_axis = u32::MAX as usize;
        assert_eq!(scale_edge(1, largest_axis, 1), largest_axis);
        assert_eq!(
            scale_edge(largest_axis, largest_axis, largest_axis),
            largest_axis
        );
    }

    #[test]
    fn rejects_invalid_source_dimensions_and_short_buffers() {
        for (width, height) in [(0, 1080), (1920, 0), (u32::MAX, u32::MAX), (1920, 1080)] {
            let frame = Frame {
                width,
                height,
                pixels: Vec::new(),
            };
            assert!(VideoInput::new(&frame, None).is_err());
        }
    }

    #[test]
    fn scales_with_a_box_filter_and_centers_a_small_image_without_upscaling() {
        let levels = [
            0, 255, 64, 64, 0, 255, 64, 64, 192, 192, 255, 255, 192, 192, 255, 255,
        ];
        let frame = Frame {
            width: 4,
            height: 4,
            pixels: levels.into_iter().flat_map(|level| [level; 4]).collect(),
        };
        let mut smaller = VideoInput::new(&frame, Some((2, 2))).expect("smaller track");
        smaller.convert(&frame).expect("scale BGRA");
        let (pixels, _) = smaller.canvas.as_chunks::<BGRA_CHANNELS>();
        let levels: Vec<_> = pixels.iter().map(|pixel| pixel[0]).collect();
        assert_eq!(levels, [128, 64, 192, 255]);

        let frame = Frame {
            width: 3,
            height: 1,
            pixels: vec![255; 12],
        };
        let mut larger = VideoInput::new(&frame, Some((6, 4))).expect("larger sealed track");
        larger.convert(&frame).expect("pad BGRA");
        let (luma, _) = larger.nv12.as_bytes().split_at(24);
        assert_eq!(&luma[..6], [16; 6]);
        assert_eq!(&luma[6..12], [16, 235, 235, 235, 16, 16]);
        assert_eq!(&luma[12..], [16; 12]);
    }
}
