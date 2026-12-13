//! RGBA in, AVIF out — the shortest path from decoded pixels to a file.
//!
//! Converts full-range RGB to BT.601 limited-range 4:2:0 with 2×2 chroma
//! averaging. Color primaries and transfer come from the pixel format when
//! available. Alpha is omitted when all pixels are opaque.

use crate::At;
use crate::avif::animation::{AnimationFrame, AnimationTiming, MonochromeAnimationFrame};
use crate::avif::{AvifEncoder, EncodeError, StillInputFormat, buffer_error, mux_error};
use enough::{Stop, Unstoppable};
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

fn check_stop(stop: &dyn Stop) -> Result<(), At<EncodeError>> {
    stop.check()
        .map_err(|reason| whereat::at!(EncodeError::Cancelled(reason)))
}

fn plane_capacity(len: usize) -> Result<Vec<u8>, At<EncodeError>> {
    let mut plane = Vec::new();
    plane.try_reserve_exact(len).map_err(|_| {
        whereat::at!(EncodeError::Pipeline(
            svtav1_types::EncodeError::AllocFailed {
                requested_bytes: len as u64,
                context: "packed AVIF conversion plane",
            }
        ))
    })?;
    Ok(plane)
}

fn packed_order(view: &PixelView<'_>) -> Result<ChannelOrder, At<EncodeError>> {
    let format = view.format();
    let layout = format.layout();
    if layout.sample() != SampleType::U8
        || layout.packing().canonicalize(SampleType::U8) != BitPacking::Full
    {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "packed AVIF requires SampleType::U8 with BitPacking::Full",
        )));
    }
    if format.color().alpha() == AlphaMode::Premultiplied {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "packed AVIF requires straight or opaque alpha",
        )));
    }
    match layout.order() {
        ChannelOrder::Gray => Ok(ChannelOrder::Gray),
        order @ (ChannelOrder::Rgb
        | ChannelOrder::Rgba
        | ChannelOrder::Bgr
        | ChannelOrder::Bgra) => {
            if format.color().range() == Some(zenpixels::SignalRange::Narrow) {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "packed AVIF requires full-range RGB inputs",
                )));
            }
            Ok(order)
        }
        _ => Err(whereat::at!(EncodeError::UnsupportedConfig(
            "packed AVIF supports Gray, Rgb, Rgba, Bgr, and Bgra channel orders",
        ))),
    }
}

fn mono_cicp(base: zenpixels::Cicp, color: &zenpixels::ColorSpace) -> zenpixels::Cicp {
    match color {
        zenpixels::ColorSpace::Gray {
            transfer, range, ..
        } => zenpixels::Cicp::new(
            base.color_primaries,
            transfer.to_cicp().unwrap_or(base.transfer_characteristics),
            base.matrix_coefficients,
            *range == zenpixels::SignalRange::Full,
        ),
        other => match other.to_cicp_lossy() {
            Some(projected) => zenpixels::Cicp::new(
                projected.color_primaries,
                projected.transfer_characteristics,
                base.matrix_coefficients,
                projected.full_range,
            ),
            None => base,
        },
    }
}

