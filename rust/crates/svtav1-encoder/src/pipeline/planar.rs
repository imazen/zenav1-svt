//! `zenpixels` [`PlanarView`](zenpixels::PlanarView) adapter for [`EncodePipeline`].
//!
//! Validates plane roles, subsampling divisors, sample storage/packing, and
//! CICP matrix compatibility, then delegates to the strided raw-plane entry
//! points without copying padded rows.

use super::*;
use svtav1_types::chroma::ChromaFormat;
use zenpixels::{BitPacking, PlanarView, PlaneRole, PlaneView, SampleType};

/// Validate a [`PlanarView`] against expected luma dimensions and bit depth
/// (roles, plane extents, chroma subsampling divisors, sample type, and
/// bit packing) without allocating or encoding.
pub fn validate_planar_view(
    view: &PlanarView<'_>,
    expected_w: u32,
    expected_h: u32,
    bit_depth: u8,
) -> EncodeResult<()> {
    let _ = classify_planar_view(view, expected_w, expected_h, bit_depth)?;
    Ok(())
}

/// Map declared 4:2:0 sample locations to AV1 sequence header codes.
pub fn av1_chroma_sample_position(siting: zenpixels::ChromaSiting) -> Result<u8, &'static str> {
    use zenpixels::ChromaSiting;
    match siting {
        ChromaSiting::Unknown => Ok(0),
        ChromaSiting::Left => Ok(1),
        ChromaSiting::TopLeft => Ok(2),
        _ => Err("AV1 cannot signal the declared 4:2:0 chroma siting"),
    }
}

/// Resolved role layout of a validated [`PlanarView`].
enum PlaneKind<'a> {
    /// Single-plane monochrome (`PlaneRole::Y`).
    Mono(PlaneView<'a>),
    /// Three-plane `YCbCr` (`Y`, `Cb`, `Cr`) with target [`ChromaFormat`].
    Ycbcr {
        y: PlaneView<'a>,
        u: PlaneView<'a>,
        v: PlaneView<'a>,
        format: ChromaFormat,
    },
    /// Three-plane Identity RGB (`R`, `G`, `B`) mapped to AV1 GBR (`G`, `B`, `R`).
    Rgb {
        g: PlaneView<'a>,
        b: PlaneView<'a>,
        r: PlaneView<'a>,
    },
}

fn plane_bytes_stride(plane: PlaneView<'_>) -> EncodeResult<(alloc::borrow::Cow<'_, [u8]>, usize)> {
    plane.to_strided_bytes().map_err(|error| {
        error
            .map_error(EncodeError::Buffer)
            .at()
            .at_crate(crate::at_crate_info())
    })
}

fn plane_sample_stride_u16(
    plane: PlaneView<'_>,
) -> EncodeResult<(alloc::borrow::Cow<'_, [u16]>, usize)> {
    plane.to_strided_samples::<u16>().map_err(|error| {
        error
            .map_error(EncodeError::Buffer)
            .at()
            .at_crate(crate::at_crate_info())
    })
}

fn check_sample_packing(plane: PlaneView<'_>, bit_depth: u8) -> EncodeResult<()> {
    let fmt = plane.format();
    let sample = fmt.sample();
    let packing = fmt.packing().canonicalize(sample);
    match bit_depth {
        8 => {
            if sample != SampleType::U8 || packing != BitPacking::Full {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "8-bit encode_planar requires SampleType::U8 with BitPacking::Full",
                )));
            }
        }
        10 => {
            if sample != SampleType::U16 || packing != BitPacking::U10_LSB {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "10-bit encode_planar requires SampleType::U16 with BitPacking::U10_LSB \
                     (right-aligned 0..=1023 codes; P010 and full 16-bit are refused)",
                )));
            }
        }
        12 => {
            if sample != SampleType::U16 || packing != BitPacking::U12_LSB {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "12-bit encode_planar requires SampleType::U16 with BitPacking::U12_LSB \
                     (right-aligned 0..=4095 codes; MSB-aligned and full 16-bit are refused)",
                )));
            }
        }
        _ => {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "bit depth must be 8, 10, or 12",
            )));
        }
    }
    Ok(())
}

