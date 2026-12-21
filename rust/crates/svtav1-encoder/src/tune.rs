//! [SVT_HDR_MODE] tune policies (`--tune 0..5`) — the per-tune RD/config
//! deltas reachable on the still/allintra path, making fork mode a full
//! pareto encoder (VQ / PSNR / SSIM / IQ / MS_SSIM / FILM_GRAIN).
//!
//! Still-reachable effects wired from C (hybrid = v4.2-final + fork gates):
//! * **SSIM/IQ/MS_SSIM**: per-16x16 `ssim_rdmult_scaling_factors`
//!   (src_ops_process.c `aom_av1_set_mb_ssim_rdmult_scaling`, incl. the
//!   `alt_ssim_tuning` perceptual-variance variant) scaling the block
//!   lambda by the geometric mean of covered factors
//!   (`aom_av1_set_ssim_rdmult`, mode_decision.c:4117 — no I-slice gate).
//! * **IQ**: still-picture `lambda_weight` curve (enc_mode_config.c:13513),
//!   the constant chroma boost (rc_crf_cqp.c TUNE_IQ arm), the
//!   still-image QM level polynomial (qm.rs `still_get_qmlevel`).
//! * **SSIM**: the pow(x,1.4)/9 chroma boost (fork rc arm).
//! * **IQ/MS_SSIM**: the LF sharpness cap ladder (deblocking_filter.c:1160
//!   — qindex<=112 -> 7, <=160 -> 1, else 0, MIN'd onto the level).
//! * **VQ/FILM_GRAIN**: KEY-frame LF sharpness +2 (min 7).
//!
//! NOT modeled (documented): tune=SSIM/IQ `tune_ssim_level` LVL_3 is
//! `!I_SLICE`-gated in C — never reachable on stills (alt_ssim_tuning's
//! LVL_1 is, and is ported separately); TUNE_VQ's `vq_ctrls` sharpness
//! machinery is video-focused (PORT-NOTE below); TUNE_VMAF (luma unsharp +
//! chroma delta-q) targets 8-bit color CRF/CQP (C-parity under random access,
//! Zen still-image extension outside `SvtParity`).

/// `--tune` values, numbered as every C oracle numbers them: pristine v4.2.0
/// stops at VMAF = 5; the hybrid (`definitions.h:1883-1884`, "renumbered 5->6,
/// mainline owns 5") and Ghost Robot (`definitions.h:1871-1872`) add
/// FILM_GRAIN = 6. The port numbered FILM_GRAIN 5 until 2026-09-25, which made
/// one raw `SVT_FORK_TUNE` value mean VMAF to C and film grain to Rust.
pub const TUNE_VQ: u8 = 0;
pub const TUNE_PSNR: u8 = 1;
pub const TUNE_SSIM: u8 = 2;
pub const TUNE_IQ: u8 = 3;
pub const TUNE_MS_SSIM: u8 = 4;
pub const TUNE_VMAF: u8 = 5;
pub const TUNE_FILM_GRAIN: u8 = 6;