fn bt601_cicp(base: zenpixels::Cicp, color: Option<zenpixels::Cicp>) -> zenpixels::Cicp {
    let color = color.unwrap_or(base);
    zenpixels::Cicp::new(
        color.color_primaries,
        color.transfer_characteristics,
        6,
        false,
    )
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
    stop: &dyn Stop,
    row_fn: impl Fn(usize) -> &'a [u8],
) -> Result<Planar, At<EncodeError>> {
    let mut y = plane_capacity(width * height)?;
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let mut u = plane_capacity(cw * ch)?;
    let mut v = plane_capacity(cw * ch)?;
    let mut any_transparent = false;

    for r in 0..height {
        check_stop(stop)?;
        let row = row_fn(r);
        for c in 0..width {
            let (pr, pg, pb, pa) = read_rgb_pixel(row, c, order);
            if !opaque_alpha {
                any_transparent |= pa != 255;
            }
            // BT.601: Y = 16 + (65.738 R + 129.057 G + 25.064 B) / 256.
            y.push((((66 * pr + 129 * pg + 25 * pb + 128) >> 8) + 16).clamp(0, 255) as u8);
        }
    }
    for cr in 0..ch {
        check_stop(stop)?;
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
            u.push((((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8);
            v.push((((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8);
        }
    }
    let alpha = if any_transparent {
        let mut a = plane_capacity(width * height)?;
        for r in 0..height {
            check_stop(stop)?;
            let row = row_fn(r);
            for c in 0..width {
                let (_, _, _, pa) = read_rgb_pixel(row, c, order);
                a.push(pa);
            }
        }
        Some(a)
    } else {
        None
    };
    Ok(Planar { y, u, v, alpha })
}

fn to_planar(rgba: &[u8], width: usize, height: usize) -> Result<Planar, At<EncodeError>> {
    let row_bytes = width * 4;
    strided_to_planar(
        width,
        height,
        ChannelOrder::Rgba,
        false,
        &Unstoppable,
        |r| &rgba[r * row_bytes..(r + 1) * row_bytes],
    )
}

impl AvifEncoder {
    /// Encode tightly packed, straight-alpha sRGB RGBA8 as a still AVIF file.
    /// The byte slice must contain exactly `width * height * 4` bytes.
    pub fn encode_rgba(
        &self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected != Some(rgba.len()) {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "an RGBA image must contain width * height * 4 bytes",
            }));
        }
        let view = PixelView::from_bytes(rgba, width, height, &zenpixels::formats::RGBA8_SRGB)
            .map_err(buffer_error)?;
        self.encode_pixels(&view)
    }

    /// Encode a packed pixel view as a still AVIF file.
    ///
    /// Supports strided 8-bit Gray and full-range RGB, RGBA, BGR, and BGRA.
    /// RGB converts to BT.601 limited-range 4:2:0. An alpha auxiliary image
    /// encodes straight alpha losslessly and is omitted for opaque inputs.
    /// Use planar encoding to preserve source RGB samples losslessly.
    pub fn encode_pixels(&self, view: &PixelView<'_>) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_pixels_with_stop(view, &Unstoppable)
    }

    /// Encode a packed still AVIF with call-scoped cancellation and progress.
    ///
    /// The pulse counts one unit for the completed AVIF, including any alpha
    /// image. Its caller owns completion. An owned encoder stop also applies.
    pub fn encode_pixels_with_pulse(
        &self,
        view: &PixelView<'_>,
        pulse: &dyn how_far::Pulse,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let encoded = self.encode_pixels_with_stop(view, pulse)?;
        Self::step_still_pulse(pulse)?;
        Ok(encoded)
    }

    /// Encode a still AVIF with a borrowed stop, polled during conversion
    /// and encoding. An owned stop installed on the encoder also applies.
    pub fn encode_pixels_with_stop(
        &self,
        view: &PixelView<'_>,
        stop: &dyn Stop,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let active_stop = self.packed_stop(stop);
        check_stop(&active_stop)?;
        let (width, height) = (view.width(), view.height());
        let order = packed_order(view)?;
        let monochrome = order == ChannelOrder::Gray;
        let input = if monochrome {
            StillInputFormat::Monochrome
        } else {
            StillInputFormat::Yuv420
        };
        if self.bit_depth() != 8 || (!monochrome && self.lossless()) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "packed AVIF requires 8-bit output and RGB conversion cannot be lossless",
            )));
        }
        let color = view.format().color();
        let cicp = if monochrome {
            mono_cicp(self.cicp(), color)
        } else {
            bt601_cicp(self.cicp(), color.to_cicp_lossy())
        };
        self.validate_still_input(width, height, input, cicp)?;
        let (encoded, alpha) = if monochrome {
            let packed;
            let (samples, stride) = if let Some(strided) = view.as_strided() {
                strided
            } else {
                let mut rows = plane_capacity(width as usize * height as usize)?;
                for row in view.rows() {
                    check_stop(&active_stop)?;
                    rows.extend_from_slice(row);
                }
                packed = rows;
                (packed.as_slice(), width as usize)
            };
            let gray = zenpixels::PlaneView::new(
                samples,
                width,
                height,
                if height == 1 { width as usize } else { stride },
                zenpixels::PlaneFormat::new(zenpixels::PlaneRole::Y, SampleType::U8),
            )
            .map_err(buffer_error)?;
            let planar =
                zenpixels::PlanarView::new(width, height, &[gray]).map_err(buffer_error)?;
            let encoded = self
                .clone()
                .with_cicp(cicp)
                .encode_planar_with_stop(&planar, stop)?;
            (encoded, None)
        } else {
            let p = strided_to_planar(
                width as usize,
                height as usize,
                order,
                color.alpha() == AlphaMode::Opaque,
                &active_stop,
                |r| view.row(r as u32),
            )?;
            let frame = AnimationFrame {
                y: &p.y,
                u: &p.u,
                v: &p.v,
                y_stride: width as usize,
                alpha: None,
                duration: 1,
            };
            let planar = frame.as_planar_view(width, height)?;
            let encoded = self
                .clone()
                .with_cicp(cicp)
                .encode_planar_with_stop(&planar, stop)?;
            let alpha = if let Some(samples) = &p.alpha {
                let frame = MonochromeAnimationFrame {
                    y: samples,
                    y_stride: width as usize,
                    alpha: None,
                    duration: 1,
                };
                let planar = frame.as_planar_view(width, height)?;
                Some(
                    AvifEncoder::new()
                        .with_speed(crate::avif::Speed::FASTEST)
                        .with_lossless(true)
                        .with_color_space(2, 2, 2, true)
                        .encode_planar_with_stop(&planar, &active_stop)?,
                )
            } else {
                None
            };
            (encoded, alpha)
        };
        check_stop(&active_stop)?;
        zenavif_serialize::Aviffy::new()
            .set_monochrome(monochrome)
            .try_to_vec(
                encoded.data(),
                alpha.as_ref().map(crate::avif::EncodedAvif::data),
                width,
                height,
                8,
            )
            .map_err(mux_error)
    }

    /// Encode RGBA8 frames as an animated AVIF, ready to write to a file.
    ///
    /// Durations are milliseconds; the track runs at a 1000 Hz timescale so
    /// they are carried exactly rather than rounded into a coarser tick.
    ///
    /// ```no_run
    /// # use zenav1_svt::{avif::AvifEncoder, rgba::RgbaFrame};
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
    ) -> Result<Vec<u8>, At<EncodeError>> {
        if frames.is_empty() {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "an animation needs at least one frame",
            }));
        }
        let (w, h) = (width as usize, height as usize);
        let want = w.checked_mul(h).and_then(|n| n.checked_mul(4));
        let mut planes = Vec::with_capacity(frames.len());
        for f in frames {
            if want != Some(f.rgba.len()) {
                return Err(whereat::at!(EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason: "every frame must be width * height * 4 bytes",
                }));
            }
            planes.push(to_planar(f.rgba, w, h)?);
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
        self.clone()
            .with_cicp(bt601_cicp(self.cicp(), None))
            .encode_animation_yuv420(&anim, width, height, AnimationTiming { timescale: 1000 })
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
    ) -> Result<Vec<u8>, At<EncodeError>> {
        if frames.is_empty() {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: 0,
                height: 0,
                reason: "an animation needs at least one frame",
            }));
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
                return Err(whereat::at!(EncodeError::InvalidDimensions {
                    width: v.width(),
                    height: v.height(),
                    reason: "all animation frames must have identical dimensions",
                }));
            }
            if v.format().color().clone().with_alpha(AlphaMode::None) != first_color_no_alpha {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "all animation frames must share the same color space, transfer, and signal range",
                )));
            }
            all_gray &= packed_order(v)? == ChannelOrder::Gray;
        }
        let (w, h) = (width as usize, height as usize);
        let base_cicp = self.cicp();
        if all_gray {
            let enc = self
                .clone()
                .with_cicp(mono_cicp(base_cicp, frames[0].pixels.format().color()));
            let luma = frames
                .iter()
                .map(|f| f.pixels.to_strided_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(buffer_error)?;
            let mono: Vec<MonochromeAnimationFrame<'_>> = luma
                .iter()
                .zip(frames)
                .map(|((y, stride), f)| MonochromeAnimationFrame {
                    y,
                    y_stride: if height == 1 { w } else { *stride },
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
            planes.push(strided_to_planar(
                w,
                h,
                order,
                opaque_alpha,
                &Unstoppable,
                |r| f.pixels.row(r as u32),
            )?);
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
        let bt601_enc = self
            .clone()
            .with_cicp(bt601_cicp(base_cicp, first_color_cicp));
        bt601_enc.encode_animation_yuv420(&anim, width, height, AnimationTiming { timescale: 1000 })
    }
}
