use svtav1_types::chroma::ChromaFormat;
use zenpixels::{
    AlphaMode, BitPacking, ChromaSiting, Cicp, ColorSpace, DiffuseWhite, PixelFormat, PixelRect,
    PixelView, PlanarView, PlaneFormat, PlaneRole, PlaneView, Primaries, SampleLayout,
    SampleStride, SampleType, SignalRange, Transfer, formats,
};
use zenpsy_api::FrameView;

use super::{PsyReconFormat, ValidatedPsyInput};
use crate::At;
use crate::avif::EncodeError;

// ============================================================================
// Reusable reference/candidate frame conversion (zero per-iteration allocs)
// ============================================================================

enum ReconStorage {
    RgbF32Packed(Vec<f32>),
    RgbF32Planar {
        r: Vec<f32>,
        g: Vec<f32>,
        b: Vec<f32>,
    },
    SrgbU8Packed(Vec<u8>),
    NativeU8 {
        p0: Vec<u8>,
        p1: Vec<u8>,
        p2: Vec<u8>,
    },
    NativeU16 {
        p0: Vec<u16>,
        p1: Vec<u16>,
        p2: Vec<u16>,
    },
}

#[derive(Clone, Copy)]
struct YuvToRgbCoeffs {
    y_off: f32,
    y_inv_span: f32,
    c_mid: f32,
    cr_to_r: f32,
    cb_to_g: f32,
    cr_to_g: f32,
    cb_to_b: f32,
}

impl YuvToRgbCoeffs {
    #[inline]
    fn from_cicp(bit_depth: u8, cicp: Cicp) -> Self {
        let shift = f32::from(1u16 << (bit_depth - 8));
        let max_val = ((1u32 << bit_depth) - 1) as f32;
        let (y_off, y_inv_span, c_inv_span) = if cicp.full_range {
            (0.0f32, 1.0 / max_val, 1.0 / max_val)
        } else {
            (16.0 * shift, 1.0 / (219.0 * shift), 1.0 / (224.0 * shift))
        };
        let c_mid = 128.0 * shift;

        let (kr, kb) = match cicp.matrix_coefficients {
            5 | 6 => (0.299f32, 0.114f32),    // BT.601
            7 => (0.212f32, 0.087f32),        // SMPTE 240M
            9 | 10 => (0.2627f32, 0.0593f32), // BT.2020
            _ => (0.2126f32, 0.0722f32),      // BT.709 (default)
        };
        let kg = 1.0 - kr - kb;
        Self {
            y_off,
            y_inv_span,
            c_mid,
            cr_to_r: 2.0 * (1.0 - kr) * c_inv_span,
            cb_to_g: -(2.0 * kb * (1.0 - kb) / kg) * c_inv_span,
            cr_to_g: -(2.0 * kr * (1.0 - kr) / kg) * c_inv_span,
            cb_to_b: 2.0 * (1.0 - kb) * c_inv_span,
        }
    }

    #[inline(always)]
    fn yuv_to_rgb(&self, s0: f32, s1: f32, s2: f32) -> (f32, f32, f32) {
        let y = (s0 - self.y_off) * self.y_inv_span;
        let cb = s1 - self.c_mid;
        let cr = s2 - self.c_mid;
        let r = (y + self.cr_to_r * cr).clamp(0.0, 1.0);
        let g = (y + self.cb_to_g * cb + self.cr_to_g * cr).clamp(0.0, 1.0);
        let b = (y + self.cb_to_b * cb).clamp(0.0, 1.0);
        (r, g, b)
    }

    #[inline(always)]
    fn identity_gbr_to_rgb(&self, g_s: f32, b_s: f32, r_s: f32) -> (f32, f32, f32) {
        let r = ((r_s - self.y_off) * self.y_inv_span).clamp(0.0, 1.0);
        let g = ((g_s - self.y_off) * self.y_inv_span).clamp(0.0, 1.0);
        let b = ((b_s - self.y_off) * self.y_inv_span).clamp(0.0, 1.0);
        (r, g, b)
    }

    #[inline(always)]
    fn mono_to_gray(&self, s0: f32) -> f32 {
        ((s0 - self.y_off) * self.y_inv_span).clamp(0.0, 1.0)
    }
}

/// Scale factor mapping `pq_to_linear` (`1.0 == 10,000 cd/m²` display light)
/// to diffuse-white-relative display linear light (`1.0 == 203 cd/m²`, matching
/// [`zenpixels::DiffuseWhite::BT2408`]).
const PQ_DIFFUSE_WHITE_SCALE: f32 = 10_000.0 / 203.0;