/// C `--tune` selector for the still/allintra path (`enc_handle.c`,
/// `definitions.h:1919`), as a typed enum so the public builder does not
/// expose the raw `u8`.
///
/// Each variant installs the same configuration bundle C's `--tune`
/// applies in `svt_av1_enc_set_parameter` — for [`Iq`](Self::Iq) and
/// [`MsSsim`](Self::MsSsim) that is QM on + still-image levels, sharpness 7,
/// variance boost on/strength 3/curve 2, and (IQ only) `max_tx_size`
/// `qp<=45 ? 32 : 64` plus `screen_content_mode = 3`
/// (`HdrForkConfig::apply_tune_overrides`, docs/tune-iq-port-map.md). The
/// bundle overrides the individual `with_qm`/`with_variance_boost` knobs
/// where they disagree, matching C's apply order.
///
/// Slot 5 is mainline VMAF; slot 6 is Ratchet's film-grain opinionated
/// bundle. [`Vmaf`](Self::Vmaf) is C-parity scoped to random-access CRF —
/// the only shape mainline accepts — and is otherwise a Zen still-image
/// extension. [`FilmGrain`](Self::FilmGrain) is Ratchet-only.
///
/// # Byte-parity vs C is a per-variant property
///
/// `tools/issue9_knobs_gate.sh` records the measured grid. `Psnr` and `Vq`
/// are byte-identical to C on every probed cell. `Ssim`, `Iq` and
/// `MsSsim` additionally engage the per-16x16 SSIM-rdmult scaling
/// (`pow`/`log`/`exp`, port_md_lambda.rs — see its cross-ISA note) and
/// diverge from C decisionally on part of the grid: frame headers match
/// field-for-field and the variance-boost plan is C-exact, but near-tie
/// decisions (first observed: wiener lr-taps) can flip. Those cells are
/// pinned in the gate rather than silently green; decoder-validity of every
/// variant is unaffected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SvtTune {
    /// `--tune 0`: visual quality (VQ). Byte-identical to C on the probed grid.
    Vq,
    /// `--tune 1`: PSNR — the C and port default.
    #[default]
    Psnr,
    /// `--tune 2`: SSIM — SSIM-rdmult scaling only.
    Ssim,
    /// `--tune 3`: image quality (IQ) — C's still-image bundle.
    Iq,
    /// `--tune 4`: MS-SSIM — the IQ bundle without the max-tx/scm extras.
    MsSsim,
    /// `--tune 5`: VMAF — luma unsharp preprocessing plus chroma-delta
    /// compensation. Mainline C accepts this only for random-access CRF;
    /// still-image use is a Zen extension.
    Vmaf,
    /// `--tune 6`: Ratchet film grain — the opinionated `complex_hvs`,
    /// `ac_bias=4` and `tx_bias=1` bundle. Ratchet-only under C parity.
    FilmGrain,
}

impl SvtTune {
    /// The `static_config.tune` value (`definitions.h:1919`).
    pub const fn to_raw(self) -> u8 {
        match self {
            Self::Vq => TUNE_VQ,
            Self::Psnr => TUNE_PSNR,
            Self::Ssim => TUNE_SSIM,
            Self::Iq => TUNE_IQ,
            Self::MsSsim => TUNE_MS_SSIM,
            Self::Vmaf => TUNE_VMAF,
            Self::FilmGrain => TUNE_FILM_GRAIN,
        }
    }

    /// The `--tune` value, or `None` for an out-of-range slot.
    pub const fn from_raw(v: u8) -> Option<Self> {
        match v {
            TUNE_VQ => Some(Self::Vq),
            TUNE_PSNR => Some(Self::Psnr),
            TUNE_SSIM => Some(Self::Ssim),
            TUNE_IQ => Some(Self::Iq),
            TUNE_MS_SSIM => Some(Self::MsSsim),
            TUNE_VMAF => Some(Self::Vmaf),
            TUNE_FILM_GRAIN => Some(Self::FilmGrain),
            _ => None,
        }
    }
}

/// Does this tune run the per-block SSIM rdmult scaling?
pub fn tune_uses_ssim_rdmult(tune: u8) -> bool {
    matches!(tune, TUNE_SSIM | TUNE_IQ | TUNE_MS_SSIM)
}

/// The square `BlockSize` the SSIM rdmult sweeps measure at (4, 8, 16).
fn square_bsize(n: usize) -> svtav1_types::block::BlockSize {
    use svtav1_types::block::BlockSize;
    match n {
        4 => BlockSize::Block4x4,
        8 => BlockSize::Block8x8,
        16 => BlockSize::Block16x16,
        _ => unreachable!("the SSIM rdmult sweeps measure at 4, 8 and 16 only"),
    }
}

/// C `svt_aom_get_perpixel_variance` (src_ops_process.c:2138) — a forward
/// to the tier-1 transcription, [`crate::port_src_ops::get_perpixel_variance`]
/// (this file carried its own copy until 2026-09-04; it agreed on every
/// input — `(sum * sum) >> log2n` and C's `/ (w * h)` coincide because the
/// square is non-negative).
fn perpixel_variance(buf: &[u8], stride: usize, n: usize) -> u32 {
    crate::port_src_ops::get_perpixel_variance(buf, stride, square_bsize(n))
}

/// C `svt_aom_get_perceptual_perpixel_variance` (src_ops_process.c:2173) —
/// a forward to the tier-1 transcription,
/// [`crate::port_src_ops::get_perceptual_perpixel_variance`] (this file
/// carried its own copy until 2026-09-04; equal on every reachable input —
/// a per-pixel variance and its `* weight` product are both below 2^24, so
/// the f32 conversions the two spellings ordered differently are exact).
fn perceptual_perpixel_variance(buf: &[u8], stride: usize, n: usize) -> u32 {
    crate::port_src_ops::get_perceptual_perpixel_variance(buf, stride, square_bsize(n))
}

