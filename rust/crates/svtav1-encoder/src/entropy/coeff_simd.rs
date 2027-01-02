//! SIMD fill for the coefficient level map (`svt_av1_txb_init_levels_c`).
//!
//! [`fill_levels`] is the per-txb inner map used by [`crate::entropy::coeff_c::txb_init_levels`]:
//! `levels[r*(width+4) + c] = min(|coeff[r*width + c]|, 127)` on the
//! body-anchored sub-slice, plus each row's `TX_PAD_HOR` pad zeros. It is a
//! pure, independent per-element map (integer `abs` → clamp to `INT8_MAX` →
//! narrow to `u8`) with no cross-element reduction, so the columns of a row map
//! directly onto SIMD lanes and the result is **bit-identical** to the scalar
//! reference by construction. Called once per transform block on the coeff-
//! coding hot path (RDOQ trellis in `quant.rs`, plus `pd0`/`leaf_funnel`).
//!
//! Dispatched via archmage (`incant!([v3, neon, scalar])`) — the AVX2 `v3` arm
//! is the tuned path; the scalar core ([`fill_levels_core`], a verbatim copy of
//! the original inner loop) is the reference and the fallback for narrow (`width
//! == 4`) blocks and non-x86 targets. Proven equal to the exported real-C
//! `svt_av1_txb_init_levels_c` under **every** dispatch tier in
//! `tests/c_parity.rs::txb_init_levels_simd_matches_c`.

use archmage::prelude::*;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use crate::entropy::coeff_c::{TX_CLASS_2D, TX_CLASS_HORIZ, nz_map_ctx_offset_1d, txb_bwl};
use crate::entropy::coeff_c::{TX_PAD_HOR, TX_SIZES_ALL, nz_map_ctx_offset_2d, txb_high, txb_wide};

/// Fill the coefficient level map. `levels_buf` is the body-anchored
/// sub-slice [`crate::entropy::coeff_c::txb_init_levels`] carves from the
/// scratch; this writes every byte of the body — `height` rows of `width`
/// values plus the row's `TX_PAD_HOR` trailing zeros (C's
/// `*(int32_t*)(ls + width) = 0` per row). The vertical pad below the body is
/// the scratch's permanently-zero tail, never written.
pub(crate) fn fill_levels(coeff: &[i32], width: usize, height: usize, levels_buf: &mut [u8]) {
    incant!(
        fill_levels_impl(coeff, width, height, levels_buf),
        [v3, neon, scalar]
    )
}

/// Scalar reference — byte-for-byte the `txb_init_levels` inner loop
/// (`svt_av1_txb_init_levels_c`, rd_cost.c:93): `width` values then the
/// 4-byte pad store per row. The AVX2 path is proven
/// identical to this against real C in `tests/c_parity.rs`.
#[inline]
fn fill_levels_core(coeff: &[i32], width: usize, height: usize, levels_buf: &mut [u8]) {
    match width {
        4 => fill_rows_core::<4>(coeff, height, levels_buf),
        8 => fill_rows_core::<8>(coeff, height, levels_buf),
        16 => fill_rows_core::<16>(coeff, height, levels_buf),
        32 => fill_rows_core::<32>(coeff, height, levels_buf),
        _ => {
            let stride = width + TX_PAD_HOR;
            for r in 0..height {
                let cb = r * width;
                let db = r * stride;
                for c in 0..width {
                    levels_buf[db + c] = coeff[cb + c].unsigned_abs().min(127) as u8;
                }
                // C's `*(int32_t*)(ls + width) = 0`.
                levels_buf[db + width..db + stride].fill(0);
            }
        }
    }
}

/// The scalar row fill with `W` const-generic: inside `c < W` the `row[c]`
/// bound is provably in-range, and `row[W..s]` lowers to one fixed store —
/// C's `*(int32_t*)(ls + width) = 0`.
#[inline]
fn fill_rows_core<const W: usize>(coeff: &[i32], height: usize, levels_buf: &mut [u8]) {
    let s: usize = W + TX_PAD_HOR;
    for (src_row, row) in coeff[..height * W]
        .as_chunks::<W>()
        .0
        .iter()
        .zip(levels_buf[..height * s].chunks_exact_mut(s))
    {
        for c in 0..W {
            row[c] = src_row[c].unsigned_abs().min(127) as u8;
        }
        row[W..s].fill(0);
    }
}

fn fill_levels_impl_scalar(
    _token: ScalarToken,
    coeff: &[i32],
    width: usize,
    height: usize,
    levels_buf: &mut [u8],
) {
    fill_levels_core(coeff, width, height, levels_buf);
}

/// NEON fill, the twin of [`fill_levels_impl_v3`]: each row of `width`
/// coefficients (8/16/32 here; `width == 4` falls back to the scalar core) is
/// packed 8 columns at a time.
#[cfg(target_arch = "aarch64")]
#[arcane]
fn fill_levels_impl_neon(
    token: NeonToken,
    coeff: &[i32],
    width: usize,
    height: usize,
    levels_buf: &mut [u8],
) {
    match width {
        8 => fill_rows_neon::<8>(token, coeff, height, levels_buf),
        16 => fill_rows_neon::<16>(token, coeff, height, levels_buf),
        32 => fill_rows_neon::<32>(token, coeff, height, levels_buf),
        // Only BLOCK width 4 (a row is a single 4-lane group with a 4-byte pad
        // gap to the next row's destination); not worth a masked path.
        _ => fill_levels_core(coeff, width, height, levels_buf),
    }
}

