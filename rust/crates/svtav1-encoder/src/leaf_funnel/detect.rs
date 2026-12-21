//! The chroma-complexity detector that gates CfL.
//!
//! C's chroma detector (product_coding_loop.c:6095) decides whether a block's
//! chroma is complex enough to be worth evaluating CfL for; on flat-chroma
//! content it never fires, which is what keeps [`super::cfl`] dead there.
//!
//! Split out of `leaf_funnel/mod.rs` on 2026-08-25. PURE CODE MOVEMENT: every
//! item keeps its name, order and effective visibility (file-private became
//! `pub(super)`, the same scope).

// `txb_coeff_satd` / `txb_coeff_satd_hbd` and their `SatdScratch` lived here
// until 2026-09-04. They were the port's POST-HOC transcription of C's tx-type
// SATD early exit: `txt_search` committed the whole `tx_unit` pipeline for a
// candidate and only then re-derived that candidate's residual AND forward
// transform, from scratch, to decide whether to throw the committed result
// away. C runs the same SATD BETWEEN its transform and its quantizer
// (`product_coding_loop.c:4742`), on the coefficients it already has, and
// quantizes only the survivors. That is now what the port does too, inside
// `tx_pipeline::{tx_unit_screened, tx_unit_hbd_screened}` — so the second
// residual, the second transform and the whole two-copy SATD transcription are
// gone rather than merely moved. See `tx_pipeline::SatdScreen`, which also
// records why it is NOT folded into `svtav1_dsp::hadamard::aom_satd`.

/// C `chroma_complexity_check_pred` (product_coding_loop.c:6095), exact:
/// subsampled SADs of the candidate's luma/chroma predictions vs their
/// sources; the CFL gate (`cfl_complexity == COMPONENT_CHROMA`) arms when
/// either chroma SAD exceeds 2x the luma SAD over the chroma-sized
/// region. (The use_var arm only raises chroma_complexity, which has no
/// funnel-visible effect at M6 — tx shortcuts are level 0.)
#[allow(clippy::too_many_arguments)]
pub(super) fn chroma_detector_fires(
    y_src: &[u8],
    y_stride: usize,
    y_off: usize,
    y_pred: &[u8],
    y_pred_stride: usize,
    u_src: &[u8],
    v_src: &[u8],
    u_pred: &[u8],
    v_pred: &[u8],
    c_stride: usize,
    c_off: usize,
    cw: usize,
    chh: usize,
) -> bool {
    let shift = if chh > 8 {
        2usize
    } else if chh > 4 {
        1
    } else {
        0
    };
    let rows = chh >> shift;
    // The subsampled SAD is a strided block SAD — `stride << shift` picks out
    // every (1<<shift)-th row, and each row's `cw` samples are contiguous.
    // `block_sad` sums |a-b| over `rows` rows exactly as the scalar loop did;
    // the sum is pure, so the `cb || cr` early exit short-circuits identically
    // to the old `||` on the three completed sums.
    let sad =
        |a: &[u8], a_off: usize, a_stride: usize, b: &[u8], b_off: usize, b_stride: usize| -> u32 {
            svtav1_dsp::me_sad::block_sad(
                &a[a_off..],
                a_stride << shift,
                &b[b_off..],
                b_stride << shift,
                cw,
                rows,
            )
        };
    let y_dist = sad(y_src, y_off, y_stride, y_pred, 0, y_pred_stride) << 1;
    let cb_dist = sad(u_src, c_off, c_stride, u_pred, 0, cw);
    if cb_dist > y_dist {
        return true;
    }
    sad(v_src, c_off, c_stride, v_pred, 0, cw) > y_dist
}

/// bd10 twin of [`chroma_detector_fires`]: C's `hbd_md` arm of
/// `chroma_complexity_check_pred` (product_coding_loop.c:6048-6072) runs
/// `sad_16b_kernel` over the **10-bit** source and the **10-bit candidate
/// prediction**, with the identical subsample shift and `cb > 2*y ||
/// cr > 2*y` test.
///
/// This is NOT redundant with the u8 form. The PREDICTION does not scale
/// (intra prediction rounds internally — DC averaging, smooth weighting,
/// paeth — so `pred10 != pred8 << 2` in general), and the SOURCE does not
/// either when a real HBD source was supplied: `HBD_SRC` dithers the low
/// bits, so `src10 != src8 << 2` exactly. Both arms therefore read the true
/// u16 planes (`Bd10Rd`'s `y_src10`/`u_src10`/`v_src10`, block-local at
/// strides `w`/`cw`) — the `u8 << shift` approximation flips the comparison
/// on near-ties, and this test is a CfL GATE, so a flip decides whether CfL
/// is evaluated at all.
#[allow(clippy::too_many_arguments)]
pub(super) fn chroma_detector_fires_hbd(
    y_src10: &[u16],
    y_src10_stride: usize,
    y_pred10: &[u16],
    y_pred10_stride: usize,
    u_src10: &[u16],
    v_src10: &[u16],
    u_pred10: &[u16],
    v_pred10: &[u16],
    c_src10_stride: usize,
    cw: usize,
    chh: usize,
) -> bool {
    let shift = if chh > 8 {
        2usize
    } else if chh > 4 {
        1
    } else {
        0
    };
    let rows = chh >> shift;
    let sad = |a: &[u16],
               a_off: usize,
               a_stride: usize,
               b: &[u16],
               b_off: usize,
               b_stride: usize|
     -> u32 {
        let mut s = 0u32;
        for r in 0..rows {
            let ar = a_off + r * (a_stride << shift);
            let br = b_off + r * (b_stride << shift);
            for c in 0..cw {
                s += (i32::from(a[ar + c]) - i32::from(b[br + c])).unsigned_abs();
            }
        }
        s
    };
    let y_dist = sad(y_src10, 0, y_src10_stride, y_pred10, 0, y_pred10_stride) << 1;
    let cb_dist = sad(u_src10, 0, c_src10_stride, u_pred10, 0, cw);
    let cr_dist = sad(v_src10, 0, c_src10_stride, v_pred10, 0, cw);
    cb_dist > y_dist || cr_dist > y_dist
}