/// Apply SIMD-accelerated EOTF in place over a contiguous slice of nonlinear
/// `[0.0, 1.0]` samples using `linear-srgb` (`archmage`/`magemath` backend).
fn apply_eotf_slice(values: &mut [f32], transfer: u8) {
    match transfer {
        8 => {} // Linear: no-op
        1 | 6 | 14 | 15 => linear_srgb::default::bt709_to_linear_slice(values),
        4 => linear_srgb::default::gamma_to_linear_slice(values, 2.2),
        5 => linear_srgb::default::gamma_to_linear_slice(values, 2.8),
        16 => {
            linear_srgb::default::pq_to_linear_slice(values);
            for v in values.iter_mut() {
                *v *= PQ_DIFFUSE_WHITE_SCALE;
            }
        }
        18 => linear_srgb::default::hlg_to_linear_slice(values),
        _ => linear_srgb::default::srgb_to_linear_slice(values),
    }
}

pub(super) struct ReconFrameBuf {
    width: u32,
    height: u32,
    chroma_format: ChromaFormat,
    chroma_siting: ChromaSiting,
    bit_depth: u8,
    cicp: Cicp,
    is_rgb_identity: bool,
    packed_format: PixelFormat,
    linear_color: ColorSpace,
    storage: ReconStorage,
    /// Reusable single-row f32 scratch for non-sRGB -> linear -> sRGB u8.
    row_f32: Vec<f32>,
}