/// The NEON twin of [`fill_rows_v3`]: `W` const-generic so the per-chunk and
/// pad bounds are compile-time.
#[cfg(target_arch = "aarch64")]
#[rite]
fn fill_rows_neon<const W: usize>(
    token: NeonToken,
    coeff: &[i32],
    height: usize,
    levels_buf: &mut [u8],
) {
    let s: usize = W + TX_PAD_HOR;
    for (src_row, row) in coeff[..height * W]
        .chunks_exact(W)
        .zip(levels_buf[..height * s].chunks_exact_mut(s))
    {
        let mut c = 0usize;
        while c + 8 <= W {
            let src: &[i32; 8] = src_row[c..c + 8].try_into().unwrap();
            let dst: &mut [u8; 8] = (&mut row[c..c + 8]).try_into().unwrap();
            pack8_neon(token, src, dst);
            c += 8;
        }
        row[W..s].fill(0);
    }
}

/// Map 8 contiguous `i32` coefficients to 8 `u8` levels `min(|x|, 127)`.
///
/// Same exactness argument as [`fill_levels_impl_v3`], and it turns on the same
/// detail: `vabsq_s32(i32::MIN)` yields `0x8000_0000` (ARM's SABS does not
/// saturate), which read as UNSIGNED is 2^31 and therefore min-clamps to 127 —
/// exactly what Rust's `unsigned_abs().min(127)` gives. Doing the min as
/// `vminq_s32` instead would read that bit pattern as negative and store 0,
/// which is why the compare is `vminq_u32` on the reinterpreted vector. Values
/// are then in `[0, 127]`, so the two narrowing steps cannot lose anything.
#[cfg(target_arch = "aarch64")]
#[rite]
fn pack8_neon(_token: NeonToken, src: &[i32; 8], dst: &mut [u8; 8]) {
    let lo: &[i32; 4] = src[..4].try_into().unwrap();
    let hi: &[i32; 4] = src[4..].try_into().unwrap();
    let cap = vdupq_n_u32(127);
    let a0 = vminq_u32(vreinterpretq_u32_s32(vabsq_s32(vld1q_s32(lo))), cap);
    let a1 = vminq_u32(vreinterpretq_u32_s32(vabsq_s32(vld1q_s32(hi))), cap);
    let n16 = vcombine_u16(vmovn_u32(a0), vmovn_u32(a1));
    vst1_u8(dst, vmovn_u16(n16));
}

/// AVX2 fill. Each row of `width` coefficients (`width` ∈ {8, 16, 32} on this
/// arm — `width == 4` blocks fall back to the scalar core) is packed 8 columns
/// at a time. Byte-identical to [`fill_levels_core`]: `_mm256_abs_epi32` then an
/// **unsigned** `_mm256_min_epu32` against `INT8_MAX` reproduces Rust's
/// `i32::unsigned_abs().min(127)` for the *entire* `i32` domain — including
/// `i32::MIN`, whose `abs_epi32` overflows to `0x8000_0000` but, read as
/// unsigned (`2^31`), still min-clamps to 127 exactly as `unsigned_abs()` does.
/// The two `packus` stages saturate to `[0, 255]`, a no-op on the ≤127 values.
#[cfg(target_arch = "x86_64")]
#[arcane]
fn fill_levels_impl_v3(
    token: Desktop64,
    coeff: &[i32],
    width: usize,
    height: usize,
    levels_buf: &mut [u8],
) {
    match width {
        8 => fill_rows_v3::<8>(token, coeff, height, levels_buf),
        16 => fill_rows_v3::<16>(token, coeff, height, levels_buf),
        32 => fill_rows_v3::<32>(token, coeff, height, levels_buf),
        // Only BLOCK width 4 (a row is a single 4-lane group with a 4-byte pad
        // gap to the next row's destination); not worth a masked path.
        _ => fill_levels_core(coeff, width, height, levels_buf),
    }
}

/// The AVX2 row fill with `W` const-generic: `W`/`W + TX_PAD_HOR` are
/// compile-time, so inside `c + 8 <= W` every `row[c..c + 8]` bound is
/// provably in-range and the 4-byte pad store lowers to one fixed store — the
/// shape of C's `svt_av1_txb_init_levels_avx2` inner loop, not a checked-slice
/// one.
#[cfg(target_arch = "x86_64")]
#[rite]
fn fill_rows_v3<const W: usize>(
    token: Desktop64,
    coeff: &[i32],
    height: usize,
    levels_buf: &mut [u8],
) {
    let s: usize = W + TX_PAD_HOR;
    for (src_row, row) in coeff[..height * W]
        .as_chunks::<W>()
        .0
        .iter()
        .zip(levels_buf[..height * s].chunks_exact_mut(s))
    {
        let mut c = 0usize;
        while c + 8 <= W {
            let src: &[i32; 8] = src_row[c..c + 8].try_into().unwrap();
            let dst: &mut [u8; 8] = (&mut row[c..c + 8]).try_into().unwrap();
            pack8_v3(token, src, dst);
            c += 8;
        }
        // C's `*(int32_t*)(ls + width) = 0` — `s - W == TX_PAD_HOR` is a
        // compile-time constant, so this lowers to one fixed-size store.
        row[W..s].fill(0);
    }
}