fn check_plane_dims(
    plane: PlaneView<'_>,
    expected_w: u32,
    expected_h: u32,
    expected_div: (u8, u8),
) -> EncodeResult<()> {
    if plane.format().subsampling_divisors() != expected_div {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "PlanarView plane subsampling divisors do not match the expected chroma layout",
        )));
    }
    if plane.width() != expected_w || plane.height() != expected_h {
        return Err(whereat::at!(EncodeError::InvalidDimensions {
            width: plane.width(),
            height: plane.height(),
            reason: "PlanarView plane dimensions do not match pipeline frame dimensions",
        }));
    }
    Ok(())
}

fn classify_planar_view<'a>(
    view: &PlanarView<'a>,
    expected_w: u32,
    expected_h: u32,
    bit_depth: u8,
) -> EncodeResult<PlaneKind<'a>> {
    if view.width() != expected_w || view.height() != expected_h {
        return Err(whereat::at!(EncodeError::InvalidDimensions {
            width: view.width(),
            height: view.height(),
            reason: "PlanarView dimensions do not match pipeline frame dimensions",
        }));
    }
    let planes = view.planes();
    for p in planes {
        let role = p.format().role();
        if role == PlaneRole::Alpha {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "EncodePipeline::try_encode_planar encodes a single AV1 stream and cannot carry \
                 an Alpha plane (use AvifEncoder::encode_animation_planar or encode alpha separately)",
            )));
        }
        if !matches!(
            role,
            PlaneRole::Y
                | PlaneRole::Cb
                | PlaneRole::Cr
                | PlaneRole::R
                | PlaneRole::G
                | PlaneRole::B
        ) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PlanarView contains an unsupported plane role (expected Y or Y/Cb/Cr or R/G/B)",
            )));
        }
        check_sample_packing(*p, bit_depth)?;
    }

    match planes.len() {
        1 => {
            let y = view.plane_by_role(PlaneRole::Y).ok_or_else(|| {
                whereat::at!(EncodeError::UnsupportedConfig(
                    "single-plane PlanarView must have PlaneRole::Y",
                ))
            })?;
            check_plane_dims(y, expected_w, expected_h, (1, 1))?;
            Ok(PlaneKind::Mono(y))
        }
        3 => {
            if let (Some(y), Some(u), Some(v)) = (
                view.plane_by_role(PlaneRole::Y),
                view.plane_by_role(PlaneRole::Cb),
                view.plane_by_role(PlaneRole::Cr),
            ) {
                check_plane_dims(y, expected_w, expected_h, (1, 1))?;
                let cdiv = u.format().subsampling_divisors();
                if v.format().subsampling_divisors() != cdiv {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "Cb and Cr planes must share identical subsampling divisors",
                    )));
                }
                let format = match cdiv {
                    (2, 2) => ChromaFormat::Yuv420,
                    (2, 1) => ChromaFormat::Yuv422,
                    (1, 1) => ChromaFormat::Yuv444,
                    _ => {
                        return Err(whereat::at!(EncodeError::UnsupportedConfig(
                            "unsupported chroma subsampling (AV1 accepts 4:2:0, 4:2:2, or 4:4:4)",
                        )));
                    }
                };
                let cw = format.chroma_width(expected_w as usize) as u32;
                let ch = format.chroma_height(expected_h as usize) as u32;
                check_plane_dims(u, cw, ch, cdiv)?;
                check_plane_dims(v, cw, ch, cdiv)?;
                Ok(PlaneKind::Ycbcr { y, u, v, format })
            } else if let (Some(r), Some(g), Some(b)) = (
                view.plane_by_role(PlaneRole::R),
                view.plane_by_role(PlaneRole::G),
                view.plane_by_role(PlaneRole::B),
            ) {
                check_plane_dims(g, expected_w, expected_h, (1, 1))?;
                check_plane_dims(b, expected_w, expected_h, (1, 1))?;
                check_plane_dims(r, expected_w, expected_h, (1, 1))?;
                Ok(PlaneKind::Rgb { g, b, r })
            } else {
                Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "3-plane PlanarView must contain either [Y, Cb, Cr] or [R, G, B]",
                )))
            }
        }
        _ => Err(whereat::at!(EncodeError::UnsupportedConfig(
            "PlanarView must have 1 plane (Y) or 3 planes (Y/Cb/Cr or R/G/B)",
        ))),
    }
}