/// Per-16x16 SSIM rdmult scaling factors for the frame luma (C
/// `aom_av1_set_mb_ssim_rdmult_scaling`). `alt` = the fork's
/// `alt_ssim_tuning` multi-scale perceptual-variance blend (4x4 + 8x8 +
/// 16x16 weighted 0.25/0.5/0.25 of `num_of_var`) which also SKIPS the
/// final geometric-mean normalization.
pub fn ssim_rdmult_factors(
    luma: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    alt: bool,
) -> (alloc::vec::Vec<f64>, usize, usize) {
    let mi_cols = width.div_ceil(4);
    let mi_rows = height.div_ceil(4);
    let num_cols = mi_cols.div_ceil(4);
    let num_rows = mi_rows.div_ceil(4);
    let mut factors = alloc::vec![0.0f64; num_cols * num_rows];
    let mut log_sum = 0.0f64;
    const FACTOR_A: f64 = 67.035434;
    const FACTOR_B: f64 = -0.0021489;
    const FACTOR_C: f64 = 17.492222;

    for row in 0..num_rows {
        for col in 0..num_cols {
            let mut var = 0.0f64;
            let mut num_of_var = 0.0f64;
            if alt {
                // 4x4 sweep (weight 0.015625 each = 0.25 of the total).
                let mut mi_r = row * 4;
                while mi_r < mi_rows && mi_r < (row + 1) * 4 {
                    let mut mi_c = col * 4;
                    while mi_c < mi_cols && mi_c < (col + 1) * 4 {
                        let off = (mi_r * 4) * stride + mi_c * 4;
                        var += f64::from(perceptual_perpixel_variance(&luma[off..], stride, 4));
                        num_of_var += 0.015625;
                        mi_c += 1;
                    }
                    mi_r += 1;
                }
                // 8x8 sweep (weight 0.125 each = 0.5 of the total).
                let mut mi_r = row * 4;
                while mi_r < mi_rows && mi_r < (row + 1) * 4 {
                    let mut mi_c = col * 4;
                    while mi_c < mi_cols && mi_c < (col + 1) * 4 {
                        let off = (mi_r * 4) * stride + mi_c * 4;
                        var += f64::from(perceptual_perpixel_variance(&luma[off..], stride, 8));
                        num_of_var += 0.125;
                        mi_c += 2;
                    }
                    mi_r += 2;
                }
                // The 16x16 itself (0.25 of the total).
                let off = (row * 16) * stride + col * 16;
                var += f64::from(perceptual_perpixel_variance(&luma[off..], stride, 16));
                num_of_var += 0.25;
            } else {
                // Plain 8x8 sweep, unit weights.
                let mut mi_r = row * 4;
                while mi_r < mi_rows && mi_r < (row + 1) * 4 {
                    let mut mi_c = col * 4;
                    while mi_c < mi_cols && mi_c < (col + 1) * 4 {
                        let off = (mi_r * 4) * stride + mi_c * 4;
                        var += f64::from(perpixel_variance(&luma[off..], stride, 8));
                        num_of_var += 1.0;
                        mi_c += 2;
                    }
                    mi_r += 2;
                }
            }
            var /= num_of_var;
            let v = FACTOR_A * (1.0 - (FACTOR_B * var).exp()) + FACTOR_C;
            debug_assert!(v > 17.0 && v < 85.0);
            factors[row * num_cols + col] = v;
            log_sum += v.ln();
        }
    }
    if !alt {
        let norm = (log_sum / (num_rows * num_cols) as f64).exp();
        for f in factors.iter_mut() {
            *f /= norm;
        }
    }
    (factors, num_cols, num_rows)
}