/// Map 8 contiguous `i32` coefficients to 8 `u8` levels `min(|x|, 127)` and
/// store them. See [`fill_levels_impl_v3`] for the exactness argument.
#[cfg(target_arch = "x86_64")]
#[rite]
fn pack8_v3(_token: Desktop64, src: &[i32; 8], dst: &mut [u8; 8]) {
    let v = _mm256_loadu_si256(src);
    let a = _mm256_abs_epi32(v);
    let clamped = _mm256_min_epu32(a, _mm256_set1_epi32(127));
    // Narrow i32x8 -> u8x8: packus i32->u16 (lane-crossing pair, order v0..v7),
    // then u16->u8; the low 8 bytes hold v0..v7. No saturation on 0..127.
    let lo = _mm256_castsi256_si128(clamped);
    let hi = _mm256_extracti128_si256::<1>(clamped);
    let packed16 = _mm_packus_epi32(lo, hi);
    let packed8 = _mm_packus_epi16(packed16, packed16);
    _mm_storeu_si64(dst, packed8);
}

// ---------------------------------------------------------------------------
// nz-map coefficient contexts (`svt_av1_get_nz_map_contexts`)
// ---------------------------------------------------------------------------
//
// For every coefficient position the context is `min((Σ min(neighbour,3)+1)>>1,
// 4) + position_base`, summing a fixed 5-neighbour stencil of the padded level
// map. The scalar `_c` reference walks the block in *scan* order and writes only
// `scan[0..eob]`; the production C SIMD kernel (`svt_av1_get_nz_map_contexts_sse2`
// / `_avx2`, the RTCD default) instead fills the **whole** padded block in raster
// order (contiguous 16-byte neighbour loads, no scattered gathers) and then
// stamps the single scan-last (eob) position with its scan-index context. Both
// agree at every scan position — the only ones any caller reads (verified for
// both port call sites; see [`crate::entropy::coeff_c::get_nz_map_contexts`]).
//
// The `v3` arm below IS the `_sse2` kernel: it writes the raster contexts
// directly into `coeff_contexts` (16 positions per iteration — one row chunk at
// width ≥ 16, 4 rows at width 4, 2 rows at width 8, exactly C's
// `load_levels_{16x1,4x4,8x2}x5` shapes), applies the 2D DC zero, and stamps
// the scan-last position. The scalar (and NEON, until a NEON kernel is ported)
// arm runs the scan-order `_c` loop — the same per-arch split as C's RTCD.

/// Packed offset table for `TX_CLASS_2D` across all 19 `TX_SIZES_ALL`.
///
/// Unlike `QM_OFFSET`, `nz_map_ctx_offset_2d` branches on `width < height` vs
/// `width > height` using the *unadjusted* dimensions, so `TX_32X64` (idx 11)
/// and `TX_64X32` (idx 12) differ from `TX_32X32` (idx 3), while `TX_64X64`
/// (idx 4) aliases `TX_32X32`, `TX_16X64` (idx 17) aliases `TX_16X32` (idx 9),
/// and `TX_64X16` (idx 18) aliases `TX_32X16` (idx 10). Packing only the 16
/// distinct matrices cuts `.rodata`/`.data` from 58,368 B to 5,392 B (an 11x
/// smaller L1d footprint for RDOQ `nz_offset_2d`).
const NZ_2D_TOTAL: usize = 5392;
const NZ_2D_OFFSET: [usize; TX_SIZES_ALL] = [
    0,    // 0: 4x4 (16)
    16,   // 1: 8x8 (64)
    80,   // 2: 16x16 (256)
    336,  // 3: 32x32 (1024)
    336,  // 4: 64x64 -> aliases 32x32
    1360, // 5: 4x8 (32)
    1392, // 6: 8x4 (32)
    1424, // 7: 8x16 (128)
    1552, // 8: 16x8 (128)
    1680, // 9: 16x32 (512)
    2192, // 10: 32x16 (512)
    2704, // 11: 32x64 (1024)
    3728, // 12: 64x32 (1024)
    4752, // 13: 4x16 (64)
    4816, // 14: 16x4 (64)
    4880, // 15: 8x32 (256)
    5136, // 16: 32x8 (256)
    1680, // 17: 16x64 -> aliases 16x32
    2192, // 18: 64x16 -> aliases 32x16
];

