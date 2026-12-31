use magemath::powf::{Powf, PowfDomain, PowfOptions};
use svtav1_encoder::pipeline::{
    EncodePipeline, RdmultFactorsOverride, SbQindexPlan, normalize_sb_delta_q,
};
use svtav1_types::chroma::ChromaFormat;
use zenpixels::{PixelRect, PlanarView, PlaneRole};
use zenpsy_api::cues::{CueEvaluation, CueView, RegionKind, SemanticRegion};
use zenpsy_api::{MapView, MetricResult, ScoreScale, SpatialPooling};

use super::config::{PsyRdoConfig, PsySteeringPolicy};
use super::{SpatialPlan, ValidatedPsyInput};
use crate::At;
use crate::avif::{EncodeError, SvtTune, metric_error};

/// Fast SIMD-capable positive-domain `powf` profile (`magemath`) for spatial
/// `L_p` pooling and power-law qstep/lambda steering.
const POWF_POS: u128 = PowfOptions::new()
    .domain(PowfDomain::PositiveNormals)
    .midp()
    .clamp_out_of_bounds()
    .bits();

/// Exponent on measured block MSE in the Lagrangian perceptual sensitivity
/// ratio `d_psy / (mse^gamma + delta)` (`1.0` matches exact first-order
/// Lagrangian marginal sensitivity `dD_psy / dMSE` at the encoder's current
/// `lambda`, protecting smooth bokeh from banding while reclaiming bits from
/// high-MSE masked texture).
const SENSITIVITY_MSE_GAMMA: f64 = 1.0;

/// Damping floor added to normalized block MSE (analogous to libaom's `+ K` in
/// `tune_butteraugli`), keeping low-MSE smooth gradients/bokeh near unity
/// sensitivity instead of crushing them.
const SENSITIVITY_MSE_DELTA: f64 = 0.05;

// ============================================================================
// Tier 1 cue pooling & Tier 2 spatial update math
// ============================================================================