/// Frame-level inputs `aom_av1_set_ssim_rdmult` reads per block
/// (coding_loop.c:373-382 and product_coding_loop.c:9054/:9371 ->
/// mode_decision.c:4060-4110): the per-16x16 scaling factors plus the
/// PICTURE lambdas the scale multiplies — `ed_ctx->pic_full_lambda` /
/// `pic_fast_lambda` at both depths, i.e. `svt_aom_lambda_assign`'s
/// outputs (enc_dec_process.c:176-187). Two things are deliberately
/// ABSENT from those bases: `lambda_weight` and the per-SB
/// stats/qindex modulation — `av1_lambda_assign_md`'s result is
/// overwritten outright, and the ssim scale replaces it.
#[derive(Debug, Clone)]
pub struct SsimRdmult {
    /// `ssim_rdmult_scaling_factors`, indexed `row * num_cols + col`
    /// over the 16x16 grid.
    pub factors: alloc::vec::Vec<f64>,
    pub num_cols: usize,
    pub num_rows: usize,
    /// `ed_ctx->pic_full_lambda[EB_8_BIT_MD]`.
    pub pic_full8: u32,
    /// `ed_ctx->pic_full_lambda[EB_10_BIT_MD]` (or 12-bit equivalent, which
    /// exceeds `u32::MAX` at high QP).
    pub pic_full10: u64,
    /// `ed_ctx->pic_fast_lambda[EB_8_BIT_MD]` — the SAD-table lambda the
    /// inter MV search's `dist_type == SAD` arm prices with
    /// (product_coding_loop.c:1923). `pic_fast_lambda[EB_10_BIT_MD]`
    /// exists in C but has no consumer in this port.
    pub pic_fast8: u32,
}

/// C `aom_av1_set_ssim_rdmult` (mode_decision.c:4117): geometric mean of
/// the 16x16 factors a block covers. `mi_row/mi_col` = the block's mi
/// coords, `bw_mi/bh_mi` = block dims in mi units. Note C's index quirk
/// (row from mi_row/num_mi_W, col from mi_col/num_mi_H — both 4, benign).
pub fn ssim_scale_for_block(
    factors: &[f64],
    num_cols: usize,
    num_rows: usize,
    mi_row: usize,
    mi_col: usize,
    bw_mi: usize,
    bh_mi: usize,
) -> f64 {
    let num_bcols = bw_mi.div_ceil(4);
    let num_brows = bh_mi.div_ceil(4);
    let mut num_of_mi = 0.0f64;
    let mut geom = 1.0f64;
    let mut row = mi_row / 4;
    while row < num_rows && row < mi_row / 4 + num_brows {
        let mut col = mi_col / 4;
        while col < num_cols && col < mi_col / 4 + num_bcols {
            geom *= factors[row * num_cols + col];
            num_of_mi += 1.0;
            col += 1;
        }
        row += 1;
    }
    geom.powf(1.0 / num_of_mi)
}

/// C TUNE_IQ still-picture `lambda_weight` (enc_mode_config.c:13513):
/// `CLIP3(0, 72, MIN(qp*4, (63-qp)*3)) + 128`.
pub fn iq_lambda_weight(picture_qp: u32) -> u32 {
    let qp = picture_qp as i32;
    (qp * 4).min((63 - qp) * 3).clamp(0, 72) as u32 + 128
}

/// Per-tune LF sharpness (deblocking_filter.c:1157, KEY frames): VQ and
/// FILM_GRAIN get `min(7, sharpness+2)`; IQ and MS_SSIM cap by qindex
/// (<=112 -> 7, <=160 -> 1, else 0); other tunes pass through.
pub fn lf_sharpness_for_tune(sharpness: u8, tune: u8, base_qindex: u8) -> u8 {
    match tune {
        TUNE_VQ | TUNE_FILM_GRAIN => (sharpness + 2).min(7),
        TUNE_IQ | TUNE_MS_SSIM => {
            let max = if base_qindex <= 112 {
                7
            } else if base_qindex <= 160 {
                1
            } else {
                0
            };
            sharpness.min(max)
        }
        _ => sharpness,
    }
}