/// Distinct `TX_CLASS_2D` sizes in `NZ_2D_OFFSET` order.
const NZ_2D_DISTINCT: [usize; 16] = [0, 1, 2, 3, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

static NZ_OFFSET_2D: [u8; NZ_2D_TOTAL] = build_nz_offset_2d();

const fn build_nz_offset_2d() -> [u8; NZ_2D_TOTAL] {
    let mut t = [0u8; NZ_2D_TOTAL];
    let mut k = 0usize;
    while k < NZ_2D_DISTINCT.len() {
        let ts = NZ_2D_DISTINCT[k];
        let base = NZ_2D_OFFSET[ts];
        let n = txb_wide(ts) * txb_high(ts);
        let mut idx = 0usize;
        while idx < n {
            t[base + idx] = nz_map_ctx_offset_2d(ts, idx) as u8;
            idx += 1;
        }
        k += 1;
    }
    t
}

/// The TX_CLASS_2D plane of `NZ_OFFSET` — C's `eb_av1_nz_map_ctx_offset`
/// (coefficients.c:1551), which `get_nz_map_ctx_from_stats` reads as ONE byte
/// (coefficients.h:178).
#[inline]
pub(crate) fn nz_offset_2d(tx_size: usize, coeff_idx: usize) -> usize {
    debug_assert!(coeff_idx < txb_wide(tx_size) * txb_high(tx_size));
    NZ_OFFSET_2D[NZ_2D_OFFSET[tx_size] + coeff_idx] as usize
}

/// Packed 1D (`TX_CLASS_HORIZ`, `TX_CLASS_VERT`) context-offset tables for
/// x86_64/aarch64 SIMD raster fills. Only the 14 self-adjusted sizes (3,344 B
/// each) are needed; under `std` they are computed once in a `OnceLock` so
/// they occupy 0 bytes of `.rodata`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const NZ_1D_TOTAL: usize = crate::qm_tables::QM_TOTAL_SIZE;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const fn build_nz_offset_1d() -> [[u8; NZ_1D_TOTAL]; 2] {
    let mut t = [[0u8; NZ_1D_TOTAL]; 2];
    let mut ts = 0usize;
    while ts < TX_SIZES_ALL {
        if crate::qm::ADJUSTED_TX_SIZE[ts] == ts {
            let base = crate::qm::QM_OFFSET[ts];
            let w = txb_wide(ts);
            let h = txb_high(ts);
            let bwl = txb_bwl(ts);
            let n = w * h;
            let mut idx = 0usize;
            while idx < n {
                t[0][base + idx] = nz_map_ctx_offset_1d(idx & ((1 << bwl) - 1)) as u8;
                t[1][base + idx] = nz_map_ctx_offset_1d(idx >> bwl) as u8;
                idx += 1;
            }
        }
        ts += 1;
    }
    t
}

#[cfg(all(any(target_arch = "x86_64", target_arch = "aarch64"), feature = "std"))]
#[inline]
fn nz_offset_table(tx_class: usize, tx_size: usize) -> &'static [u8] {
    if tx_class == TX_CLASS_2D {
        let base = NZ_2D_OFFSET[tx_size];
        let n = txb_wide(tx_size) * txb_high(tx_size);
        return &NZ_OFFSET_2D[base..base + n];
    }
    static NZ_1D: std::sync::OnceLock<alloc::boxed::Box<[[u8; NZ_1D_TOTAL]; 2]>> =
        std::sync::OnceLock::new();
    let tbl = NZ_1D.get_or_init(|| alloc::boxed::Box::new(build_nz_offset_1d()));
    let plane = usize::from(tx_class != TX_CLASS_HORIZ);
    let base = crate::qm::QM_OFFSET[tx_size];
    let n = crate::qm::QM_SIZE_2D[tx_size];
    &tbl[plane][base..base + n]
}

#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(feature = "std")
))]
#[inline]
fn nz_offset_table(tx_class: usize, tx_size: usize) -> &'static [u8] {
    if tx_class == TX_CLASS_2D {
        let base = NZ_2D_OFFSET[tx_size];
        let n = txb_wide(tx_size) * txb_high(tx_size);
        return &NZ_OFFSET_2D[base..base + n];
    }
    static NZ_1D: [[u8; NZ_1D_TOTAL]; 2] = build_nz_offset_1d();
    let plane = usize::from(tx_class != TX_CLASS_HORIZ);
    let base = crate::qm::QM_OFFSET[tx_size];
    let n = crate::qm::QM_SIZE_2D[tx_size];
    &NZ_1D[plane][base..base + n]
}

/// Dispatch for [`crate::entropy::coeff_c::get_nz_map_contexts`] with `eob >= 2` (the
/// `eob <= 1` cases short-circuit in the public wrapper). The v3 arm is the
/// production `_sse2` raster kernel; scalar/NEON run the scan-order `_c` loop.
/// All arms write identical bytes at every `scan[0..eob]` position (proven
/// against both exported real-C kernels in `tests/c_parity.rs`); non-scan
/// positions are raster values on v3 and untouched on scalar, exactly the
/// per-arch difference C's RTCD ships.
pub(crate) fn nz_map_contexts(
    levels: &[u8],
    scan: &[u16],
    eob: usize,
    tx_size: usize,
    tx_class: usize,
    coeff_contexts: &mut [i8],
) {
    incant!(
        nz_map_ctxs_impl(levels, scan, eob, tx_size, tx_class, coeff_contexts),
        [v3, neon, scalar]
    )
}

fn nz_map_ctxs_impl_scalar(
    _token: ScalarToken,
    levels: &[u8],
    scan: &[u16],
    eob: usize,
    tx_size: usize,
    tx_class: usize,
    coeff_contexts: &mut [i8],
) {
    crate::entropy::coeff_c::nz_map_contexts_scan_order(
        levels,
        scan,
        eob,
        tx_size,
        tx_class,
        coeff_contexts,
    );
}