/// C `chroma_complexity_check_pred` variance arm (product_coding_loop.c:6172,
/// `use_var == 1`): sets `cfl_complexity = COMPONENT_CHROMA` when either
/// chroma plane's per-pixel source variance exceeds `cplx_th`. Variance is
/// `svt_aom_varianceWxH_c` against a flat-128 reference (== variance around
/// the block mean), then `ROUND_POWER_OF_TWO(var, log2(cw*chh))`.
/// Flat reference plane for the variance arm's `src - 128` — the largest
/// chroma block here is 32x32 (4:2:0 half of a 64x64 luma block); 64x64
/// keeps the buffer safe under any future SB128-style caller.
static FLAT128: [u8; 4096] = [128u8; 4096];

pub(super) fn chroma_var_arm_fires(
    u_src: &[u8],
    v_src: &[u8],
    c_stride: usize,
    c_off: usize,
    cw: usize,
    chh: usize,
    cplx_th: u32,
) -> bool {
    // `variance_diff(src, flat-128)` is `Σ(src-128)² - (Σ(src-128))²/n` —
    // exactly the scalar loop's `sse - (sum*sum)/n` (the kernel applies C's
    // VAR macro with the same truncating i64 division), computed by the SIMD
    // parts kernel.
    let block_var = |src: &[u8]| -> u32 {
        let n = cw * chh;
        let var = if n <= FLAT128.len() {
            svtav1_dsp::variance::variance_diff(&src[c_off..], c_stride, &FLAT128[..n], cw, cw, chh)
        } else {
            let mut sum: i64 = 0;
            let mut sse: i64 = 0;
            for r in 0..chh {
                let row = c_off + r * c_stride;
                for c in 0..cw {
                    let diff = src[row + c] as i64 - 128;
                    sum += diff;
                    sse += diff * diff;
                }
            }
            (sse - (sum * sum) / (n as i64)) as u32
        };
        // block_var = ROUND_POWER_OF_TWO(var, log2(cw*chh)).
        let log2n = (n as i64).trailing_zeros();
        (var + (1 << (log2n - 1))) >> log2n
    };
    block_var(u_src) > cplx_th || block_var(v_src) > cplx_th
}

/// The 10-bit twin of [`chroma_var_arm_fires`]: `vf_hbd_10` on the u16
/// chroma source against a flat `1 << (bd - 1)` reference
/// (`eb_av1_var_offs_hbd`, product_coding_loop.c:6003), then
/// `ROUND_POWER_OF_TWO` the same way.
///
/// `vf_hbd_10` is NOT the raw u16 variance: `svt_aom_highbd_10_variance`
/// (svt_psnr.c:146-163) rounds the 64-bit accumulators down BEFORE the
/// mean-subtraction — `sse = ROUND_POWER_OF_TWO(sse64, 4)` (÷16) and
/// `sum = ROUND_POWER_OF_TWO(sum64, 2)` (÷4) — so the returned variance
/// sits at ~u8 scale, ~1/16 of the naive `Σd² - (Σd)²/n`. Computing the
/// raw u16 variance here instead over-fires the CfL gate ~16x
/// (measured on partial-chroma p1q10: port bv_cr ≈ 170 vs C's 10).
/// Negative `var` is clamped to 0 in C (`var >= 0 ? var : 0`).
pub(super) fn chroma_var_arm_fires_hbd(
    u_src10: &[u16],
    v_src10: &[u16],
    cw: usize,
    chh: usize,
    cplx_th: u32,
    bd: u8,
) -> bool {
    let offs = 1i64 << (bd - 1);
    let block_var = |src: &[u16]| -> u32 {
        let mut sum_l: i64 = 0;
        let mut sse_l: i64 = 0;
        for px in &src[..cw * chh] {
            let diff = i64::from(*px) - offs;
            sum_l += diff;
            sse_l += diff * diff;
        }
        // `highbd_{10,12}_variance` (svt_psnr.c:146): downscale the
        // accumulators by `bd - 8` (sum) / `2 * (bd - 8)` (sse) with
        // ROUND_POWER_OF_TWO before combining — NOT after.
        let sh = u32::from(bd.saturating_sub(8));
        let sse = if sh > 0 {
            (sse_l + (1i64 << (2 * sh - 1))) >> (2 * sh)
        } else {
            sse_l
        };
        let sum = if sh > 0 {
            (sum_l + (1i64 << (sh - 1))) >> sh
        } else {
            sum_l
        };
        let n = (cw * chh) as i64;
        let var = (sse - (sum * sum) / n).max(0) as u32;
        // block_var = ROUND_POWER_OF_TWO(var, log2(cw*chh)).
        let log2n = n.trailing_zeros();
        (var + (1 << (log2n - 1))) >> log2n
    };
    block_var(u_src10) > cplx_th || block_var(v_src10) > cplx_th
}