/// Ratchet rc chroma-boost tune arm (`reference/svt-av1-hdr` `rc_crf_cqp.c:550-558`) —
/// for 4:2:0 only `TUNE_IQ` adjusts `chroma_qindex`/`chroma_ac_qindex` before the
/// CICP rampdowns and plane offsets (`TUNE_SSIM` chroma boost was removed in Ratchet).
pub fn tune_chroma_boost(tune: u8, adj: i32) -> i32 {
    match tune {
        TUNE_IQ => (adj / 2 - 14).clamp(0, 12),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iq_lambda_curve_endpoints() {
        assert_eq!(iq_lambda_weight(0), 128);
        assert_eq!(iq_lambda_weight(18), 200); // 18*4=72 cap
        assert_eq!(iq_lambda_weight(39), 200); // (63-39)*3=72 cap
        assert_eq!(iq_lambda_weight(63), 128);
        assert_eq!(iq_lambda_weight(30), 200);
        assert_eq!(iq_lambda_weight(10), 168);
    }

    #[test]
    fn lf_ladder() {
        assert_eq!(lf_sharpness_for_tune(1, TUNE_VQ, 100), 3);
        assert_eq!(lf_sharpness_for_tune(7, TUNE_FILM_GRAIN, 100), 7);
        assert_eq!(lf_sharpness_for_tune(7, TUNE_IQ, 100), 7);
        assert_eq!(lf_sharpness_for_tune(7, TUNE_IQ, 130), 1);
        assert_eq!(lf_sharpness_for_tune(7, TUNE_MS_SSIM, 200), 0);
        assert_eq!(lf_sharpness_for_tune(1, TUNE_PSNR, 100), 1);
    }

    #[test]
    fn chroma_boost_arms() {
        assert_eq!(tune_chroma_boost(TUNE_IQ, 60), 12); // 60/2-14=16 -> clip 12
        assert_eq!(tune_chroma_boost(TUNE_IQ, 20), 0); // 20/2-14=-4 -> 0
        assert_eq!(tune_chroma_boost(TUNE_SSIM, 120), 0);
        assert_eq!(tune_chroma_boost(TUNE_PSNR, 200), 0);
    }

    #[test]
    fn factors_normalized_geomean_one() {
        // Non-alt path: geometric mean of factors is 1 after normalization.
        let luma: alloc::vec::Vec<u8> = (0..128 * 128).map(|i| ((i * 7) % 256) as u8).collect();
        let (f, nc, nr) = ssim_rdmult_factors(&luma, 128, 128, 128, false);
        assert_eq!((nc, nr), (8, 8));
        let g: f64 = f.iter().map(|v| v.ln()).sum::<f64>() / f.len() as f64;
        assert!(g.abs() < 1e-9, "geomean(log) = {g}");
        for &v in &f {
            assert!(v > 0.0);
        }
    }
}

/// C `derive_vq_params` (Globals/enc_handle.c:3279-3285):
/// `vq_ctrls.sharpness_ctrls.ifs` is 1 for `TUNE_VQ`, `TUNE_FILM_GRAIN`, and
/// `TUNE_SSIM` with `alt_ssim_tuning`; 0 for every other tune.
pub fn sharpness_ifs(tune: u8, alt_ssim_tuning: bool) -> bool {
    tune == TUNE_VQ || tune == TUNE_FILM_GRAIN || (alt_ssim_tuning && tune == TUNE_SSIM)
}

#[cfg(test)]
mod sharpness_ifs_tests {
    use super::*;

    /// enc_handle.c:3279-3285, all six tunes on both `alt_ssim_tuning` arms.
    #[test]
    fn matches_derive_vq_params() {
        for alt in [false, true] {
            assert!(sharpness_ifs(TUNE_VQ, alt));
            assert!(sharpness_ifs(TUNE_FILM_GRAIN, alt));
            assert!(!sharpness_ifs(TUNE_PSNR, alt));
            assert!(!sharpness_ifs(TUNE_IQ, alt));
            assert!(!sharpness_ifs(TUNE_MS_SSIM, alt));
            assert_eq!(sharpness_ifs(TUNE_SSIM, alt), alt);
        }
    }

    /// The enum is a 1:1 view of `static_config.tune` values 0..=6.
    #[test]
    fn svt_tune_raw_mapping_is_exact() {
        assert_eq!(SvtTune::Psnr, SvtTune::default());
        for (raw, want) in [
            (0, SvtTune::Vq),
            (1, SvtTune::Psnr),
            (2, SvtTune::Ssim),
            (3, SvtTune::Iq),
            (4, SvtTune::MsSsim),
            (5, SvtTune::Vmaf),
            (6, SvtTune::FilmGrain),
        ] {
            assert_eq!(SvtTune::from_raw(raw), Some(want));
            assert_eq!(want.to_raw(), raw);
        }
        assert_eq!(SvtTune::from_raw(7), None);
        assert_eq!(SvtTune::from_raw(255), None);
    }
}