/// `svt_av1_get_nz_map_contexts_sse2` (encodetxb_sse2.c:450), verbatim: fill
/// `coeff_contexts[0..w*h]` with every position's raster nz-map context, zero
/// the 2D DC, then stamp the scan-last position with its scan-index context.
///
/// 16 raster positions per iteration in C's three width shapes: one 16-column
/// row chunk (w ≥ 16, `load_levels_16x1x5` — contiguous unaligned loads), 4
/// whole rows (w == 4, `load_levels_4x4x5`), or 2 whole rows (w == 8,
/// `load_levels_8x2x5`) — the narrow shapes gather each tap's row segments
/// through the horizontal pad, whose zeros are exactly what the scalar
/// `nz_mag` computes for out-of-block neighbours. Every `w*h` is a multiple of
/// 16 (min txb 4×4) and `h % 4 == 0` at w == 4 / `h % 2 == 0` at w == 8 (C's
/// asserts), so the chunks tile the block exactly. Position-base offsets come
/// from [`NZ_OFFSET`] instead of C's per-row shifting vector constants.
///
/// Worst-case tap read (TX_CLASS_VERT, last row, last chunk) ends at byte
/// `(h + 3) * stride + w` of the body-anchored sub-slice — inside the body the
/// fill wrote or in the permanently-zero scratch tail (the same bound the
/// scan-order reader reaches from the last coefficient), so the raster fill
/// never reads a stale byte; `tests/c_parity.rs::
/// coeff_c_txb_init_levels_partial_zero_no_stale_reads` polices this with 0xFF
/// poison above the anchored base.
#[cfg(target_arch = "x86_64")]
#[arcane]
fn nz_map_ctxs_impl_v3(
    token: Desktop64,
    levels: &[u8],
    scan: &[u16],
    eob: usize,
    tx_size: usize,
    tx_class: usize,
    coeff_contexts: &mut [i8],
) {
    let w = txb_wide(tx_size);
    let h = txb_high(tx_size);
    let table = nz_offset_table(tx_class, tx_size);

    // Width-specialized raster fill. Inside each `w` arm the padded stride is
    // a compile-time constant and the tx_class match supplies literal tap
    // offsets, so ONE window slice per iteration (`win`) bounds every tap —
    // all inner indices are constants and fold against `win`'s literal
    // length. `WIN = (4 + gather_rows) * stride + w` is the union of every
    // class's reach (VERT's is the deepest); at the last iteration it lands
    // exactly on the documented `(h + 3) * stride + w` bound.
    macro_rules! nz_rows {
        ($w:literal, $stride:literal, $step:literal, $win:literal, $chunk:literal,
         $gather:ident, $kernel:ident,
         ($o0_2d:literal, $o1_2d:literal, $o2_2d:literal),
         ($o0_h:literal, $o1_h:literal, $o2_h:literal),
         ($o0_v:literal, $o1_v:literal, $o2_v:literal)) => {{
            macro_rules! nz_body {
                ($o0:literal, $o1:literal, $o2:literal) => {{
                    let mut row = 0usize;
                    while row < h {
                        let base = row * $stride;
                        let idx = row * $w;
                        let win: &[u8] = &levels[base..base + $win];
                        $kernel(
                            token,
                            &$gather(win, 1, $stride),
                            &$gather(win, $stride, $stride),
                            &$gather(win, $o0, $stride),
                            &$gather(win, $o1, $stride),
                            &$gather(win, $o2, $stride),
                            table[idx..idx + $chunk].try_into().unwrap(),
                            (&mut coeff_contexts[idx..idx + $chunk]).try_into().unwrap(),
                        );
                        row += $step;
                    }
                }};
            }
            match tx_class {
                TX_CLASS_2D => nz_body!($o0_2d, $o1_2d, $o2_2d),
                TX_CLASS_HORIZ => nz_body!($o0_h, $o1_h, $o2_h),
                _ => nz_body!($o0_v, $o1_v, $o2_v),
            }
        }};
    }

    match w {
        // 4 rows × 4 columns per iteration (h % 4 == 0), stride 8.
        4 => nz_rows!(
            4,
            8,
            4,
            60,
            16,
            gather4,
            nz_kernel16_v3,
            (2, 9, 16),
            (2, 3, 4),
            (16, 24, 32)
        ),
        // 2 rows × 8 columns per iteration (h % 2 == 0), stride 12.
        8 => nz_rows!(
            8,
            12,
            2,
            68,
            16,
            gather8,
            nz_kernel16_v3,
            (2, 13, 24),
            (2, 3, 4),
            (24, 36, 48)
        ),
        // 1 row × 16 columns per iteration, stride 20.
        16 => nz_rows!(
            16,
            20,
            1,
            96,
            16,
            gather16,
            nz_kernel16_v3,
            (2, 21, 40),
            (2, 3, 4),
            (40, 60, 80)
        ),
        // 1 row × 32 columns per iteration, stride 36.
        _ => nz_rows!(
            32,
            36,
            1,
            176,
            32,
            gather32,
            nz_kernel32_v3,
            (2, 37, 72),
            (2, 3, 4),
            (72, 108, 144)
        ),
    }

    // DC of a 2D block is context 0 (`(tx_class | coeff_idx) == 0` in
    // `get_nz_map_ctx_from_stats`); the raster fill computed `count + 0`.
    // C's 2D fill helpers end with the same `coeff_contexts[0] = 0`.
    if tx_class == TX_CLASS_2D {
        coeff_contexts[0] = 0;
    }
    // The scan-last coefficient uses its scan-index context, not neighbours
    // (`eob >= 2` here, so `last >= 1` and the `scan_idx == 0 → 0` arm of the
    // scalar `_c` is unreachable — C `_sse2` handled it in its `eob == 1`
    // early-out, our public wrapper likewise).
    let bwl = txb_bwl(tx_size);
    let last = eob - 1;
    let pos = scan[last] as usize;
    coeff_contexts[pos] = if last <= (h << bwl) / 8 {
        1
    } else if last <= (h << bwl) / 4 {
        2
    } else {
        3
    };
}

