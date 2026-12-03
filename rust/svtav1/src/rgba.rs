//! RGBA in, AVIF out — the shortest path from decoded pixels to a file.
//!
//! Everything else in this crate speaks planar 4:2:0 because that is what the
//! encoder codes. Callers arriving from a decoder (GIF, PNG, an MP4's video
//! track) have interleaved RGBA, and the conversion between the two is the
//! same handful of steps every time: BT.601 limited-range luma/chroma, 2x2
//! chroma averaging, and an alpha plane only when some pixel is not opaque.
//!
//! This module is that conversion plus the two entry points that use it, so a
//! caller converting an animation writes a loop over their decoder and one
//! call rather than a colour-space implementation.
//!
//! # Colour
//!
//! BT.601 limited range (Y 16..235, chroma 16..240), which is what
//! [`crate::avif::AvifEncoder`]'s default CICP describes. Set a different
//! colour space on the encoder and the SAMPLES here still carry BT.601
//! primaries — the CICP would then be describing something the samples are
//! not. Convert yourself and use the planar entry points if you need another
//! matrix.

use crate::avif::animation::{AnimationFrame, AnimationTiming, MonochromeAnimationFrame};
use crate::avif::{AvifEncoder, EncodeError};
use zenpixels::{AlphaMode, BitPacking, ChannelOrder, PixelView, SampleType};

/// One RGBA frame of an animation, and how long it is shown.
#[derive(Debug, Clone, Copy)]
pub struct RgbaFrame<'a> {
    /// Row-major RGBA8, tightly packed: `width * height * 4` bytes.
    pub rgba: &'a [u8],
    /// How long this frame shows, in milliseconds. Zero is treated as one
    /// millisecond — a zero-duration frame is not representable in a timed
    /// track, and silently dropping it would lose a frame of the animation.
    pub duration_ms: u32,
}

/// One packed animation frame backed by a borrowed [`zenpixels::PixelView`].
///
/// Accepts `SampleType::U8` with `BitPacking::Full` in `Rgb`, `Rgba`, `Bgr`,
/// `Bgra`, or `Gray` channel orders at any valid row stride.
#[derive(Debug, Clone)]
pub struct PixelAnimationFrame<'a> {
    pub pixels: PixelView<'a>,
    /// Display duration in milliseconds (clamped to at least 1 ms).
    pub duration_ms: u32,
}

/// The planar form of one frame.
struct Planar {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    alpha: Option<Vec<u8>>,
}

#[inline]
fn read_rgb_pixel(row: &[u8], col: usize, order: ChannelOrder) -> (i32, i32, i32, u8) {
    match order {
        ChannelOrder::Rgb => {
            let p = col * 3;
            (
                i32::from(row[p]),
                i32::from(row[p + 1]),
                i32::from(row[p + 2]),
                255,
            )
        }
        ChannelOrder::Rgba => {
            let p = col * 4;
            (
                i32::from(row[p]),
                i32::from(row[p + 1]),
                i32::from(row[p + 2]),
                row[p + 3],
            )
        }
        ChannelOrder::Bgr => {
            let p = col * 3;
            (
                i32::from(row[p + 2]),
                i32::from(row[p + 1]),
                i32::from(row[p]),
                255,
            )
        }
        ChannelOrder::Bgra => {
            let p = col * 4;
            (
                i32::from(row[p + 2]),
                i32::from(row[p + 1]),
                i32::from(row[p]),
                row[p + 3],
            )
        }
        ChannelOrder::Gray => {
            let g = i32::from(row[col]);
            (g, g, g, 255)
        }
        _ => unreachable!("validated by caller"),
    }
}