pub(super) fn build_cue_overrides<C: CueEvaluation>(
    cues: &C,
    width: u32,
    height: u32,
    base_qindex: u8,
    bit_depth: u8,
    config: &PsyRdoConfig,
) -> Result<(Option<SbQindexPlan>, Option<RdmultFactorsOverride>), At<EncodeError>> {
    let aligned_w = (width as usize).next_multiple_of(8);
    let aligned_h = (height as usize).next_multiple_of(8);
    let sb_cols = aligned_w.div_ceil(64);
    let sb_rows = aligned_h.div_ceil(64);
    let b16_cols = aligned_w.div_ceil(16);
    let b16_rows = aligned_h.div_ceil(16);

    let primary_cue = cues.cues().next();
    let regions = cues.regions();
    if primary_cue.is_none() && regions.is_empty() {
        return Ok((None, None));
    }

    let (b16_weights, sb_weights) = pool_cue_importance_grids(
        primary_cue.as_ref(),
        regions,
        width,
        height,
        b16_cols,
        b16_rows,
        sb_cols,
        sb_rows,
        config.cue_weight(),
    )?;

    let sb_plan = if config.sb_q_strength() > 0.0 {
        let base_qs = vec![base_qindex; sb_cols * sb_rows];
        let (next_base, next_qs) = update_sb_qindexes(
            &base_qs,
            &base_qs,
            &sb_weights,
            None,
            base_qindex,
            base_qindex,
            bit_depth,
            config.sb_q_strength() * 0.5,
            config.delta_q_res(),
            config.max_sb_delta_q(),
            None,
            0.0,
        );
        if next_base != base_qindex || next_qs.iter().any(|&q| q != next_base) {
            Some(SbQindexPlan {
                base_qindex: next_base,
                sb_qindex: next_qs,
                delta_q_res: config.delta_q_res(),
            })
        } else {
            None
        }
    } else {
        None
    };

    let rd_override = if config.lambda_strength() > 0.0 {
        let base_rd = vec![1.0f64; b16_cols * b16_rows];
        let next_rd = update_rdmult_factors(
            &base_rd,
            &b16_weights,
            None,
            None,
            None,
            None,
            b16_cols,
            sb_cols,
            config.lambda_strength() * 0.5,
            0.0,
        );
        if next_rd.iter().any(|&f| (f - 1.0).abs() > 1e-6) {
            Some(RdmultFactorsOverride {
                factors: next_rd,
                num_cols: b16_cols,
                num_rows: b16_rows,
                multiply_tune: config.multiply_tune_rdmult(),
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok((sb_plan, rd_override))
}

/// Compute the active tune's baseline 16x16 `SsimRdmult` factors once when
/// `multiply_tune_rdmult` is active and the tune uses SSIM rdmult modulation.
pub(super) fn compute_tune_rdmult_if_active(
    view: &PlanarView<'_>,
    input: &ValidatedPsyInput,
    bit_depth: u8,
    tune: SvtTune,
    multiply_tune: bool,
) -> Option<Vec<f64>> {
    if !multiply_tune || !matches!(tune, SvtTune::Ssim | SvtTune::Iq | SvtTune::MsSsim) {
        return None;
    }
    let aligned_w = (input.width as usize).next_multiple_of(8);
    let aligned_h = (input.height as usize).next_multiple_of(8);
    let w = input.width as usize;
    let h = input.height as usize;
    let p0 = if input.is_rgb_identity {
        view.plane_by_role(PlaneRole::G)?
    } else {
        view.plane_by_role(PlaneRole::Y)?
    };
    let mut luma8 = vec![0u8; aligned_w * aligned_h];
    let shift = bit_depth.saturating_sub(8);
    for r in 0..h {
        let src_row = p0.row(r as u32);
        let dst_row = &mut luma8[r * aligned_w..(r + 1) * aligned_w];
        if bit_depth == 8 {
            dst_row[..w].copy_from_slice(&src_row[..w]);
        } else {
            for (c, out) in dst_row[..w].iter_mut().enumerate() {
                let v = u16::from_ne_bytes([src_row[c * 2], src_row[c * 2 + 1]]);
                *out = (v >> shift).min(255) as u8;
            }
        }
        if aligned_w > w {
            let edge = dst_row[w - 1];
            dst_row[w..].fill(edge);
        }
    }
    for r in h..aligned_h {
        let (prev, cur) = luma8.split_at_mut(r * aligned_w);
        cur[..aligned_w].copy_from_slice(&prev[(h - 1) * aligned_w..h * aligned_w]);
    }
    let (factors, _, _) =
        svtav1_encoder::tune::ssim_rdmult_factors(&luma8, aligned_w, aligned_w, aligned_h, false);
    Some(factors)
}

/// Compute exact per-16x16 and per-64x64 squared-error MSE (normalized to
/// 8-bit squared-error scale `[0, 65025]`) between the source `PlanarView` and
/// the encoder pipeline's reconstructed planes in a single scan.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_b16_and_sb_mse(
    view: &PlanarView<'_>,
    pipeline: &EncodePipeline<'_>,
    input: &ValidatedPsyInput,
    bit_depth: u8,
    b16_cols: usize,
    b16_rows: usize,
    sb_cols: usize,
    sb_rows: usize,
    b16_mse: &mut [f64],
    sb_mse: &mut [f64],
) {
    b16_mse.fill(0.0);
    sb_mse.fill(0.0);

    let w = input.width as usize;
    let h = input.height as usize;
    let aligned_w = w.next_multiple_of(8);
    let acw = input.chroma_format.chroma_width(aligned_w);
    let ss = usize::from(input.chroma_format == ChromaFormat::Yuv420);
    let has_chroma = input.chroma_format != ChromaFormat::Yuv400;

    let (p0_view, p1_view, p2_view) = if !has_chroma {
        (view.plane_by_role(PlaneRole::Y), None, None)
    } else if input.is_rgb_identity {
        (
            view.plane_by_role(PlaneRole::G),
            view.plane_by_role(PlaneRole::B),
            view.plane_by_role(PlaneRole::R),
        )
    } else {
        (
            view.plane_by_role(PlaneRole::Y),
            view.plane_by_role(PlaneRole::Cb),
            view.plane_by_role(PlaneRole::Cr),
        )
    };
    let Some(p0_v) = p0_view else {
        return;
    };

    let inv_bd_sq = 1.0 / f64::from(1u32 << (2 * bit_depth.saturating_sub(8)));
    let chroma_w = if input.is_rgb_identity { 1.0 } else { 0.25 };
    let mut b16_sum = vec![0.0f64; b16_cols * b16_rows];
    let mut b16_area = vec![0u64; b16_cols * b16_rows];

    if bit_depth > 8
        && let Some((ry16, ru16, rv16)) = pipeline.last_recon10_final.as_ref()
    {
        for r in 0..h {
            let br = r >> 4;
            let srow = p0_v.row(r as u32);
            let rrow = &ry16[r * aligned_w..r * aligned_w + w];
            for c in 0..w {
                let s = u16::from_ne_bytes([srow[c * 2], srow[c * 2 + 1]]);
                let d = f64::from(s) - f64::from(rrow[c]);
                let idx = br * b16_cols + (c >> 4);
                b16_sum[idx] += d * d * inv_bd_sq;
                b16_area[idx] += 1;
            }
        }
        if has_chroma && let (Some(u_v), Some(v_v)) = (p1_view, p2_view) {
            let cw = input.chroma_format.chroma_width(w);
            let ch = input.chroma_format.chroma_height(h);
            let c_area_scale = f64::from(1u32 << (2 * ss)) * chroma_w * inv_bd_sq;
            for cr in 0..ch {
                let br = (cr << ss) >> 4;
                let su = u_v.row(cr as u32);
                let sv = v_v.row(cr as u32);
                let ru = &ru16[cr * acw..cr * acw + cw];
                let rv = &rv16[cr * acw..cr * acw + cw];
                for cc in 0..cw {
                    let du = f64::from(u16::from_ne_bytes([su[cc * 2], su[cc * 2 + 1]]))
                        - f64::from(ru[cc]);
                    let dv = f64::from(u16::from_ne_bytes([sv[cc * 2], sv[cc * 2 + 1]]))
                        - f64::from(rv[cc]);
                    let idx = br * b16_cols + ((cc << ss) >> 4);
                    b16_sum[idx] += (du * du + dv * dv) * c_area_scale;
                }
            }
        }
    } else if let Some((ry8, ru8, rv8)) = pipeline.last_recon.as_ref() {
        for r in 0..h {
            let br = r >> 4;
            let srow = &p0_v.row(r as u32)[..w];
            let rrow = &ry8[r * aligned_w..r * aligned_w + w];
            for c in 0..w {
                let d = i32::from(srow[c]) - i32::from(rrow[c]);
                let idx = br * b16_cols + (c >> 4);
                b16_sum[idx] += f64::from(d * d);
                b16_area[idx] += 1;
            }
        }
        if has_chroma && let (Some(u_v), Some(v_v)) = (p1_view, p2_view) {
            let cw = input.chroma_format.chroma_width(w);
            let ch = input.chroma_format.chroma_height(h);
            let c_area_scale = f64::from(1u32 << (2 * ss)) * chroma_w;
            for cr in 0..ch {
                let br = (cr << ss) >> 4;
                let su = &u_v.row(cr as u32)[..cw];
                let sv = &v_v.row(cr as u32)[..cw];
                let ru = &ru8[cr * acw..cr * acw + cw];
                let rv = &rv8[cr * acw..cr * acw + cw];
                for cc in 0..cw {
                    let du = i32::from(su[cc]) - i32::from(ru[cc]);
                    let dv = i32::from(sv[cc]) - i32::from(rv[cc]);
                    let idx = br * b16_cols + ((cc << ss) >> 4);
                    b16_sum[idx] += f64::from(du * du + dv * dv) * c_area_scale;
                }
            }
        }
    } else {
        return;
    }

    let mut sb_sum = vec![0.0f64; sb_cols * sb_rows];
    let mut sb_area = vec![0u64; sb_cols * sb_rows];
    let norm = if input.is_rgb_identity {
        1.0 / 3.0
    } else if has_chroma {
        1.0 / (1.0 + 2.0 * chroma_w)
    } else {
        1.0
    };
    for br in 0..b16_rows {
        let sbr = br >> 2;
        for bc in 0..b16_cols {
            let bi = br * b16_cols + bc;
            let area = b16_area[bi];
            if area > 0 {
                let s = b16_sum[bi] * norm;
                b16_mse[bi] = s / (area as f64);
                let si = sbr * sb_cols + (bc >> 2);
                sb_sum[si] += s;
                sb_area[si] += area;
            }
        }
    }
    for si in 0..sb_cols * sb_rows {
        if sb_area[si] > 0 {
            sb_mse[si] = sb_sum[si] / (sb_area[si] as f64);
        }
    }
}

/// Single-pass 16x16 cue scan with exact area-weighted 4x4 reduction to 64x64 SBs.
#[allow(clippy::too_many_arguments)]
fn pool_cue_importance_grids(
    cue: Option<&CueView<'_>>,
    regions: &[SemanticRegion],
    width: u32,
    height: u32,
    b16_cols: usize,
    b16_rows: usize,
    sb_cols: usize,
    sb_rows: usize,
    cue_weight: f64,
) -> Result<(Vec<f64>, Vec<f64>), At<EncodeError>> {
    let mut b16_weights = vec![1.0f64; b16_cols * b16_rows];
    let mut sb_weights = vec![1.0f64; sb_cols * sb_rows];
    let s = cue_weight.clamp(0.0, 1.0);
    if s == 0.0 {
        return Ok((b16_weights, sb_weights));
    }

    let mut sb_cue_sum = vec![0.0f64; sb_cols * sb_rows];
    let mut sb_cue_area = vec![0u64; sb_cols * sb_rows];

    for r in 0..b16_rows {
        let y0 = (r as u32) * 16;
        if y0 >= height {
            continue;
        }
        let bh = 16u32.min(height - y0);
        let sbr = r >> 2;
        for c in 0..b16_cols {
            let x0 = (c as u32) * 16;
            if x0 >= width {
                continue;
            }
            let bw = 16u32.min(width - x0);
            let rect = PixelRect::new(x0, y0, bw, bh);
            let area = u64::from(bw) * u64::from(bh);
            let mut imp = 1.0f64;
            if let Some(cv) = cue {
                match cv.mean_rect(rect) {
                    Ok(v) if v.is_finite() && v >= 0.0 => {
                        imp = (1.0 - s) + s * v.max(0.05);
                        let sb_idx = sbr * sb_cols + (c >> 2);
                        sb_cue_sum[sb_idx] += v * (area as f64);
                        sb_cue_area[sb_idx] += area;
                    }
                    Ok(_) => {}
                    Err(e) if e.error().kind() == zenpsy_api::ErrorKind::Degenerate => {}
                    Err(e) => return Err(metric_error(e)),
                }
            }
            imp *= region_boost_for_rect(rect, regions, width, height, s);
            b16_weights[r * b16_cols + c] = imp;
        }
    }

    for sbr in 0..sb_rows {
        let y0 = (sbr as u32) * 64;
        if y0 >= height {
            continue;
        }
        let bh = 64u32.min(height - y0);
        for sbc in 0..sb_cols {
            let x0 = (sbc as u32) * 64;
            if x0 >= width {
                continue;
            }
            let bw = 64u32.min(width - x0);
            let rect = PixelRect::new(x0, y0, bw, bh);
            let sb_idx = sbr * sb_cols + sbc;
            let mut imp = 1.0f64;
            if cue.is_some() && sb_cue_area[sb_idx] > 0 {
                let v = sb_cue_sum[sb_idx] / (sb_cue_area[sb_idx] as f64);
                if v.is_finite() && v >= 0.0 {
                    imp = (1.0 - s) + s * v.max(0.05);
                }
            }
            imp *= region_boost_for_rect(rect, regions, width, height, s);
            sb_weights[sb_idx] = imp;
        }
    }

    Ok((b16_weights, sb_weights))
}

fn region_boost_for_rect(
    rect: PixelRect,
    regions: &[SemanticRegion],
    width: u32,
    height: u32,
    s: f64,
) -> f64 {
    if s <= 0.0 || regions.is_empty() {
        return 1.0;
    }
    let mut mult = 1.0f64;
    for reg in regions {
        if let Some(rr) = reg.to_pixel_rect(width, height)
            && rects_overlap(rect, rr)
        {
            let kind_boost = match reg.kind() {
                RegionKind::Face | RegionKind::Text => 0.80,
                RegionKind::Subject | RegionKind::Focus => 0.50,
                _ => 0.30,
            };
            let mut boost = kind_boost * f64::from(reg.confidence());
            if let Some(core_b) = reg.core_bbox() {
                let core_reg = SemanticRegion::from_unit(reg.kind(), core_b, reg.confidence());
                if let Some(cr) = core_reg.to_pixel_rect(width, height)
                    && rects_overlap(rect, cr)
                {
                    boost *= 1.35;
                }
            }
            mult *= 1.0 + s * boost;
        }
    }
    mult
}

fn rects_overlap(a: PixelRect, b: PixelRect) -> bool {
    let ax1 = a.x.saturating_add(a.width);
    let ay1 = a.y.saturating_add(a.height);
    let bx1 = b.x.saturating_add(b.width);
    let by1 = b.y.saturating_add(b.height);
    a.x < bx1 && b.x < ax1 && a.y < by1 && b.y < ay1
}

pub(super) fn resolve_steering_params(
    policy: PsySteeringPolicy,
    score_spec: &zenpsy_api::ScoreSpec,
    map_spec: &zenpsy_api::ScoreSpec,
) -> (f64, f64, f64, bool) {
    match policy {
        PsySteeringPolicy::Auto => {
            let eff_scale = match map_spec.scale() {
                ScoreScale::Unspecified => score_spec.scale(),
                other => other,
            };
            // Amplitude-scaled density maps (`PerceptualDistance` + `Mean`, d ∝ amp^1)
            // must be pooled as squared energy density `mean(d^2)` before forming the
            // Lagrangian marginal sensitivity ratio `dD_energy / dMSE` (MSE ∝ amp^2).
            if matches!(map_spec.spatial_pooling(), SpatialPooling::Mean)
                && eff_scale == ScoreScale::PerceptualDistance
            {
                return (2.0, 0.50, 1.0, true);
            }
            let p_norm = match map_spec.spatial_pooling() {
                SpatialPooling::Max => f64::INFINITY,
                SpatialPooling::Lp(p) if p >= 1 => f64::from(p),
                SpatialPooling::Mean => 1.0,
                SpatialPooling::Unspecified | _ => 2.0,
            };
            let exponent = match (map_spec.spatial_pooling(), eff_scale) {
                (SpatialPooling::Max, _) => 0.65,
                (_, ScoreScale::LinearEnergy) => 0.50,
                (_, ScoreScale::PerceptualDistance) => 0.65,
                _ => 0.55,
            };
            (p_norm, exponent, 1.0, false)
        }
        PsySteeringPolicy::Butteraugli => (f64::INFINITY, 0.70, 1.0, false),
        PsySteeringPolicy::ZensimA => (4.0, 0.50, 1.0, false),
        PsySteeringPolicy::PowerLaw {
            scale,
            exponent,
            block_p_norm,
        } => (block_p_norm, exponent, scale, false),
        PsySteeringPolicy::RelativeToScore { tile_scale } => (1.0, 0.55, tile_scale, false),
    }
}

/// Scan `map` ONCE at 16x16 resolution and derive 64x64 SB densities via exact
/// area-weighted 4x4 reduction, halving `MapView` walks compared to two passes.
#[allow(clippy::too_many_arguments)]
pub(super) fn pool_b16_and_sb_densities(
    map: &MapView<'_>,
    cue: Option<&CueView<'_>>,
    regions: &[SemanticRegion],
    cue_weight: f64,
    width: u32,
    height: u32,
    b16_cols: usize,
    b16_rows: usize,
    sb_cols: usize,
    sb_rows: usize,
    p_norm: f64,
    tile_scale: f64,
    square_to_energy: bool,
    b16_out: &mut [f64],
    sb_out: &mut [f64],
) -> MetricResult<()> {
    b16_out.fill(0.0);
    sb_out.fill(0.0);

    let s = cue_weight.clamp(0.0, 1.0);
    let is_max = p_norm.is_infinite();
    let is_mean = !is_max && (p_norm - 1.0).abs() < 1e-6;
    let use_fused_cue_mean = cue.is_some() && s > 0.0 && is_mean && !square_to_energy;

    // Accumulators per 64x64 SB for exact 4x4 reduction from 16x16 cells.
    let sb_len = sb_cols * sb_rows;
    let mut sb_acc = vec![0.0f64; sb_len];
    let mut sb_area = vec![0u64; sb_len];
    let mut sb_cue_sum = if cue.is_some() && s > 0.0 && !use_fused_cue_mean {
        vec![0.0f64; sb_len]
    } else {
        Vec::new()
    };
    let mut sb_cue_area = if !sb_cue_sum.is_empty() {
        vec![0u64; sb_len]
    } else {
        Vec::new()
    };

    for r in 0..b16_rows {
        let y0 = (r as u32) * 16;
        if y0 >= height {
            continue;
        }
        let bh = 16u32.min(height - y0);
        let sbr = r >> 2;
        for c in 0..b16_cols {
            let x0 = (c as u32) * 16;
            if x0 >= width {
                continue;
            }
            let bw = 16u32.min(width - x0);
            let rect = PixelRect::new(x0, y0, bw, bh);
            let sb_idx = sbr * sb_cols + (c >> 2);

            let mut val = if use_fused_cue_mean {
                let cv = cue.unwrap();
                let area = u64::from(bw) * u64::from(bh);
                match map.cue_weighted_mean_rect_density(cv, rect, s) {
                    Ok(v) if v.is_finite() && v >= 0.0 => {
                        sb_acc[sb_idx] += v * (area as f64);
                        sb_area[sb_idx] += area;
                        v
                    }
                    Ok(_) => 0.0,
                    Err(e) if e.error().kind() == zenpsy_api::ErrorKind::Degenerate => 0.0,
                    Err(e) => return Err(e),
                }
            } else {
                let (cell_stat, covered) = pool_rect_stat(map, rect, p_norm)?;
                let pooled = if covered == 0 {
                    0.0
                } else if is_max {
                    if cell_stat > sb_acc[sb_idx] {
                        sb_acc[sb_idx] = cell_stat;
                    }
                    sb_area[sb_idx] += covered;
                    cell_stat
                } else if square_to_energy {
                    sb_acc[sb_idx] += cell_stat;
                    sb_area[sb_idx] += covered;
                    cell_stat / (covered as f64)
                } else {
                    sb_acc[sb_idx] += cell_stat;
                    sb_area[sb_idx] += covered;
                    finalize_lp_sum(cell_stat, covered, p_norm)
                };
                if let Some(cv) = cue
                    && s > 0.0
                    && let Ok(cw) = cv.mean_rect(rect)
                    && cw.is_finite()
                    && cw >= 0.0
                {
                    let area = u64::from(bw) * u64::from(bh);
                    sb_cue_sum[sb_idx] += cw * (area as f64);
                    sb_cue_area[sb_idx] += area;
                    pooled * ((1.0 - s) + s * cw)
                } else {
                    pooled
                }
            };

            val *= region_boost_for_rect(rect, regions, width, height, s);
            b16_out[r * b16_cols + c] = (val * tile_scale).max(0.0);
        }
    }

    for sbr in 0..sb_rows {
        let y0 = (sbr as u32) * 64;
        if y0 >= height {
            continue;
        }
        let bh = 64u32.min(height - y0);
        for sbc in 0..sb_cols {
            let x0 = (sbc as u32) * 64;
            if x0 >= width {
                continue;
            }
            let bw = 64u32.min(width - x0);
            let rect = PixelRect::new(x0, y0, bw, bh);
            let sb_idx = sbr * sb_cols + sbc;
            let covered = sb_area[sb_idx];

            let mut val = if covered == 0 {
                0.0
            } else if use_fused_cue_mean || square_to_energy {
                sb_acc[sb_idx] / (covered as f64)
            } else if is_max {
                sb_acc[sb_idx]
            } else {
                finalize_lp_sum(sb_acc[sb_idx], covered, p_norm)
            };

            if !sb_cue_sum.is_empty() && sb_cue_area[sb_idx] > 0 {
                let cw = sb_cue_sum[sb_idx] / (sb_cue_area[sb_idx] as f64);
                if cw.is_finite() && cw >= 0.0 {
                    val *= (1.0 - s) + s * cw;
                }
            }
            val *= region_boost_for_rect(rect, regions, width, height, s);
            sb_out[sb_idx] = (val * tile_scale).max(0.0);
        }
    }

    Ok(())
}

/// Returns `(accumulator, covered_area)` for a single rectangle:
/// - `p_norm == inf`: `(peak, covered)`
/// - `p_norm == 1`: `(sum(d * area), covered)`
/// - `p_norm == 2 / 4 / general`: `(sum(d^p * area), covered)`
fn pool_rect_stat(map: &MapView<'_>, rect: PixelRect, p_norm: f64) -> MetricResult<(f64, u64)> {
    if p_norm.is_infinite() {
        let mut peak = 0.0f64;
        let covered = map.visit_rect_densities(rect, |_, d| {
            if d > peak {
                peak = d;
            }
        })?;
        return Ok((peak, covered));
    }
    if (p_norm - 1.0).abs() < 1e-9 {
        let mut sum = 0.0f64;
        let covered = map.visit_rect_densities(rect, |area, d| {
            sum += d * (area as f64);
        })?;
        return Ok((sum, covered));
    }
    if (p_norm - 2.0).abs() < 1e-9 {
        let mut sum2 = 0.0f64;
        let covered = map.visit_rect_densities(rect, |area, d| {
            if d > 0.0 {
                sum2 += (d * d) * (area as f64);
            }
        })?;
        return Ok((sum2, covered));
    }
    if (p_norm - 4.0).abs() < 1e-9 {
        let mut sum4 = 0.0f64;
        let covered = map.visit_rect_densities(rect, |area, d| {
            if d > 0.0 {
                let d2 = d * d;
                sum4 += (d2 * d2) * (area as f64);
            }
        })?;
        return Ok((sum4, covered));
    }
    let mut sum_p = 0.0f64;
    let covered = map.visit_rect_densities(rect, |area, d| {
        if d > 0.0 {
            sum_p += d.powf(p_norm) * (area as f64);
        }
    })?;
    Ok((sum_p, covered))
}

#[inline]
fn finalize_lp_sum(sum_p: f64, covered: u64, p_norm: f64) -> f64 {
    if covered == 0 || sum_p <= 0.0 {
        return 0.0;
    }
    let mean_p = sum_p / (covered as f64);
    if (p_norm - 1.0).abs() < 1e-9 {
        mean_p
    } else if (p_norm - 2.0).abs() < 1e-9 {
        mean_p.sqrt()
    } else if (p_norm - 4.0).abs() < 1e-9 {
        mean_p.sqrt().sqrt()
    } else {
        mean_p.powf(1.0 / p_norm)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_next_spatial_plan(
    cur: &SpatialPlan,
    init_sb_qindex: &[u8],
    sb_densities: &[f64],
    b16_densities: &[f64],
    sb_mse: &[f64],
    b16_mse: &[f64],
    tune_rdmult: Option<&[f64]>,
    b16_cols: usize,
    sb_cols: usize,
    init_base_qindex: u8,
    rate_qstep_bias: f64,
    rate_lambda_bias: f64,
    bit_depth: u8,
    config: &PsyRdoConfig,
    exponent: f64,
    frame_loss: f64,
    step_scale: f64,
) -> SpatialPlan {
    let ref_override = match config.policy() {
        PsySteeringPolicy::RelativeToScore { .. } if frame_loss > 0.0 => Some(frame_loss),
        _ => config.target_loss(),
    };
    let use_sb_q = config.sb_q_strength() > 0.0;
    let (next_base_qindex, next_sb_qindex) = if use_sb_q {
        update_sb_qindexes(
            &cur.sb_qindex,
            init_sb_qindex,
            sb_densities,
            Some(sb_mse),
            cur.base_qindex,
            init_base_qindex,
            bit_depth,
            config.sb_q_strength() * exponent * step_scale,
            cur.delta_q_res,
            config.max_sb_delta_q(),
            ref_override,
            rate_qstep_bias,
        )
    } else {
        (cur.base_qindex, cur.sb_qindex.clone())
    };

    let next_rdmult = if config.lambda_strength() > 0.0 {
        let cur_base_qstep = f64::from(ac_qstep_for_bd(bit_depth, cur.base_qindex).max(1));
        let cur_sb_lam: Vec<f64> = cur
            .sb_qindex
            .iter()
            .map(|&q| {
                let r = f64::from(ac_qstep_for_bd(bit_depth, q).max(1)) / cur_base_qstep;
                r * r
            })
            .collect();
        let delta_sb_lam: Option<Vec<f64>> = if use_sb_q {
            let next_base_qstep = f64::from(ac_qstep_for_bd(bit_depth, next_base_qindex).max(1));
            Some(
                next_sb_qindex
                    .iter()
                    .zip(cur_sb_lam.iter())
                    .map(|(&nq, &cl)| {
                        let nr = f64::from(ac_qstep_for_bd(bit_depth, nq).max(1)) / next_base_qstep;
                        ((nr * nr) / cl.max(1e-6)).clamp(0.25, 4.0)
                    })
                    .collect(),
            )
        } else {
            None
        };
        update_rdmult_factors(
            &cur.rdmult_factors,
            b16_densities,
            Some(b16_mse),
            Some(&cur_sb_lam),
            delta_sb_lam.as_deref(),
            tune_rdmult,
            b16_cols,
            sb_cols,
            config.lambda_strength() * exponent * step_scale,
            if use_sb_q { 0.0 } else { rate_lambda_bias },
        )
    } else {
        cur.rdmult_factors.clone()
    };

    SpatialPlan {
        base_qindex: next_base_qindex,
        delta_q_res: cur.delta_q_res,
        sb_qindex: next_sb_qindex,
        rdmult_factors: next_rdmult,
    }
}

/// Compute normalized per-block Lagrangian perceptual sensitivity ratios
/// `sens[i] = (d_i / d_act) / ((mse_i / mse_act)^gamma + delta) * (lam_i / lam_act)^gamma`
/// over active blocks (leaving dead-flat/lossless blocks at `1.0`), plus
/// bit-mass weights `sqrt(mse_i / mse_act)` for iso-bitrate centering.
fn compute_sensitivity_ratios(
    densities: &[f64],
    mses: Option<&[f64]>,
    eff_lambdas: Option<&[f64]>,
    ref_density: Option<f64>,
) -> (Vec<f32>, Vec<f64>, Vec<bool>) {
    let n = densities.len();
    let mut ratios = vec![1.0f32; n];
    let mut weights = vec![1.0f64; n];
    let mut active = vec![false; n];

    let pos_mean_d = mean_positive(densities);
    let denom_d = ref_density.unwrap_or(pos_mean_d);
    if !(denom_d > 0.0 && denom_d.is_finite()) {
        return (ratios, weights, active);
    }

    let Some(mse_slice) = mses else {
        // Cue-only / no-recon path: normalize raw importance density directly.
        for i in 0..n {
            ratios[i] = (densities[i].max(denom_d * 0.15) / denom_d).clamp(0.25, 4.0) as f32;
            active[i] = true;
        }
        return (ratios, weights, active);
    };

    let pos_mean_m = mean_positive(&mse_slice[..n]);
    if !(pos_mean_m > 1e-6 && pos_mean_m.is_finite()) {
        return (ratios, weights, active);
    }

    let d_floor = (pos_mean_d * 1e-4).max(1e-12);
    let m_floor = 1e-4;

    let mut sum_d = 0.0f64;
    let mut sum_m = 0.0f64;
    let mut sum_lam_ln = 0.0f64;
    let mut n_act = 0usize;
    for i in 0..n {
        let d = densities[i];
        let m = mse_slice[i];
        if d.is_finite() && m.is_finite() && d >= d_floor && m >= m_floor {
            active[i] = true;
            sum_d += d;
            sum_m += m;
            if let Some(lams) = eff_lambdas {
                sum_lam_ln += lams[i].clamp(0.05, 20.0).ln();
            }
            n_act += 1;
        }
    }
    if n_act == 0 {
        return (ratios, weights, active);
    }

    let mean_d_act = ref_density.unwrap_or(sum_d / (n_act as f64));
    let mean_m_act = sum_m / (n_act as f64);
    let mean_lam_act = if eff_lambdas.is_some() {
        (sum_lam_ln / (n_act as f64)).exp()
    } else {
        1.0
    };

    let mut raw_ln = vec![0.0f64; n];
    let mut w_sum = 0.0f64;
    let mut w_ln_sum = 0.0f64;
    for i in 0..n {
        if !active[i] {
            continue;
        }
        let d_norm = (densities[i] / mean_d_act).max(1e-4);
        let m_norm = (mse_slice[i] / mean_m_act).max(1e-4);
        let lam_norm = eff_lambdas.map_or(1.0, |lams| (lams[i] / mean_lam_act).clamp(0.10, 10.0));
        // Marginal perceptual gain per bit: (d / (m^gamma + delta)) * lam^gamma.
        let sens = (d_norm / (m_norm.powf(SENSITIVITY_MSE_GAMMA) + SENSITIVITY_MSE_DELTA))
            * lam_norm.powf(SENSITIVITY_MSE_GAMMA);
        let ln_s = sens.clamp(0.10, 10.0).ln();
        raw_ln[i] = ln_s;
        let w = m_norm.sqrt().clamp(0.15, 4.0);
        weights[i] = w;
        w_sum += w;
        w_ln_sum += w * ln_s;
    }

    let center_ln = if ref_density.is_none() && w_sum > 0.0 {
        w_ln_sum / w_sum
    } else {
        0.0
    };
    for i in 0..n {
        if active[i] {
            ratios[i] = (raw_ln[i] - center_ln).exp().clamp(0.25, 4.0) as f32;
        }
    }

    (ratios, weights, active)
}

#[allow(clippy::too_many_arguments)]
fn update_sb_qindexes(
    cur_qs: &[u8],
    init_qs: &[u8],
    densities: &[f64],
    sb_mse: Option<&[f64]>,
    cur_base_qindex: u8,
    init_base_qindex: u8,
    bit_depth: u8,
    gain: f64,
    delta_q_res: u8,
    max_sb_delta_q: u8,
    ref_density: Option<f64>,
    rate_qstep_bias: f64,
) -> (u8, Vec<u8>) {
    if cur_qs.is_empty() || gain <= 0.0 {
        return (cur_base_qindex, cur_qs.to_vec());
    }
    let n = cur_qs.len().min(densities.len()).min(init_qs.len());
    let base_qstep = f64::from(ac_qstep_for_bd(bit_depth, cur_base_qindex).max(1));
    let sb_lambdas: Vec<f64> = cur_qs[..n]
        .iter()
        .map(|&q| {
            let r = f64::from(ac_qstep_for_bd(bit_depth, q).max(1)) / base_qstep;
            r * r
        })
        .collect();
    let (ratios, weights, active) = compute_sensitivity_ratios(
        &densities[..n],
        sb_mse.map(|m| &m[..n]),
        sb_mse.map(|_| sb_lambdas.as_slice()),
        ref_density,
    );

    let mut scales = vec![1.0f32; n];
    // Batch SIMD powf via magemath: higher perceptual sensitivity -> smaller qstep.
    let _ = Powf::<POWF_POS>::slice(&ratios, &mut scales, (-gain) as f32);

    let mut log_qsteps = Vec::with_capacity(n);
    for (&q, &scale) in cur_qs[..n].iter().zip(scales.iter()) {
        let qstep = f64::from(ac_qstep_for_bd(bit_depth, q).max(1));
        let updated = qstep * f64::from(scale);
        log_qsteps.push(updated.max(1.0).ln());
    }

    // Center active SBs by bit-mass weights onto `init_qs`'s matching bit-mass
    // weighted mean ln(qstep), then apply the uniform byte-anchored
    // `rate_qstep_bias` so total frame bytes track baseline_bytes rather than
    // drifting up on sparse/bokeh images or wiping out SvtTune::Iq variance boost.
    if ref_density.is_none() && !log_qsteps.is_empty() {
        let (mut w_sum, mut w_ln_sum, mut w_init_sum) = (0.0f64, 0.0f64, 0.0f64);
        for i in 0..n {
            if active[i] {
                let init_ln = f64::from(ac_qstep_for_bd(bit_depth, init_qs[i]).max(1)).ln();
                w_sum += weights[i];
                w_ln_sum += weights[i] * log_qsteps[i];
                w_init_sum += weights[i] * init_ln;
            }
        }
        let shift = if w_sum > 0.0 {
            (w_init_sum / w_sum + rate_qstep_bias) - (w_ln_sum / w_sum)
        } else {
            rate_qstep_bias
        };
        if shift.abs() > 1e-12 {
            for l in &mut log_qsteps {
                *l += shift;
            }
        }
    }

    let raw_qs: Vec<u8> = log_qsteps
        .iter()
        .map(|l| qstep_to_qindex_for_bd(bit_depth, l.exp()).clamp(1, 255))
        .collect();

    // Recenter frame `base_qindex` around the byte-anchored SB median so
    // `±max_sb_delta_q` stays symmetric when `rate_qstep_bias` shifts the frame.
    let next_base = if ref_density.is_none() && rate_qstep_bias.abs() > 1e-4 {
        let mut sorted = raw_qs.clone();
        sorted.sort_unstable();
        let med = i32::from(sorted[sorted.len() / 2]);
        let b_lo = i32::from(init_base_qindex).saturating_sub(20).max(1);
        let b_hi = i32::from(init_base_qindex).saturating_add(20).min(255);
        med.clamp(b_lo, b_hi) as u8
    } else {
        cur_base_qindex
    };

    // Preserve any pre-existing per-SB variance boost (e.g. SvtTune::Iq) by
    // clamping perceptual deviation around each SB's shifted initial qindex.
    let base_shift = i32::from(next_base) - i32::from(init_base_qindex);
    let max_dq = i32::from(max_sb_delta_q);
    let mut qs_i32: Vec<i32> = raw_qs
        .into_iter()
        .zip(init_qs[..n].iter().copied())
        .map(|(q, iq)| {
            let center = (i32::from(iq) + base_shift).clamp(1, 255);
            let lo = center.saturating_sub(max_dq).max(1);
            let hi = center.saturating_add(max_dq).min(255);
            i32::from(q).clamp(lo, hi)
        })
        .collect();

    if delta_q_res > 1 {
        normalize_sb_delta_q(next_base, delta_q_res, &mut qs_i32);
    }
    let next_qs = qs_i32.into_iter().map(|q| q.clamp(1, 255) as u8).collect();
    (next_base, next_qs)
}

#[allow(clippy::too_many_arguments)]
fn update_rdmult_factors(
    cur_factors: &[f64],
    densities: &[f64],
    b16_mse: Option<&[f64]>,
    sb_lam_ratios: Option<&[f64]>,
    delta_sb_lam: Option<&[f64]>,
    tune_rdmult: Option<&[f64]>,
    b16_cols: usize,
    sb_cols: usize,
    gain: f64,
    rate_lambda_bias: f64,
) -> Vec<f64> {
    if cur_factors.is_empty() || gain <= 0.0 {
        return cur_factors.to_vec();
    }
    let n = cur_factors.len().min(densities.len());

    let eff_lams = b16_mse.map(|_| {
        let mut lams = Vec::with_capacity(n);
        for i in 0..n {
            let br = i / b16_cols;
            let bc = i % b16_cols;
            let sb_idx = (br >> 2) * sb_cols + (bc >> 2);
            let sb_l = sb_lam_ratios
                .and_then(|s| s.get(sb_idx).copied())
                .unwrap_or(1.0);
            let tune_l = tune_rdmult.and_then(|t| t.get(i).copied()).unwrap_or(1.0);
            lams.push((sb_l * tune_l * cur_factors[i]).clamp(0.05, 20.0));
        }
        lams
    });

    let (ratios, weights, active) = compute_sensitivity_ratios(
        &densities[..n],
        b16_mse.map(|m| &m[..n]),
        eff_lams.as_deref(),
        None,
    );

    let mut scales = vec![1.0f32; n];
    // Batch SIMD powf via magemath: higher perceptual sensitivity -> smaller lambda multiplier.
    let _ = Powf::<POWF_POS>::slice(&ratios, &mut scales, (-gain) as f32);

    let mut log_f = Vec::with_capacity(n);
    for (i, (&f, &scale)) in cur_factors[..n].iter().zip(scales.iter()).enumerate() {
        // Orthogonal decomposition: divide out any spatial lambda shift that
        // `update_sb_qindexes` just applied on this iteration so `sb_lam * rdmult`
        // tracks the exact 16x16 Lagrangian target without double-counting.
        let d_sb = if let Some(ds) = delta_sb_lam {
            let sb_idx = ((i / b16_cols) >> 2) * sb_cols + ((i % b16_cols) >> 2);
            ds.get(sb_idx).copied().unwrap_or(1.0)
        } else {
            1.0
        };
        let updated = (f * f64::from(scale) / d_sb).clamp(0.25, 4.0);
        log_f.push(updated.ln());
    }

    // Bit-mass weighted frame centering + byte-anchored rate bias so 16x16
    // lambda redistribution stays iso-bitrate without drifting on sparse scenes.
    let (mut w_sum, mut w_ln) = (0.0f64, 0.0f64);
    for i in 0..n {
        if active[i] {
            w_sum += weights[i];
            w_ln += weights[i] * log_f[i];
        }
    }
    let mean_ln = if w_sum > 0.0 {
        w_ln / w_sum
    } else {
        log_f.iter().sum::<f64>() / (log_f.len() as f64)
    };
    for l in &mut log_f {
        *l = (*l - mean_ln) + rate_lambda_bias;
    }

    log_f
        .into_iter()
        .map(|l| l.exp().clamp(0.25, 4.0))
        .collect()
}

fn mean_positive(values: &[f64]) -> f64 {
    let mut sum = 0.0f64;
    let mut cnt = 0usize;
    for &d in values {
        if d.is_finite() && d > 0.0 {
            sum += d;
            cnt += 1;
        }
    }
    if cnt > 0 { sum / (cnt as f64) } else { 0.0 }
}

#[inline]
fn ac_qstep_for_bd(bit_depth: u8, qindex: u8) -> u16 {
    match bit_depth {
        10 => svtav1_encoder::bd10::ac_qlookup_10(qindex) as u16,
        12 => svtav1_encoder::bd10::ac_qlookup_12(qindex) as u16,
        _ => svtav1_dsp::quant_tables::AC_QLOOKUP_8[usize::from(qindex)] as u16,
    }
}

/// Binary search over the monotonic AC qstep table `1..=255` (8 comparisons
/// instead of a 255-element linear scan).
fn qstep_to_qindex_for_bd(bit_depth: u8, target_qstep: f64) -> u8 {
    let mut lo = 1u16;
    let mut hi = 255u16;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if f64::from(ac_qstep_for_bd(bit_depth, mid as u8)) < target_qstep {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let cand_hi = lo as u8;
    if cand_hi <= 1 {
        return 1;
    }
    let cand_lo = cand_hi - 1;
    let err_lo = (f64::from(ac_qstep_for_bd(bit_depth, cand_lo)) - target_qstep).abs();
    let err_hi = (f64::from(ac_qstep_for_bd(bit_depth, cand_hi)) - target_qstep).abs();
    if err_hi < err_lo { cand_hi } else { cand_lo }
}

#[cfg(test)]
mod tests {
    use super::{pool_b16_and_sb_densities, resolve_steering_params};
    use crate::psy_rdo::config::PsySteeringPolicy;
    use zenpsy_api::{Direction, MapView, ScoreScale, ScoreSpec, SpatialPooling};

    #[test]
    fn perceptual_distance_mean_map_squares_to_energy_density() {
        let score_spec = ScoreSpec::new("s", Direction::Lower)
            .with_perfect(0.0)
            .with_scale(ScoreScale::PerceptualDistance);
        let pd_map_spec = ScoreSpec::new("m", Direction::Lower)
            .with_perfect(0.0)
            .with_scale(ScoreScale::PerceptualDistance)
            .with_spatial_pooling(SpatialPooling::Mean);
        let en_map_spec = ScoreSpec::new("m", Direction::Lower)
            .with_perfect(0.0)
            .with_scale(ScoreScale::LinearEnergy)
            .with_spatial_pooling(SpatialPooling::Mean);
        let max_map_spec = ScoreSpec::new("m", Direction::Lower)
            .with_perfect(0.0)
            .with_scale(ScoreScale::PerceptualDistance)
            .with_spatial_pooling(SpatialPooling::Max);

        let (p_pd, e_pd, _, sq_pd) =
            resolve_steering_params(PsySteeringPolicy::Auto, &score_spec, &pd_map_spec);
        assert_eq!((p_pd, e_pd, sq_pd), (2.0, 0.50, true));

        let (p_en, e_en, _, sq_en) =
            resolve_steering_params(PsySteeringPolicy::Auto, &score_spec, &en_map_spec);
        assert_eq!((p_en, e_en, sq_en), (1.0, 0.50, false));

        let (p_mx, e_mx, _, sq_mx) =
            resolve_steering_params(PsySteeringPolicy::Auto, &score_spec, &max_map_spec);
        assert!(p_mx.is_infinite() && (e_mx - 0.65).abs() < 1e-12 && !sq_mx);

        // Verify exact mean(d^2) pooling on a 16x16 block with half 1.0 and half 3.0 -> mean(d^2) = 5.0
        let mut buf = vec![1.0f32; 16 * 16];
        for v in &mut buf[128..] {
            *v = 3.0;
        }
        let mv = MapView::from_f32(&pd_map_spec, &buf, 16, 16).unwrap();
        let mut b16 = [0.0f64; 1];
        let mut sb = [0.0f64; 1];
        pool_b16_and_sb_densities(
            &mv,
            None,
            &[],
            0.0,
            16,
            16,
            1,
            1,
            1,
            1,
            p_pd,
            1.0,
            sq_pd,
            &mut b16,
            &mut sb,
        )
        .unwrap();
        assert!(
            (b16[0] - 5.0).abs() < 1e-6,
            "expected mean(d^2)=5.0, got {}",
            b16[0]
        );
        assert!(
            (sb[0] - 5.0).abs() < 1e-6,
            "expected sb mean(d^2)=5.0, got {}",
            sb[0]
        );
    }
}