#[cfg(target_arch = "aarch64")]
#[arcane]
/// `svt_av1_get_nz_map_contexts_neon` in the shape the SSE2 arm above already
/// proved: the SAME driver (identical chunking, identical NZ_OFFSET table,
/// identical DC zero and scan-last stamp), with the 16-lane leaf swapped for
/// [`nz_kernel16_neon`]. Only the leaf differs between the two SIMD tiers, so
/// the tier-forced parity suite covers both through one code path.
fn nz_map_ctxs_impl_neon(
    token: NeonToken,
    levels: &[u8],
    scan: &[u16],
    eob: usize,
    tx_size: usize,
    tx_class: usize,
    coeff_contexts: &mut [i8],
) {
    let w = txb_wide(tx_size);
    let h = txb_high(tx_size);
    let stride = w + TX_PAD_HOR;
    // Third/fourth/fifth stencil taps past the right (+1) and below (+stride)
    // ones — C's `offsets[3]` per tx_class (encodetxb_sse2.c:470-496).
    let (off0, off1, off2) = match tx_class {
        TX_CLASS_2D => (2, stride + 1, 2 * stride),
        TX_CLASS_HORIZ => (2, 3, 4),
        _ => (2 * stride, 3 * stride, 4 * stride),
    };
    let table = nz_offset_table(tx_class, tx_size);

    match w {
        4 => {
            // 4 rows × 4 columns per iteration (h % 4 == 0).
            let mut row = 0usize;
            while row < h {
                let base = row * stride;
                let idx = row * 4;
                let l0 = gather4(levels, base + 1, stride);
                let l1 = gather4(levels, base + stride, stride);
                let l2 = gather4(levels, base + off0, stride);
                let l3 = gather4(levels, base + off1, stride);
                let l4 = gather4(levels, base + off2, stride);
                nz_kernel16_neon(
                    token,
                    &l0,
                    &l1,
                    &l2,
                    &l3,
                    &l4,
                    table[idx..idx + 16].try_into().unwrap(),
                    (&mut coeff_contexts[idx..idx + 16]).try_into().unwrap(),
                );
                row += 4;
            }
        }
        8 => {
            // 2 rows × 8 columns per iteration (h % 2 == 0).
            let mut row = 0usize;
            while row < h {
                let base = row * stride;
                let idx = row * 8;
                let l0 = gather8(levels, base + 1, stride);
                let l1 = gather8(levels, base + stride, stride);
                let l2 = gather8(levels, base + off0, stride);
                let l3 = gather8(levels, base + off1, stride);
                let l4 = gather8(levels, base + off2, stride);
                nz_kernel16_neon(
                    token,
                    &l0,
                    &l1,
                    &l2,
                    &l3,
                    &l4,
                    table[idx..idx + 16].try_into().unwrap(),
                    (&mut coeff_contexts[idx..idx + 16]).try_into().unwrap(),
                );
                row += 2;
            }
        }
        _ => {
            // w ∈ {16, 32}: 16 columns of one row per iteration; all five taps
            // are direct contiguous loads.
            let mut row = 0usize;
            while row < h {
                let mut cg = 0usize;
                while cg < w {
                    let base = row * stride + cg;
                    let idx = row * w + cg;
                    nz_kernel16_neon(
                        token,
                        levels[base + 1..base + 17].try_into().unwrap(),
                        levels[base + stride..base + stride + 16]
                            .try_into()
                            .unwrap(),
                        levels[base + off0..base + off0 + 16].try_into().unwrap(),
                        levels[base + off1..base + off1 + 16].try_into().unwrap(),
                        levels[base + off2..base + off2 + 16].try_into().unwrap(),
                        table[idx..idx + 16].try_into().unwrap(),
                        (&mut coeff_contexts[idx..idx + 16]).try_into().unwrap(),
                    );
                    cg += 16;
                }
                row += 1;
            }
        }
    }

    // DC of a 2D block is context 0 (`(tx_class | coeff_idx) == 0` in
    // `get_nz_map_ctx_from_stats`); the raster fill computed `count + 0`.
    // C's 2D fill helpers end with the same `coeff_contexts[0] = 0`.
    if tx_class == TX_CLASS_2D {
        coeff_contexts[0] = 0;
    }
    // The scan-last coefficient uses its scan-index context, not neighbours
    // (`eob >= 2` here, so `last >= 1` and the `scan_idx == 0 → 0` arm of the
    // scalar `_c` is unreachable — C `_sse2` handled it in its `eob == 1`
    // early-out, our public wrapper likewise).
    let bwl = txb_bwl(tx_size);
    let last = eob - 1;
    let pos = scan[last] as usize;
    coeff_contexts[pos] = if last <= (h << bwl) / 8 {
        1
    } else if last <= (h << bwl) / 4 {
        2
    } else {
        3
    };
}