impl ReconFrameBuf {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        recon_format: PsyReconFormat,
        width: u32,
        height: u32,
        chroma_format: ChromaFormat,
        chroma_siting: ChromaSiting,
        bit_depth: u8,
        cicp: Cicp,
        is_rgb_identity: bool,
    ) -> Self {
        let px = (width as usize).saturating_mul(height as usize);
        let cw = chroma_format.chroma_width(width as usize);
        let ch = chroma_format.chroma_height(height as usize);
        let cpx = cw.saturating_mul(ch);
        let primaries = primaries_from_cicp(cicp.color_primaries);
        let is_pq = cicp.transfer_characteristics == 16;
        let linear_color = if is_pq {
            ColorSpace::rgb_full(primaries, Transfer::Linear)
                .with_diffuse_white(DiffuseWhite::BT2408)
        } else {
            ColorSpace::rgb_full(primaries, Transfer::Linear)
        };
        let packed_format = match recon_format {
            PsyReconFormat::LinearRgbF32Packed => {
                if primaries == Primaries::Bt709 && !is_pq {
                    formats::RGBF32_LINEAR.clone()
                } else {
                    PixelFormat::new(SampleLayout::RGBF32, linear_color.clone())
                        .unwrap_or_else(|_| formats::RGBF32_LINEAR.clone())
                }
            }
            PsyReconFormat::SrgbU8Packed => {
                if primaries == Primaries::Bt709 {
                    formats::RGB8_SRGB.clone()
                } else {
                    let srgb_color = ColorSpace::rgb_full(primaries, Transfer::Srgb);
                    PixelFormat::new(SampleLayout::RGB8, srgb_color)
                        .unwrap_or_else(|_| formats::RGB8_SRGB.clone())
                }
            }
            _ => formats::RGBF32_LINEAR.clone(),
        };
        let storage = match recon_format {
            PsyReconFormat::LinearRgbF32Packed => ReconStorage::RgbF32Packed(vec![0.0; px * 3]),
            PsyReconFormat::Auto | PsyReconFormat::LinearRgbF32Planar => {
                ReconStorage::RgbF32Planar {
                    r: vec![0.0; px],
                    g: vec![0.0; px],
                    b: vec![0.0; px],
                }
            }
            PsyReconFormat::SrgbU8Packed => ReconStorage::SrgbU8Packed(vec![0; px * 3]),
            PsyReconFormat::NativePlanar if bit_depth == 8 => ReconStorage::NativeU8 {
                p0: vec![0; px],
                p1: vec![
                    0;
                    if chroma_format == ChromaFormat::Yuv400 {
                        0
                    } else {
                        cpx
                    }
                ],
                p2: vec![
                    0;
                    if chroma_format == ChromaFormat::Yuv400 {
                        0
                    } else {
                        cpx
                    }
                ],
            },
            PsyReconFormat::NativePlanar => ReconStorage::NativeU16 {
                p0: vec![0; px],
                p1: vec![
                    0;
                    if chroma_format == ChromaFormat::Yuv400 {
                        0
                    } else {
                        cpx
                    }
                ],
                p2: vec![
                    0;
                    if chroma_format == ChromaFormat::Yuv400 {
                        0
                    } else {
                        cpx
                    }
                ],
            },
        };
        let needs_row_f32 = matches!(recon_format, PsyReconFormat::SrgbU8Packed)
            && !matches!(cicp.transfer_characteristics, 13 | 2);
        let row_f32 = if needs_row_f32 {
            vec![0.0; (width as usize).saturating_mul(3)]
        } else {
            Vec::new()
        };
        Self {
            width,
            height,
            chroma_format,
            chroma_siting,
            bit_depth,
            cicp,
            is_rgb_identity,
            packed_format,
            linear_color,
            storage,
            row_f32,
        }
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let px = (width as usize).saturating_mul(height as usize);
        let cw = self.chroma_format.chroma_width(width as usize);
        let ch = self.chroma_format.chroma_height(height as usize);
        let cpx = cw.saturating_mul(ch);
        match &mut self.storage {
            ReconStorage::RgbF32Packed(v) => v.resize(px * 3, 0.0),
            ReconStorage::RgbF32Planar { r, g, b } => {
                r.resize(px, 0.0);
                g.resize(px, 0.0);
                b.resize(px, 0.0);
            }
            ReconStorage::SrgbU8Packed(v) => {
                v.resize(px * 3, 0);
                if !matches!(self.cicp.transfer_characteristics, 13 | 2)
                    && self.row_f32.len() < (width as usize) * 3
                {
                    self.row_f32.resize((width as usize) * 3, 0.0);
                }
            }
            ReconStorage::NativeU8 { p0, p1, p2 } => {
                p0.resize(px, 0);
                if self.chroma_format != ChromaFormat::Yuv400 {
                    p1.resize(cpx, 0);
                    p2.resize(cpx, 0);
                }
            }
            ReconStorage::NativeU16 { p0, p1, p2 } => {
                p0.resize(px, 0);
                if self.chroma_format != ChromaFormat::Yuv400 {
                    p1.resize(cpx, 0);
                    p2.resize(cpx, 0);
                }
            }
        }
    }

    pub(super) fn as_frame_view(&self) -> Result<FrameView<'_>, At<EncodeError>> {
        let w = self.width;
        let h = self.height;
        match &self.storage {
            ReconStorage::RgbF32Packed(v) => {
                let pv = PixelView::from_samples(v, w, h, &self.packed_format).map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                Ok(FrameView::from(pv))
            }
            ReconStorage::RgbF32Planar { r, g, b } => {
                let pr = PlaneView::from_samples(
                    r,
                    w,
                    h,
                    PlaneFormat::new(PlaneRole::R, SampleType::F32),
                )
                .map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                let pg = PlaneView::from_samples(
                    g,
                    w,
                    h,
                    PlaneFormat::new(PlaneRole::G, SampleType::F32),
                )
                .map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                let pb = PlaneView::from_samples(
                    b,
                    w,
                    h,
                    PlaneFormat::new(PlaneRole::B, SampleType::F32),
                )
                .map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                let pv = PlanarView::new(w, h, &[pr, pg, pb])
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?
                    .with_color(self.linear_color.clone())
                    .with_range_override(SignalRange::Full);
                Ok(FrameView::from(pv))
            }
            ReconStorage::SrgbU8Packed(v) => {
                let pv = PixelView::from_bytes(v, w, h, &self.packed_format).map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                Ok(FrameView::from(pv))
            }
            ReconStorage::NativeU8 { p0, p1, p2 } => {
                let cw = self.chroma_format.chroma_width(w as usize) as u32;
                let ch = self.chroma_format.chroma_height(h as usize) as u32;
                let pv = if self.chroma_format == ChromaFormat::Yuv400 {
                    let py = PlaneView::from_bytes(
                        p0,
                        w,
                        h,
                        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[py])
                } else if self.is_rgb_identity {
                    // Internal storage keeps AV1 order (p0=G, p1=B, p2=R).
                    let pr = PlaneView::from_bytes(
                        p2,
                        w,
                        h,
                        PlaneFormat::new(PlaneRole::R, SampleType::U8),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pg = PlaneView::from_bytes(
                        p0,
                        w,
                        h,
                        PlaneFormat::new(PlaneRole::G, SampleType::U8),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pb = PlaneView::from_bytes(
                        p1,
                        w,
                        h,
                        PlaneFormat::new(PlaneRole::B, SampleType::U8),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[pr, pg, pb])
                } else {
                    let (sx, sy) = if self.chroma_format == ChromaFormat::Yuv420 {
                        (2u8, 2u8)
                    } else {
                        (1u8, 1u8)
                    };
                    let py = PlaneView::from_bytes(
                        p0,
                        w,
                        h,
                        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pcb = PlaneView::from_bytes(
                        p1,
                        cw,
                        ch,
                        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(sx, sy),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pcr = PlaneView::from_bytes(
                        p2,
                        cw,
                        ch,
                        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(sx, sy),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[py, pcb, pcr])
                }
                .map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                Ok(FrameView::from(attach_native_metadata(
                    pv,
                    self.cicp,
                    self.chroma_format,
                    self.chroma_siting,
                )))
            }
            ReconStorage::NativeU16 { p0, p1, p2 } => {
                let cw = self.chroma_format.chroma_width(w as usize) as u32;
                let ch = self.chroma_format.chroma_height(h as usize) as u32;
                let packing = if self.bit_depth == 12 {
                    BitPacking::U12_LSB
                } else {
                    BitPacking::U10_LSB
                };
                let pv = if self.chroma_format == ChromaFormat::Yuv400 {
                    let py = PlaneView::from_samples_strided(
                        p0,
                        w,
                        h,
                        SampleStride(w as usize),
                        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16"),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[py])
                } else if self.is_rgb_identity {
                    let pr = PlaneView::from_samples_strided(
                        p2,
                        w,
                        h,
                        SampleStride(w as usize),
                        PlaneFormat::new(PlaneRole::R, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16"),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pg = PlaneView::from_samples_strided(
                        p0,
                        w,
                        h,
                        SampleStride(w as usize),
                        PlaneFormat::new(PlaneRole::G, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16"),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pb = PlaneView::from_samples_strided(
                        p1,
                        w,
                        h,
                        SampleStride(w as usize),
                        PlaneFormat::new(PlaneRole::B, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16"),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[pr, pg, pb])
                } else {
                    let (sx, sy) = if self.chroma_format == ChromaFormat::Yuv420 {
                        (2u8, 2u8)
                    } else {
                        (1u8, 1u8)
                    };
                    let py = PlaneView::from_samples_strided(
                        p0,
                        w,
                        h,
                        SampleStride(w as usize),
                        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16"),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pcb = PlaneView::from_samples_strided(
                        p1,
                        cw,
                        ch,
                        SampleStride(cw as usize),
                        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16")
                            .with_subsampling(sx, sy),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    let pcr = PlaneView::from_samples_strided(
                        p2,
                        cw,
                        ch,
                        SampleStride(cw as usize),
                        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
                            .try_with_packing(packing)
                            .expect("U10/U12 LSB packing valid for U16")
                            .with_subsampling(sx, sy),
                    )
                    .map_err(|e| {
                        e.map_error(EncodeError::Buffer)
                            .at()
                            .at_crate(crate::at_crate_info())
                    })?;
                    PlanarView::new(w, h, &[py, pcb, pcr])
                }
                .map_err(|e| {
                    e.map_error(EncodeError::Buffer)
                        .at()
                        .at_crate(crate::at_crate_info())
                })?;
                Ok(FrameView::from(attach_native_metadata(
                    pv,
                    self.cicp,
                    self.chroma_format,
                    self.chroma_siting,
                )))
            }
        }
    }

    /// Fill directly from the caller's `PlanarView` row-by-row without
    /// allocating temporary full-frame plane copies.
    pub(super) fn fill_from_planar_view(
        &mut self,
        view: &PlanarView<'_>,
    ) -> Result<(), At<EncodeError>> {
        let w = view.width() as usize;
        let h = view.height() as usize;
        let cw = self.chroma_format.chroma_width(w);
        let ch = self.chroma_format.chroma_height(h);

        let (p0_view, p1_view, p2_view) = if self.chroma_format == ChromaFormat::Yuv400 {
            (view.plane_by_role(PlaneRole::Y).unwrap(), None, None)
        } else if self.is_rgb_identity {
            (
                view.plane_by_role(PlaneRole::G).unwrap(),
                view.plane_by_role(PlaneRole::B),
                view.plane_by_role(PlaneRole::R),
            )
        } else {
            (
                view.plane_by_role(PlaneRole::Y).unwrap(),
                view.plane_by_role(PlaneRole::Cb),
                view.plane_by_role(PlaneRole::Cr),
            )
        };

        let ss = usize::from(self.chroma_format == ChromaFormat::Yuv420);
        let is_mono = self.chroma_format == ChromaFormat::Yuv400;

        if self.bit_depth == 8 {
            if let ReconStorage::NativeU8 { p0, p1, p2 } = &mut self.storage {
                for r in 0..h {
                    p0[r * w..(r + 1) * w].copy_from_slice(&p0_view.row(r as u32)[..w]);
                }
                if let (Some(u_view), Some(v_view)) = (p1_view, p2_view) {
                    for r in 0..ch {
                        p1[r * cw..(r + 1) * cw].copy_from_slice(&u_view.row(r as u32)[..cw]);
                        p2[r * cw..(r + 1) * cw].copy_from_slice(&v_view.row(r as u32)[..cw]);
                    }
                }
                return Ok(());
            }
            self.fill_rows_with_provider(w, h, ss, is_mono, |r, out_fn| {
                let y_row = &p0_view.row(r as u32)[..w];
                if let (Some(u_view), Some(v_view)) = (p1_view, p2_view) {
                    let cy = (r >> ss) as u32;
                    let u_row = &u_view.row(cy)[..cw];
                    let v_row = &v_view.row(cy)[..cw];
                    out_fn(RowSamples::U8 {
                        y: y_row,
                        u: u_row,
                        v: v_row,
                        rx0: 0,
                    });
                } else {
                    out_fn(RowSamples::U8 {
                        y: y_row,
                        u: &[],
                        v: &[],
                        rx0: 0,
                    });
                }
            });
            return Ok(());
        }

        // 10/12-bit: decode rows directly from PlaneView::row() using tiny single-row scratch.
        if let ReconStorage::NativeU16 { p0, p1, p2 } = &mut self.storage {
            for r in 0..h {
                decode_u16_row(p0_view.row(r as u32), &mut p0[r * w..(r + 1) * w])?;
            }
            if let (Some(u_view), Some(v_view)) = (p1_view, p2_view) {
                for r in 0..ch {
                    decode_u16_row(u_view.row(r as u32), &mut p1[r * cw..(r + 1) * cw])?;
                    decode_u16_row(v_view.row(r as u32), &mut p2[r * cw..(r + 1) * cw])?;
                }
            }
            return Ok(());
        }

        let mut y_row = vec![0u16; w];
        let mut u_row = vec![0u16; cw];
        let mut v_row = vec![0u16; cw];
        let mut cached_cy = usize::MAX;
        // Validate row lengths upfront so the inner fill loop is infallible.
        for r in 0..h {
            if p0_view.row(r as u32).len() < w * 2 {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "10/12-bit plane row is shorter than width * 2 bytes",
                )));
            }
        }
        if let (Some(u_view), Some(v_view)) = (p1_view, p2_view) {
            for r in 0..ch {
                if u_view.row(r as u32).len() < cw * 2 || v_view.row(r as u32).len() < cw * 2 {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "10/12-bit chroma plane row is shorter than chroma width * 2 bytes",
                    )));
                }
            }
        }

        self.fill_rows_with_provider(w, h, ss, is_mono, |r, out_fn| {
            decode_u16_row_unchecked(p0_view.row(r as u32), &mut y_row);
            if let (Some(u_view), Some(v_view)) = (p1_view, p2_view) {
                let cy = r >> ss;
                if cy != cached_cy {
                    decode_u16_row_unchecked(u_view.row(cy as u32), &mut u_row);
                    decode_u16_row_unchecked(v_view.row(cy as u32), &mut v_row);
                    cached_cy = cy;
                }
                out_fn(RowSamples::U16 {
                    y: &y_row,
                    u: &u_row,
                    v: &v_row,
                    rx0: 0,
                });
            } else {
                out_fn(RowSamples::U16 {
                    y: &y_row,
                    u: &[],
                    v: &[],
                    rx0: 0,
                });
            }
        });
        Ok(())
    }

    fn fill_rect_u8(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        stride_y: usize,
        stride_uv: usize,
        rect: PixelRect,
    ) {
        let rx0 = rect.x as usize;
        let ry0 = rect.y as usize;
        let rw = rect.width as usize;
        let rh = rect.height as usize;
        let ss = usize::from(self.chroma_format == ChromaFormat::Yuv420);
        let is_mono = self.chroma_format == ChromaFormat::Yuv400;

        if let ReconStorage::NativeU8 { p0, p1, p2 } = &mut self.storage {
            for r in 0..rh {
                let src = (ry0 + r) * stride_y + rx0;
                p0[r * rw..(r + 1) * rw].copy_from_slice(&y[src..src + rw]);
            }
            if !is_mono {
                let crw = self.chroma_format.chroma_width(rw);
                let crh = self.chroma_format.chroma_height(rh);
                let cx0 = rx0 >> ss;
                let cy0 = ry0 >> ss;
                for r in 0..crh {
                    let src = (cy0 + r) * stride_uv + cx0;
                    p1[r * crw..(r + 1) * crw].copy_from_slice(&u[src..src + crw]);
                    p2[r * crw..(r + 1) * crw].copy_from_slice(&v[src..src + crw]);
                }
            }
            return;
        }

        self.fill_rows_with_provider(rw, rh, ss, is_mono, |r, out_fn| {
            let py = ry0 + r;
            let y_row = &y[py * stride_y + rx0..py * stride_y + rx0 + rw];
            if is_mono {
                out_fn(RowSamples::U8 {
                    y: y_row,
                    u: &[],
                    v: &[],
                    rx0,
                });
            } else {
                let cy = py >> ss;
                let uv_off = cy * stride_uv;
                out_fn(RowSamples::U8 {
                    y: y_row,
                    u: &u[uv_off..uv_off + stride_uv],
                    v: &v[uv_off..uv_off + stride_uv],
                    rx0,
                });
            }
        });
    }

    fn fill_rect_u16(
        &mut self,
        y: &[u16],
        u: &[u16],
        v: &[u16],
        stride_y: usize,
        stride_uv: usize,
        rect: PixelRect,
    ) {
        let rx0 = rect.x as usize;
        let ry0 = rect.y as usize;
        let rw = rect.width as usize;
        let rh = rect.height as usize;
        let ss = usize::from(self.chroma_format == ChromaFormat::Yuv420);
        let is_mono = self.chroma_format == ChromaFormat::Yuv400;

        if let ReconStorage::NativeU16 { p0, p1, p2 } = &mut self.storage {
            for r in 0..rh {
                let src = (ry0 + r) * stride_y + rx0;
                p0[r * rw..(r + 1) * rw].copy_from_slice(&y[src..src + rw]);
            }
            if !is_mono {
                let crw = self.chroma_format.chroma_width(rw);
                let crh = self.chroma_format.chroma_height(rh);
                let cx0 = rx0 >> ss;
                let cy0 = ry0 >> ss;
                for r in 0..crh {
                    let src = (cy0 + r) * stride_uv + cx0;
                    p1[r * crw..(r + 1) * crw].copy_from_slice(&u[src..src + crw]);
                    p2[r * crw..(r + 1) * crw].copy_from_slice(&v[src..src + crw]);
                }
            }
            return;
        }

        self.fill_rows_with_provider(rw, rh, ss, is_mono, |r, out_fn| {
            let py = ry0 + r;
            let y_row = &y[py * stride_y + rx0..py * stride_y + rx0 + rw];
            if is_mono {
                out_fn(RowSamples::U16 {
                    y: y_row,
                    u: &[],
                    v: &[],
                    rx0,
                });
            } else {
                let cy = py >> ss;
                let uv_off = cy * stride_uv;
                out_fn(RowSamples::U16 {
                    y: y_row,
                    u: &u[uv_off..uv_off + stride_uv],
                    v: &v[uv_off..uv_off + stride_uv],
                    rx0,
                });
            }
        });
    }

    /// Hoists matrix coefficients, transfer curve, and storage variant outside
    /// every pixel loop, then runs SIMD `linear-srgb` slice EOTF/OETF.
    fn fill_rows_with_provider(
        &mut self,
        rw: usize,
        rh: usize,
        ss: usize,
        is_mono: bool,
        mut with_row: impl FnMut(usize, &mut dyn FnMut(RowSamples<'_>)),
    ) {
        let coeffs = YuvToRgbCoeffs::from_cicp(self.bit_depth, self.cicp);
        let is_identity = self.is_rgb_identity || self.cicp.matrix_coefficients == 0;
        let tc = self.cicp.transfer_characteristics;
        let px = rw * rh;

        match &mut self.storage {
            ReconStorage::RgbF32Packed(buf) => {
                for r in 0..rh {
                    let row_out = &mut buf[r * rw * 3..(r + 1) * rw * 3];
                    with_row(r, &mut |samples| {
                        convert_row_packed_f32(
                            samples,
                            rw,
                            ss,
                            is_mono,
                            is_identity,
                            &coeffs,
                            row_out,
                        );
                    });
                }
                apply_eotf_slice(&mut buf[..px * 3], tc);
            }
            ReconStorage::RgbF32Planar {
                r: pr,
                g: pg,
                b: pb,
            } => {
                for r in 0..rh {
                    let ro = &mut pr[r * rw..(r + 1) * rw];
                    let go = &mut pg[r * rw..(r + 1) * rw];
                    let bo = &mut pb[r * rw..(r + 1) * rw];
                    with_row(r, &mut |samples| {
                        convert_row_planar_f32(
                            samples,
                            rw,
                            ss,
                            is_mono,
                            is_identity,
                            &coeffs,
                            ro,
                            go,
                            bo,
                        );
                    });
                }
                if is_mono {
                    apply_eotf_slice(&mut pr[..px], tc);
                    pg[..px].copy_from_slice(&pr[..px]);
                    pb[..px].copy_from_slice(&pr[..px]);
                } else {
                    apply_eotf_slice(&mut pr[..px], tc);
                    apply_eotf_slice(&mut pg[..px], tc);
                    apply_eotf_slice(&mut pb[..px], tc);
                }
            }
            ReconStorage::SrgbU8Packed(buf) => {
                let direct_srgb = matches!(tc, 13 | 2);
                if direct_srgb {
                    for r in 0..rh {
                        let row_out = &mut buf[r * rw * 3..(r + 1) * rw * 3];
                        with_row(r, &mut |samples| {
                            convert_row_srgb_u8_direct(
                                samples,
                                rw,
                                ss,
                                is_mono,
                                is_identity,
                                &coeffs,
                                row_out,
                            );
                        });
                    }
                } else {
                    if self.row_f32.len() < rw * 3 {
                        self.row_f32.resize(rw * 3, 0.0);
                    }
                    let scratch = &mut self.row_f32[..rw * 3];
                    for r in 0..rh {
                        let row_out = &mut buf[r * rw * 3..(r + 1) * rw * 3];
                        with_row(r, &mut |samples| {
                            convert_row_packed_f32(
                                samples,
                                rw,
                                ss,
                                is_mono,
                                is_identity,
                                &coeffs,
                                scratch,
                            );
                        });
                        apply_eotf_slice(scratch, tc);
                        linear_srgb::default::linear_to_srgb_u8_slice(scratch, row_out);
                    }
                }
            }
            ReconStorage::NativeU8 { .. } | ReconStorage::NativeU16 { .. } => unreachable!(),
        }
    }
}

enum RowSamples<'a> {
    U8 {
        y: &'a [u8],
        u: &'a [u8],
        v: &'a [u8],
        rx0: usize,
    },
    U16 {
        y: &'a [u16],
        u: &'a [u16],
        v: &'a [u16],
        rx0: usize,
    },
}

fn convert_row_packed_f32(
    samples: RowSamples<'_>,
    rw: usize,
    ss: usize,
    is_mono: bool,
    is_identity: bool,
    coeffs: &YuvToRgbCoeffs,
    out: &mut [f32],
) {
    match samples {
        RowSamples::U8 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    let g = coeffs.mono_to_gray(f32::from(s0));
                    let o = c * 3;
                    out[o] = g;
                    out[o + 1] = g;
                    out[o + 2] = g;
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            }
        }
        RowSamples::U16 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    let g = coeffs.mono_to_gray(f32::from(s0));
                    let o = c * 3;
                    out[o] = g;
                    out[o + 1] = g;
                    out[o + 2] = g;
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = r;
                    out[o + 1] = g;
                    out[o + 2] = b;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_row_planar_f32(
    samples: RowSamples<'_>,
    rw: usize,
    ss: usize,
    is_mono: bool,
    is_identity: bool,
    coeffs: &YuvToRgbCoeffs,
    ro: &mut [f32],
    go: &mut [f32],
    bo: &mut [f32],
) {
    match samples {
        RowSamples::U8 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    ro[c] = coeffs.mono_to_gray(f32::from(s0));
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            }
        }
        RowSamples::U16 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    ro[c] = coeffs.mono_to_gray(f32::from(s0));
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    ro[c] = r;
                    go[c] = g;
                    bo[c] = b;
                }
            }
        }
    }
}