/// BT.601 limited-range RGB -> Y'CbCr with 2x2 chroma averaging, plus the
/// alpha plane when the image actually uses it.
///
/// Reads strided rows via `row_fn(row)` so both tightly packed RGBA slices and
/// strided [`PixelView`]s share a single path.
fn strided_to_planar<'a>(
    width: usize,
    height: usize,
    order: ChannelOrder,
    opaque_alpha: bool,
    row_fn: impl Fn(usize) -> &'a [u8],
) -> Planar {
    let mut y = vec![0u8; width * height];
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let mut u = vec![0u8; cw * ch];
    let mut v = vec![0u8; cw * ch];
    let mut any_transparent = false;

    for r in 0..height {
        let row = row_fn(r);
        for c in 0..width {
            let (pr, pg, pb, pa) = read_rgb_pixel(row, c, order);
            if !opaque_alpha {
                any_transparent |= pa != 255;
            }
            // BT.601: Y = 16 + (65.738 R + 129.057 G + 25.064 B) / 256.
            y[r * width + c] =
                (((66 * pr + 129 * pg + 25 * pb + 128) >> 8) + 16).clamp(0, 255) as u8;
        }
    }
    for cr in 0..ch {
        let row0 = row_fn((cr * 2).min(height - 1));
        let row1 = row_fn((cr * 2 + 1).min(height - 1));
        for cc in 0..cw {
            let (mut sr, mut sg, mut sb, mut n) = (0i32, 0i32, 0i32, 0i32);
            for row in [row0, row1] {
                for dx in 0..2 {
                    let col = (cc * 2 + dx).min(width - 1);
                    let (pr, pg, pb, _) = read_rgb_pixel(row, col, order);
                    sr += pr;
                    sg += pg;
                    sb += pb;
                    n += 1;
                }
            }
            let (r, g, b) = (sr / n, sg / n, sb / n);
            u[cr * cw + cc] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            v[cr * cw + cc] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
    let alpha = (any_transparent && !opaque_alpha).then(|| {
        let mut a = Vec::with_capacity(width * height);
        for r in 0..height {
            let row = row_fn(r);
            for c in 0..width {
                let (_, _, _, pa) = read_rgb_pixel(row, c, order);
                a.push(pa);
            }
        }
        a
    });
    Planar { y, u, v, alpha }
}

fn to_planar(rgba: &[u8], width: usize, height: usize) -> Planar {
    let row_bytes = width * 4;
    strided_to_planar(width, height, ChannelOrder::Rgba, false, |r| {
        &rgba[r * row_bytes..(r + 1) * row_bytes]
    })
}

impl AvifEncoder {
    /// Encode RGBA8 frames as an animated AVIF, ready to write to a file.
    ///
    /// Durations are milliseconds; the track runs at a 1000 Hz timescale so
    /// they are carried exactly rather than rounded into a coarser tick.
    ///
    /// ```no_run
    /// # use svtav1::{avif::AvifEncoder, rgba::RgbaFrame};
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let (w, h) = (64u32, 64u32);
    /// # let decoded: Vec<(Vec<u8>, u32)> = vec![];
    /// let frames: Vec<RgbaFrame> = decoded
    ///     .iter()
    ///     .map(|(rgba, ms)| RgbaFrame { rgba, duration_ms: *ms })
    ///     .collect();
    /// let avif = AvifEncoder::new().encode_rgba_animation(&frames, w, h)?;
    /// std::fs::write("out.avif", &avif)?;
    /// # Ok(()) }
    /// ```
    pub fn encode_rgba_animation(
        &self,
        frames: &[RgbaFrame<'_>],
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, EncodeError> {
        if frames.is_empty() {
            return Err(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "an animation needs at least one frame",
            });
        }
        let (w, h) = (width as usize, height as usize);
        let want = w.checked_mul(h).and_then(|n| n.checked_mul(4));
        let mut planes = Vec::with_capacity(frames.len());
        for f in frames {
            if want != Some(f.rgba.len()) {
                return Err(EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason: "every frame must be width * height * 4 bytes",
                });
            }
            planes.push(to_planar(f.rgba, w, h));
        }
        // An alpha track is per-SEQUENCE, not per-frame: if any frame uses
        // alpha they all carry a plane, or the track would be ragged.
        let any_alpha = planes.iter().any(|p| p.alpha.is_some());
        let opaque = vec![255u8; w * h];
        let anim: Vec<AnimationFrame<'_>> = planes
            .iter()
            .zip(frames)
            .map(|(p, f)| AnimationFrame {
                y: &p.y,
                u: &p.u,
                v: &p.v,
                y_stride: w,
                alpha: any_alpha.then(|| p.alpha.as_deref().unwrap_or(&opaque)),
                duration: f.duration_ms.max(1),
            })
            .collect();
        self.encode_animation_yuv420(&anim, width, height, AnimationTiming { timescale: 1000 })
    }

    /// Encode [`PixelAnimationFrame`]s (strided 8-bit `Rgb`, `Rgba`, `Bgr`,
    /// `Bgra`, or `Gray` [`zenpixels::PixelView`]s) into an animated AVIF.
    ///
    /// Durations are milliseconds (1000 Hz timescale). All-`Gray` inputs encode
    /// as monochrome (projecting transfer and range from `ColorSpace::Gray`);
    /// full-range color inputs convert via BT.601 limited range to 4:2:0 and
    /// signal matching BT.601 limited-range CICP (`matrix_coefficients = 6`,
    /// `full_range = false`) with primaries and transfer inherited from the
    /// frames' `ColorSpace`. Writes an alpha track only when a non-opaque pixel
    /// exists (respecting `AlphaMode::Opaque`). `AlphaMode::Premultiplied`,
    /// narrow-range RGB, and mixed frame color spaces are refused cleanly.
    pub fn encode_pixels_animation(
        &self,
        frames: &[PixelAnimationFrame<'_>],
    ) -> Result<Vec<u8>, EncodeError> {
        if frames.is_empty() {
            return Err(EncodeError::InvalidDimensions {
                width: 0,
                height: 0,
                reason: "an animation needs at least one frame",
            });
        }
        let width = frames[0].pixels.width();
        let height = frames[0].pixels.height();
        let first_color_no_alpha = frames[0]
            .pixels
            .format()
            .color()
            .clone()
            .with_alpha(AlphaMode::None);
        let first_color_cicp = frames[0].pixels.format().color().to_cicp_lossy();
        let mut all_gray = true;
        for f in frames {
            let v = &f.pixels;
            if v.width() != width || v.height() != height {
                return Err(EncodeError::InvalidDimensions {
                    width: v.width(),
                    height: v.height(),
                    reason: "all animation frames must have identical dimensions",
                });
            }
            let fmt = v.format();
            let layout = fmt.layout();
            if fmt.color().alpha() == AlphaMode::Premultiplied {
                return Err(EncodeError::UnsupportedConfig(
                    "encode_pixels_animation requires straight or opaque alpha (AlphaMode::Premultiplied is not supported)",
                ));
            }
            if fmt.color().clone().with_alpha(AlphaMode::None) != first_color_no_alpha {
                return Err(EncodeError::UnsupportedConfig(
                    "all animation frames must share the same color space, transfer, and signal range",
                ));
            }
            if layout.sample() != SampleType::U8
                || layout.packing().canonicalize(SampleType::U8) != BitPacking::Full
            {
                return Err(EncodeError::UnsupportedConfig(
                    "encode_pixels_animation requires SampleType::U8 with BitPacking::Full",
                ));
            }
            match layout.order() {
                ChannelOrder::Gray => {}
                ChannelOrder::Rgb | ChannelOrder::Rgba | ChannelOrder::Bgr | ChannelOrder::Bgra => {
                    if fmt.color().range() == Some(zenpixels::SignalRange::Narrow) {
                        return Err(EncodeError::UnsupportedConfig(
                            "encode_pixels_animation requires full-range RGB inputs; convert narrow-range RGB to full range first",
                        ));
                    }
                    all_gray = false;
                }
                _ => {
                    return Err(EncodeError::UnsupportedConfig(
                        "encode_pixels_animation supports Gray, Rgb, Rgba, Bgr, and Bgra channel orders",
                    ));
                }
            }
        }
        let (w, h) = (width as usize, height as usize);
        let base_cicp = self.cicp();
        if all_gray {
            let mono_cicp = match frames[0].pixels.format().color() {
                zenpixels::ColorSpace::Gray {
                    transfer, range, ..
                } => zenpixels::Cicp::new(
                    base_cicp.color_primaries,
                    transfer
                        .to_cicp()
                        .unwrap_or(base_cicp.transfer_characteristics),
                    base_cicp.matrix_coefficients,
                    *range == zenpixels::SignalRange::Full,
                ),
                other => match other.to_cicp_lossy() {
                    Some(projected) => zenpixels::Cicp::new(
                        projected.color_primaries,
                        projected.transfer_characteristics,
                        base_cicp.matrix_coefficients,
                        projected.full_range,
                    ),
                    None => base_cicp,
                },
            };
            let enc = self.clone().with_cicp(mono_cicp);
            let tight: Vec<Vec<u8>> = frames
                .iter()
                .map(|f| {
                    let mut buf = Vec::with_capacity(w * h);
                    for r in 0..height {
                        buf.extend_from_slice(f.pixels.row(r));
                    }
                    buf
                })
                .collect();
            let mono: Vec<MonochromeAnimationFrame<'_>> = tight
                .iter()
                .zip(frames)
                .map(|(y, f)| MonochromeAnimationFrame {
                    y,
                    y_stride: w,
                    alpha: None,
                    duration: f.duration_ms.max(1),
                })
                .collect();
            return enc.encode_animation_mono(
                &mono,
                width,
                height,
                AnimationTiming { timescale: 1000 },
            );
        }
        let mut planes = Vec::with_capacity(frames.len());
        for f in frames {
            let fmt = f.pixels.format();
            let order = fmt.layout().order();
            let opaque_alpha = fmt.color().alpha() == AlphaMode::Opaque;
            planes.push(strided_to_planar(w, h, order, opaque_alpha, |r| {
                f.pixels.row(r as u32)
            }));
        }
        let any_alpha = planes.iter().any(|p| p.alpha.is_some());
        let opaque = if any_alpha {
            vec![255u8; w * h]
        } else {
            Vec::new()
        };
        let anim: Vec<AnimationFrame<'_>> = planes
            .iter()
            .zip(frames)
            .map(|(p, f)| AnimationFrame {
                y: &p.y,
                u: &p.u,
                v: &p.v,
                y_stride: w,
                alpha: any_alpha.then(|| p.alpha.as_deref().unwrap_or(&opaque)),
                duration: f.duration_ms.max(1),
            })
            .collect();
        // `strided_to_planar` produces BT.601 limited-range YCbCr samples; match CICP to the samples.
        let (cp, tc) = first_color_cicp
            .map(|c| (c.color_primaries, c.transfer_characteristics))
            .unwrap_or((
                base_cicp.color_primaries,
                base_cicp.transfer_characteristics,
            ));
        let bt601_enc = self.clone().with_color_space(cp, tc, 6, false);
        bt601_enc.encode_animation_yuv420(&anim, width, height, AnimationTiming { timescale: 1000 })
    }
}