/// NEON twin of [`nz_kernel16_v3`], instruction for instruction:
/// `_mm_min_epu8` -> `vminq_u8`, `_mm_add_epi8` -> `vaddq_u8`,
/// `_mm_avg_epu8(c, 0)` -> `vrhaddq_u8(c, 0)` (both are `(c + 0 + 1) >> 1`),
/// `_mm_loadu_si128`/`_mm_storeu_si128` -> `vld1q_u8`/`vst1q_u8`. Every lane is
/// an independent u8 computation with no cross-lane term, so the two tiers are
/// byte-identical by construction; the five-tap sum is at most 5*3 = 15, so no
/// lane can wrap.
#[cfg(target_arch = "aarch64")]
#[rite]
fn nz_kernel16_neon(
    _token: NeonToken,
    l0: &[u8; 16],
    l1: &[u8; 16],
    l2: &[u8; 16],
    l3: &[u8; 16],
    l4: &[u8; 16],
    offtab: &[u8; 16],
    out: &mut [i8; 16],
) {
    let c3 = vdupq_n_u8(3);
    let mut c = vminq_u8(vld1q_u8(l0), c3);
    c = vaddq_u8(c, vminq_u8(vld1q_u8(l1), c3));
    c = vaddq_u8(c, vminq_u8(vld1q_u8(l2), c3));
    c = vaddq_u8(c, vminq_u8(vld1q_u8(l3), c3));
    c = vaddq_u8(c, vminq_u8(vld1q_u8(l4), c3));
    c = vrhaddq_u8(c, vdupq_n_u8(0));
    c = vminq_u8(c, vdupq_n_u8(4));
    c = vaddq_u8(c, vld1q_u8(offtab));
    vst1q_s8(out, vreinterpretq_s8_u8(c));
}

/// Gather 4 rows × 4 bytes at `s`, `s + stride`, … into one 16-lane block —
/// C `load_8bit_4x4_to_1_reg_sse2` (4 dword loads).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
fn gather4(levels: &[u8], s: usize, stride: usize) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0..4].copy_from_slice(&levels[s..s + 4]);
    a[4..8].copy_from_slice(&levels[s + stride..s + stride + 4]);
    a[8..12].copy_from_slice(&levels[s + 2 * stride..s + 2 * stride + 4]);
    a[12..16].copy_from_slice(&levels[s + 3 * stride..s + 3 * stride + 4]);
    a
}

/// Gather 2 rows × 8 bytes at `s`, `s + stride` into one 16-lane block —
/// C `load_8bit_8x2_to_1_reg_sse2` (2 qword loads).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
fn gather8(levels: &[u8], s: usize, stride: usize) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0..8].copy_from_slice(&levels[s..s + 8]);
    a[8..16].copy_from_slice(&levels[s + stride..s + stride + 8]);
    a
}

/// Contiguous 16-byte tap — the wide-arm twin of [`gather8`]; `stride` is
/// unused but kept in the signature so the width-specialized macro can call
/// every gather with the same shape.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn gather16(levels: &[u8], s: usize, _stride: usize) -> [u8; 16] {
    levels[s..s + 16].try_into().unwrap()
}

/// Contiguous 32-byte tap for the `w == 32` arm — C's `get_32n_*_avx2`
/// width (`_mm256_loadu_si256` per tap).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn gather32(levels: &[u8], s: usize, _stride: usize) -> [u8; 32] {
    levels[s..s + 32].try_into().unwrap()
}

/// Sum the clamped 5-neighbour stencil for 16 positions, halve-round, clamp to
/// 4, add the position base, and store. Mirrors `get_coeff_contexts_kernel_sse2`
/// (encodetxb_sse2.c:65): `min(level, 3)` per tap (levels are 0..=127, so
/// `_mm_min_epu8` == C's `clip_max3` LUT), the five-tap sum ≤ 15 never
/// overflows a u8 lane, `_mm_avg_epu8(count, 0)` == `(count + 1) >> 1`, clamp
/// to 4, then `+ offset` ≤ 40 fits i8.
#[cfg(target_arch = "x86_64")]
#[rite]
fn nz_kernel16_v3(
    _token: Desktop64,
    l0: &[u8; 16],
    l1: &[u8; 16],
    l2: &[u8; 16],
    l3: &[u8; 16],
    l4: &[u8; 16],
    offtab: &[u8; 16],
    out: &mut [i8; 16],
) {
    let c3 = _mm_set1_epi8(3);
    let mut c = _mm_min_epu8(_mm_loadu_si128(l0), c3);
    c = _mm_add_epi8(c, _mm_min_epu8(_mm_loadu_si128(l1), c3));
    c = _mm_add_epi8(c, _mm_min_epu8(_mm_loadu_si128(l2), c3));
    c = _mm_add_epi8(c, _mm_min_epu8(_mm_loadu_si128(l3), c3));
    c = _mm_add_epi8(c, _mm_min_epu8(_mm_loadu_si128(l4), c3));
    c = _mm_avg_epu8(c, _mm_setzero_si128());
    c = _mm_min_epu8(c, _mm_set1_epi8(4));
    c = _mm_add_epi8(c, _mm_loadu_si128(offtab));
    _mm_storeu_si128(out, c);
}