fn convert_row_srgb_u8_direct(
    samples: RowSamples<'_>,
    rw: usize,
    ss: usize,
    is_mono: bool,
    is_identity: bool,
    coeffs: &YuvToRgbCoeffs,
    out: &mut [u8],
) {
    #[inline(always)]
    fn quant(v: f32) -> u8 {
        (v * 255.0 + 0.5) as u8
    }

    match samples {
        RowSamples::U8 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    let g = quant(coeffs.mono_to_gray(f32::from(s0)));
                    let o = c * 3;
                    out[o] = g;
                    out[o + 1] = g;
                    out[o + 2] = g;
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            }
        }
        RowSamples::U16 { y, u, v, rx0 } => {
            if is_mono {
                for (c, &s0) in y[..rw].iter().enumerate() {
                    let g = quant(coeffs.mono_to_gray(f32::from(s0)));
                    let o = c * 3;
                    out[o] = g;
                    out[o + 1] = g;
                    out[o + 2] = g;
                }
            } else if is_identity {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) = coeffs.identity_gbr_to_rgb(
                        f32::from(y[c]),
                        f32::from(u[ci]),
                        f32::from(v[ci]),
                    );
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            } else if ss == 1 {
                for c in 0..rw {
                    let ci = (rx0 + c) >> 1;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            } else {
                for c in 0..rw {
                    let ci = rx0 + c;
                    let (r, g, b) =
                        coeffs.yuv_to_rgb(f32::from(y[c]), f32::from(u[ci]), f32::from(v[ci]));
                    let o = c * 3;
                    out[o] = quant(r);
                    out[o + 1] = quant(g);
                    out[o + 2] = quant(b);
                }
            }
        }
    }
}