impl EncodePipeline<'_> {
    /// Encode one frame from a [`zenpixels::PlanarView`].
    ///
    /// The pipeline's configured CICP applies to the whole sequence. Set it
    /// with [`Self::with_cicp`] before submitting the first frame. Strided
    /// planes are borrowed and banded planes are packed before encoding.
    /// A declared 4:2:0 chroma siting must match [`Self::with_chroma_sample_position`].
    ///
    /// Supports:
    /// - 1 plane (`PlaneRole::Y`) when the pipeline is configured for monochrome;
    /// - 3 planes (`Y`, `Cb`, `Cr`) matching the pipeline's configured
    ///   [`ChromaFormat`] (`Yuv420`, `Yuv444`, or `Yuv422`);
    /// - 3 planes (`R`, `G`, `B`) at full 4:4:4 resolution when configured with
    ///   `ChromaFormat::Yuv444` and `color_description.matrix_coefficients == 0`
    ///   (mapped internally to AV1 `G, B, R` plane order).
    ///
    /// For 8-bit pipelines (`bit_depth == 8`), planes must carry
    /// [`SampleType::U8`] with [`BitPacking::Full`]. For 10-bit pipelines
    /// (`bit_depth == 10`), planes must carry [`SampleType::U16`] with
    /// [`BitPacking::U10_LSB`]. For 12-bit pipelines (`bit_depth == 12`),
    /// planes must carry [`SampleType::U16`] with [`BitPacking::U12_LSB`].
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::InvalidDimensions`] on frame/plane geometry
    /// mismatch and [`EncodeError::UnsupportedConfig`] when plane roles,
    /// sample formats, bit packing, CICP matrix, or pipeline configuration
    /// disagree or fall outside the supported envelope.
    pub fn try_encode_planar(&mut self, view: &PlanarView<'_>) -> EncodeResult<Vec<u8>> {
        self.try_encode_planar_inner(view, None)
    }

    /// Encode one frame from a [`zenpixels::PlanarView`] with a call-scoped
    /// post-filter perceptual RDO refiner (CDEF / loop restoration).
    ///
    /// Keeping the refiner call-scoped rather than storing it on
    /// [`EncodePipeline`] preserves `EncodePipeline: Send` even when the
    /// refiner holds non-`Send` state (such as a `zenpsy_api::PatchSession`).
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError::UnsupportedConfig`] when the pipeline is
    /// configured with [`crate::port_picstruct::PredStructure::RandomAccess`],
    /// and otherwise fails under the same conditions as
    /// [`Self::try_encode_planar`].
    pub fn try_encode_planar_with_filter_rdo(
        &mut self,
        view: &PlanarView<'_>,
        refiner: &mut dyn crate::pipeline::PostFilterRdoRefiner,
    ) -> EncodeResult<Vec<u8>> {
        if self.pred_structure == crate::port_picstruct::PredStructure::RandomAccess {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "post-filter RDO refiner is not supported with PredStructure::RandomAccess",
            )));
        }
        self.try_encode_planar_inner(view, Some(refiner))
    }

    fn try_encode_planar_inner(
        &mut self,
        view: &PlanarView<'_>,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        let expected_w = if self.superres_denom.is_some() {
            self.upscaled_width
        } else {
            self.true_width
        };
        let expected_h = self.true_height;
        match classify_planar_view(view, expected_w, expected_h, self.bit_depth)? {
            PlaneKind::Mono(y) => {
                if self.chroma_420
                    || !matches!(self.chroma_format, None | Some(ChromaFormat::Yuv400))
                {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "monochrome PlanarView requires a monochrome pipeline (no 4:2:0/4:4:4 chroma configured)",
                    )));
                }
                if let Some(why) = self.color_config_error(true) {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
                }
                match self.bit_depth {
                    8 => {
                        let (yd, y_st) = plane_bytes_stride(y)?;
                        self.try_encode_frame_with_refiner(&yd, y_st, filter_refiner)
                    }
                    10 | 12 => {
                        let (ys, y_st) = plane_sample_stride_u16(y)?;
                        self.try_encode_frame_hbd_with_refiner(&ys, y_st, filter_refiner)
                    }
                    _ => Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "bit depth must be 8, 10, or 12",
                    ))),
                }
            }
            PlaneKind::Ycbcr { y, u, v, format } => {
                if format == ChromaFormat::Yuv420
                    && view.chroma_siting() != zenpixels::ChromaSiting::Unknown
                {
                    let declared = av1_chroma_sample_position(view.chroma_siting())
                        .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?;
                    if self.chroma_sample_position != declared {
                        return Err(whereat::at!(EncodeError::UnsupportedConfig(
                            "PlanarView chroma siting must match the configured sequence sample position",
                        )));
                    }
                }
                let configured = self.chroma_format.unwrap_or(ChromaFormat::Yuv400);
                if configured != format {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "PlanarView chroma subsampling does not match pipeline ChromaFormat",
                    )));
                }
                if let Some(why) = self.color_config_error(false) {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
                }
                self.dispatch_3plane(y, u, v, format, filter_refiner)
            }
            PlaneKind::Rgb { g, b, r } => {
                if self.chroma_format != Some(ChromaFormat::Yuv444) {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "planar RGB input requires ChromaFormat::Yuv444 on the pipeline",
                    )));
                }
                if self.color_description.matrix_coefficients != 0 {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "planar RGB input requires CICP matrix_coefficients == 0 (Identity/RGB)",
                    )));
                }
                if let Some(why) = self.color_config_error(false) {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
                }
                // AV1 Identity/RGB codes G in plane 0 (Y), B in plane 1 (Cb), R in plane 2 (Cr).
                self.dispatch_3plane(g, b, r, ChromaFormat::Yuv444, filter_refiner)
            }
        }
    }

    fn dispatch_3plane(
        &mut self,
        p0: PlaneView<'_>,
        p1: PlaneView<'_>,
        p2: PlaneView<'_>,
        format: ChromaFormat,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        match (self.bit_depth, format) {
            (8, ChromaFormat::Yuv420) => {
                let (d0, st0) = plane_bytes_stride(p0)?;
                let (d1, st1) = plane_bytes_stride(p1)?;
                let (d2, st2) = plane_bytes_stride(p2)?;
                self.try_encode_frame_420_strided_with_refiner(
                    &d0,
                    st0,
                    &d1,
                    st1,
                    &d2,
                    st2,
                    filter_refiner,
                )
            }
            (10 | 12, ChromaFormat::Yuv420) => {
                let (y, ys) = plane_sample_stride_u16(p0)?;
                let (u, us) = plane_sample_stride_u16(p1)?;
                let (v, vs) = plane_sample_stride_u16(p2)?;
                self.try_encode_frame_420_hbd_strided_with_refiner(
                    &y,
                    ys,
                    &u,
                    us,
                    &v,
                    vs,
                    filter_refiner,
                )
            }
            (8, ChromaFormat::Yuv444) => {
                let (d0, st0) = plane_bytes_stride(p0)?;
                let (d1, st1) = plane_bytes_stride(p1)?;
                let (d2, st2) = plane_bytes_stride(p2)?;
                self.try_encode_frame_444_strided_with_refiner(
                    &d0,
                    st0,
                    &d1,
                    st1,
                    &d2,
                    st2,
                    filter_refiner,
                )
            }
            (10 | 12, ChromaFormat::Yuv444) => {
                let (y, ys) = plane_sample_stride_u16(p0)?;
                let (u, us) = plane_sample_stride_u16(p1)?;
                let (v, vs) = plane_sample_stride_u16(p2)?;
                self.try_encode_frame_444_hbd_strided_with_refiner(
                    &y,
                    ys,
                    &u,
                    us,
                    &v,
                    vs,
                    filter_refiner,
                )
            }
            (8, ChromaFormat::Yuv422) => {
                let (d0, st0) = plane_bytes_stride(p0)?;
                let (d1, st1) = plane_bytes_stride(p1)?;
                let (d2, st2) = plane_bytes_stride(p2)?;
                self.try_encode_frame_422_strided_with_refiner(
                    &d0,
                    st0,
                    &d1,
                    st1,
                    &d2,
                    st2,
                    filter_refiner,
                )
            }
            (10 | 12, ChromaFormat::Yuv422) => Err(whereat::at!(EncodeError::UnsupportedConfig(
                "ChromaFormat::Yuv422 is unsupported for 10/12-bit planar encoding (only Yuv400, Yuv420, and Yuv444 are supported) [C: rejects]",
            ))),
            _ => Err(whereat::at!(EncodeError::UnsupportedConfig(
                "unsupported bit depth / chroma format combination",
            ))),
        }
    }
}
