use magemath::powf::{Powf, PowfDomain, PowfOptions};
use svtav1_encoder::pipeline::{RdmultFactorsOverride, SbQindexPlan, normalize_sb_delta_q};
use zenpixels::PixelRect;
use zenpsy_api::cues::{CueEvaluation, CueView, RegionKind, SemanticRegion};
use zenpsy_api::{MapView, MetricResult, ScoreScale, SpatialPooling};

use super::SpatialPlan;
use super::config::{PsyRdoConfig, PsySteeringPolicy};
use crate::At;
use crate::avif::{EncodeError, metric_error};

/// Fast SIMD-capable positive-domain `powf` profile (`magemath`) for spatial
/// `L_p` pooling and power-law qstep/lambda steering.
const POWF_POS: u128 = PowfOptions::new()
    .domain(PowfDomain::PositiveNormals)
    .midp()
    .clamp_out_of_bounds()
    .bits();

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
        let next_qs = update_sb_qindexes(
            &base_qs,
            &sb_weights,
            base_qindex,
            bit_depth,
            config.sb_q_strength() * 0.5,
            config.delta_q_res(),
            config.max_sb_delta_q(),
            None,
            None,
            1.0,
            1.0,
        );
        if next_qs.iter().any(|&q| q != base_qindex) {
            Some(SbQindexPlan {
                base_qindex,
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
        let next_rd = update_rdmult_factors(&base_rd, &b16_weights, config.lambda_strength() * 0.5);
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
) -> (f64, f64, f64) {
    match policy {
        PsySteeringPolicy::Auto => {
            let p_norm = match map_spec.spatial_pooling() {
                SpatialPooling::Max => f64::INFINITY,
                SpatialPooling::Lp(p) if p >= 1 => f64::from(p),
                SpatialPooling::Mean | SpatialPooling::Unspecified | _ => 2.0,
            };
            let exponent = match (map_spec.spatial_pooling(), score_spec.scale()) {
                (SpatialPooling::Max, _) => 0.70,
                (_, ScoreScale::PerceptualDistance) => 0.75,
                (_, ScoreScale::LinearEnergy) => 0.50,
                _ => 0.55,
            };
            (p_norm, exponent, 1.0)
        }
        PsySteeringPolicy::Butteraugli => (f64::INFINITY, 0.75, 1.0),
        PsySteeringPolicy::ZensimA => (4.0, 0.50, 1.0),
        PsySteeringPolicy::PowerLaw {
            scale,
            exponent,
            block_p_norm,
        } => (block_p_norm, exponent, scale),
        PsySteeringPolicy::RelativeToScore { tile_scale } => (1.0, 0.55, tile_scale),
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
    b16_out: &mut [f64],
    sb_out: &mut [f64],
) -> MetricResult<()> {
    b16_out.fill(0.0);
    sb_out.fill(0.0);

    let s = cue_weight.clamp(0.0, 1.0);
    let is_max = p_norm.is_infinite();
    let is_mean = !is_max && (p_norm - 1.0).abs() < 1e-6;
    let use_fused_cue_mean = cue.is_some() && s > 0.0 && is_mean;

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
            } else if use_fused_cue_mean {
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

pub(super) fn mean_log_qstep(qs: &[u8], bit_depth: u8) -> f64 {
    if qs.is_empty() {
        return 0.0;
    }
    let sum: f64 = qs
        .iter()
        .map(|&q| f64::from(ac_qstep_for_bd(bit_depth, q).max(1)).ln())
        .sum();
    sum / (qs.len() as f64)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_next_spatial_plan(
    cur: &SpatialPlan,
    sb_densities: &[f64],
    b16_densities: &[f64],
    anchor_mean_ln_qstep: f64,
    rate_ratio: f64,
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
    let next_sb_qindex = if config.sb_q_strength() > 0.0 {
        update_sb_qindexes(
            &cur.sb_qindex,
            sb_densities,
            cur.base_qindex,
            bit_depth,
            config.sb_q_strength() * exponent * step_scale,
            cur.delta_q_res,
            config.max_sb_delta_q(),
            ref_override,
            Some(anchor_mean_ln_qstep),
            rate_ratio,
            step_scale,
        )
    } else {
        cur.sb_qindex.clone()
    };

    let next_rdmult = if config.lambda_strength() > 0.0 {
        update_rdmult_factors(
            &cur.rdmult_factors,
            b16_densities,
            config.lambda_strength() * exponent * step_scale,
        )
    } else {
        cur.rdmult_factors.clone()
    };

    SpatialPlan {
        base_qindex: cur.base_qindex,
        delta_q_res: cur.delta_q_res,
        sb_qindex: next_sb_qindex,
        rdmult_factors: next_rdmult,
    }
}

#[allow(clippy::too_many_arguments)]
fn update_sb_qindexes(
    cur_qs: &[u8],
    densities: &[f64],
    base_qindex: u8,
    bit_depth: u8,
    gain: f64,
    delta_q_res: u8,
    max_sb_delta_q: u8,
    ref_density: Option<f64>,
    anchor_mean_ln_qstep: Option<f64>,
    rate_ratio: f64,
    step_scale: f64,
) -> Vec<u8> {
    if cur_qs.is_empty() || gain <= 0.0 {
        return cur_qs.to_vec();
    }
    let positive_mean = mean_positive(densities);
    let denom = ref_density.unwrap_or(positive_mean);
    if !(denom > 0.0 && denom.is_finite()) {
        return cur_qs.to_vec();
    }

    let n = cur_qs.len().min(densities.len());
    let mut ratios = Vec::with_capacity(n);
    for &d in &densities[..n] {
        ratios.push((d.max(denom * 0.15) / denom).clamp(0.20, 5.0) as f32);
    }
    let mut scales = vec![1.0f32; n];
    // Batch SIMD powf via magemath: higher local distortion -> smaller qstep.
    let _ = Powf::<POWF_POS>::slice(&ratios, &mut scales, (-gain) as f32);

    let base_qstep = f64::from(ac_qstep_for_bd(bit_depth, base_qindex).max(1));
    let mut log_qsteps = Vec::with_capacity(n);
    for (&q, &scale) in cur_qs[..n].iter().zip(scales.iter()) {
        let qstep = f64::from(ac_qstep_for_bd(bit_depth, q).max(1));
        let updated = qstep * f64::from(scale);
        log_qsteps.push(updated.max(1.0).ln());
    }

    // Anchor geometric mean of SB qsteps to the baseline operating point (with
    // gentle proportional rate feedback when actual probe bytes drifted) so
    // spatial bit redistribution stays iso-bitrate instead of drifting rate.
    if ref_density.is_none() && !log_qsteps.is_empty() {
        let target_ln = anchor_mean_ln_qstep.unwrap_or_else(|| base_qstep.ln());
        let rate_shift = if rate_ratio.is_finite() && rate_ratio > 0.0 {
            0.35 * step_scale * rate_ratio.clamp(0.5, 2.0).ln()
        } else {
            0.0
        };
        let mean_ln = log_qsteps.iter().sum::<f64>() / (log_qsteps.len() as f64);
        let shift = (target_ln + rate_shift) - mean_ln;
        for l in &mut log_qsteps {
            *l += shift;
        }
    }

    let lo = i32::from(base_qindex)
        .saturating_sub(i32::from(max_sb_delta_q))
        .max(1);
    let hi = i32::from(base_qindex)
        .saturating_add(i32::from(max_sb_delta_q))
        .min(255);
    let mut qs_i32: Vec<i32> = log_qsteps
        .into_iter()
        .map(|l| i32::from(qstep_to_qindex_for_bd(bit_depth, l.exp())).clamp(lo, hi))
        .collect();

    if delta_q_res > 1 {
        normalize_sb_delta_q(base_qindex, delta_q_res, &mut qs_i32);
    }
    qs_i32.into_iter().map(|q| q.clamp(1, 255) as u8).collect()
}

fn update_rdmult_factors(cur_factors: &[f64], densities: &[f64], gain: f64) -> Vec<f64> {
    if cur_factors.is_empty() || gain <= 0.0 {
        return cur_factors.to_vec();
    }
    let positive_mean = mean_positive(densities);
    if !(positive_mean > 0.0 && positive_mean.is_finite()) {
        return cur_factors.to_vec();
    }

    let n = cur_factors.len().min(densities.len());
    let mut ratios = Vec::with_capacity(n);
    for &d in &densities[..n] {
        ratios.push((d.max(positive_mean * 0.15) / positive_mean).clamp(0.20, 5.0) as f32);
    }
    let mut scales = vec![1.0f32; n];
    // Batch SIMD powf via magemath: higher local distortion -> smaller lambda multiplier.
    let _ = Powf::<POWF_POS>::slice(&ratios, &mut scales, (-gain) as f32);

    let mut log_f = Vec::with_capacity(n);
    for (&f, &scale) in cur_factors[..n].iter().zip(scales.iter()) {
        let updated = (f * f64::from(scale)).clamp(0.25, 4.0);
        log_f.push(updated.ln());
    }
    // Geometric mean normalization to 1.0 preserves average RD tradeoff.
    let mean_ln = log_f.iter().sum::<f64>() / (log_f.len() as f64);
    log_f
        .into_iter()
        .map(|l| (l - mean_ln).exp().clamp(0.25, 4.0))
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