fn decode_u16_row(src: &[u8], dst: &mut [u16]) -> Result<(), At<EncodeError>> {
    if src.len() < dst.len() * 2 {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "10/12-bit plane row is shorter than width * 2 bytes",
        )));
    }
    decode_u16_row_unchecked(src, dst);
    Ok(())
}

#[inline]
fn decode_u16_row_unchecked(src: &[u8], dst: &mut [u16]) {
    for (i, out) in dst.iter_mut().enumerate() {
        *out = u16::from_ne_bytes([src[i * 2], src[i * 2 + 1]]);
    }
}

pub(super) fn fill_buf_from_pipeline_recon(
    pipeline: &svtav1_encoder::pipeline::EncodePipeline<'_>,
    input: &ValidatedPsyInput,
    bit_depth: u8,
    buf: &mut ReconFrameBuf,
) -> Result<(), At<EncodeError>> {
    let aligned_w = (input.width as usize).next_multiple_of(8);
    let acw = input.chroma_format.chroma_width(aligned_w);
    let hbd = pipeline
        .last_recon10_final
        .as_ref()
        .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice()));
    let (y8, u8_p, v8_p) = match pipeline.last_recon.as_ref() {
        Some((y, u, v)) => (y.as_slice(), u.as_slice(), v.as_slice()),
        None if hbd.is_some() => (&[][..], &[][..], &[][..]),
        None => {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encoder pipeline did not produce reconstruction planes for zenpsy RDO",
            )));
        }
    };
    fill_buf_from_planes(hbd, (y8, u8_p, v8_p), aligned_w, acw, input, bit_depth, buf)
}