/// The 32-lane twin of [`nz_kernel16_v3`] — C's `get_32n_*_avx2` width
/// (`_mm256` versions of the same min/add/avg/min/add chain; every op is
/// per-byte, so 32 positions behave identically to two 16-position folds).
#[cfg(target_arch = "x86_64")]
#[rite]
fn nz_kernel32_v3(
    _token: Desktop64,
    l0: &[u8; 32],
    l1: &[u8; 32],
    l2: &[u8; 32],
    l3: &[u8; 32],
    l4: &[u8; 32],
    offtab: &[u8; 32],
    out: &mut [i8; 32],
) {
    let c3 = _mm256_set1_epi8(3);
    let mut c = _mm256_min_epu8(_mm256_loadu_si256(l0), c3);
    c = _mm256_add_epi8(c, _mm256_min_epu8(_mm256_loadu_si256(l1), c3));
    c = _mm256_add_epi8(c, _mm256_min_epu8(_mm256_loadu_si256(l2), c3));
    c = _mm256_add_epi8(c, _mm256_min_epu8(_mm256_loadu_si256(l3), c3));
    c = _mm256_add_epi8(c, _mm256_min_epu8(_mm256_loadu_si256(l4), c3));
    c = _mm256_avg_epu8(c, _mm256_setzero_si256());
    c = _mm256_min_epu8(c, _mm256_set1_epi8(4));
    c = _mm256_add_epi8(c, _mm256_loadu_si256(offtab));
    _mm256_storeu_si256(out, c);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::coeff_c::{TX_PAD_2D, TX_SIZES_ALL};
    use alloc::vec;
    use alloc::vec::Vec;

    /// Every dispatch tier of [`fill_levels`] agrees with [`fill_levels_core`]
    /// on the EXTREME coefficient values, `i32::MIN` included.
    ///
    /// `tests/c_parity.rs` cannot cover `i32::MIN` — C's `abs(INT_MIN)` is
    /// undefined behaviour, so the C oracle is not a valid reference there — but
    /// the SIMD arms still have to reproduce Rust's `unsigned_abs().min(127)`,
    /// and that value is exactly where a plausible-looking implementation goes
    /// wrong: `vabsq_s32`/`_mm256_abs_epi32` return the bit pattern
    /// `0x8000_0000`, which a SIGNED min against 127 reads as negative and
    /// stores as 0 instead of 127. This pins the unsigned compare.
    #[test]
    fn fill_levels_all_tiers_match_core_on_extremes() {
        use archmage::testing::{CompileTimePolicy, for_each_token_permutation};
        let extremes = [
            i32::MIN,
            i32::MIN + 1,
            -128,
            -127,
            -126,
            -1,
            0,
            1,
            126,
            127,
            128,
            i32::MAX - 1,
            i32::MAX,
        ];
        for ts in 0..TX_SIZES_ALL {
            let width = txb_wide(ts);
            let height = txb_high(ts);
            let n = width * height;
            let stride = width + TX_PAD_HOR;
            let region = height * stride;
            for phase in 0..extremes.len() {
                let coeffs: Vec<i32> = (0..n)
                    .map(|i| extremes[(i + phase) % extremes.len()])
                    .collect();
                let mut want = vec![0u8; TX_PAD_2D];
                fill_levels_core(&coeffs, width, height, &mut want);
                let _ = for_each_token_permutation(CompileTimePolicy::WarnStderr, |_perm| {
                    let mut got = vec![0u8; TX_PAD_2D];
                    fill_levels(&coeffs, width, height, &mut got);
                    assert_eq!(
                        &got[..region],
                        &want[..region],
                        "fill_levels tier != core: ts={ts} phase={phase} w={width} h={height}"
                    );
                });
            }
        }
    }
}

#[cfg(test)]
mod nz_offset_tests {
    use super::*;

    /// The table [`nz_offset_2d`] reads must agree with
    /// [`crate::entropy::coeff_c::nz_map_ctx_offset_2d`] — the generator that
    /// `tests/c_parity_entropy.rs` pins to the exported C data — at EVERY
    /// populated cell. Without this the const-fn build and the run-time reader
    /// could drift (a changed cap, a changed extent) with nothing failing.
    #[test]
    fn nz_offset_2d_table_matches_the_generator() {
        let mut cells = 0usize;
        for ts in 0..TX_SIZES_ALL {
            let n = txb_wide(ts) * txb_high(ts);
            for idx in 0..n {
                assert_eq!(
                    nz_offset_2d(ts, idx),
                    nz_map_ctx_offset_2d(ts, idx),
                    "nz_offset_2d ts={ts} idx={idx}"
                );
                cells += 1;
            }
        }
        assert!(cells > 4000, "table sweep covered only {cells} cells");
    }
}