pub(super) fn fill_buf_from_planes(
    hbd: Option<(&[u16], &[u16], &[u16])>,
    u8_planes: (&[u8], &[u8], &[u8]),
    stride_y: usize,
    stride_uv: usize,
    input: &ValidatedPsyInput,
    bit_depth: u8,
    buf: &mut ReconFrameBuf,
) -> Result<(), At<EncodeError>> {
    let rect = PixelRect::new(0, 0, input.width, input.height);
    fill_rect_from_planes(
        hbd, u8_planes, stride_y, stride_uv, rect, input, bit_depth, buf,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fill_rect_from_planes(
    hbd: Option<(&[u16], &[u16], &[u16])>,
    u8_planes: (&[u8], &[u8], &[u8]),
    stride_y: usize,
    stride_uv: usize,
    rect: PixelRect,
    _input: &ValidatedPsyInput,
    bit_depth: u8,
    buf: &mut ReconFrameBuf,
) -> Result<(), At<EncodeError>> {
    if bit_depth > 8
        && let Some((y16, u16_p, v16_p)) = hbd
    {
        buf.fill_rect_u16(y16, u16_p, v16_p, stride_y, stride_uv, rect);
        return Ok(());
    }
    let (y8, u8_p, v8_p) = u8_planes;
    if y8.is_empty() {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "reconstruction luma buffer is empty during zenpsy RDO",
        )));
    }
    buf.fill_rect_u8(y8, u8_p, v8_p, stride_y, stride_uv, rect);
    Ok(())
}

fn attach_native_metadata(
    mut pv: PlanarView<'_>,
    cicp: Cicp,
    chroma_format: ChromaFormat,
    chroma_siting: ChromaSiting,
) -> PlanarView<'_> {
    let range = if cicp.full_range {
        SignalRange::Full
    } else {
        SignalRange::Narrow
    };
    let identity_cicp = Cicp::new(
        cicp.color_primaries,
        cicp.transfer_characteristics,
        0,
        cicp.full_range,
    );
    if let Ok(cs) = identity_cicp.to_color_space(AlphaMode::None) {
        pv = pv.with_color(cs);
    }
    if chroma_format != ChromaFormat::Yuv400 {
        pv = pv.with_matrix_coefficients(cicp.matrix());
    }
    if chroma_format == ChromaFormat::Yuv420 && chroma_siting != ChromaSiting::Unknown {
        pv = pv.with_chroma_siting(chroma_siting);
    }
    pv.with_range_override(range)
}

fn primaries_from_cicp(cp: u8) -> Primaries {
    Primaries::from_cicp(cp).unwrap_or(Primaries::Unknown)
}
