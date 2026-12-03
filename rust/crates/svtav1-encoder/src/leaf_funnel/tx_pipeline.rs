//! TX pipeline for one transform unit (u8 + the bd10 chain).
//!
//! Split out of `leaf_funnel.rs` on 2026-08-16 (11,247 lines).
//! PURE CODE MOVEMENT: every item keeps its name, order and effective
//! visibility (file-private became `pub(super)`, the same scope).

use super::*;
use crate::vecpool::PoolVec;

// ---------------------------------------------------------------------------
// TX pipeline for one transform unit
// ---------------------------------------------------------------------------

pub(super) struct TxUnitOut {
    pub(super) eob: u16,
    /// Packed (32-capped) quantized levels.
    ///
    /// Pooled, not freshly allocated: see [`crate::vecpool`] for why this is
    /// the port's equivalent of C's per-thread `ctx->quant_coeff_ptr[]`.
    pub(super) qcoeff: PoolVec<i32>,
    /// Reconstructed pixels (w x h raster), pooled like `qcoeff`.
    ///
    /// EMPTY when the call passed `need_recon == false` — C skips the inverse
    /// transform entirely at those stages (`product_coding_loop.c:4783-4784`).
    /// Empty rather than zeroed deliberately: a caller that starts reading it
    /// gets an index panic, never silently wrong pixels.
    pub(super) recon: PoolVec<u8>,
    /// Frequency-domain RESIDUAL distortion (MDS1 path) or spatial SSE
    /// << 4 (MDS3 path), already shifted like C.
    pub(super) dist: u64,
    /// C `y_distortion[DIST_SSD][DIST_CALC_PREDICTION]` — see [`TxUnitMeta::dist_pred`].
    pub(super) dist_pred: u64,
    /// Coefficient bits (or skip-txb bits when eob == 0).
    pub(super) bits: i32,
    /// `(dc_sign << 6) | min(cul_level, 63)` neighbor byte.
    pub(super) cul: u8,
    /// Per-TXB neighbor bytes for a multi-TXB 4:4:4 chroma block (C's
    /// `txb_itr` raster order); index 0 mirrors `cul` on single-TXB units
    /// and the tail is zero. The commit stamps each TXB's byte over its own
    /// span rather than splatting one byte across the whole block.
    pub(super) txb_culs: [u8; 4],
}

impl TxUnitOut {
    /// The no-chroma placeholder for `has_uv == 0` blocks: C never runs
    /// the chroma full loop there, so every chroma term is EXACTLY zero
    /// (no skip-txb rate either — the syntax doesn't exist).
    pub(super) fn absent() -> Self {
        TxUnitOut {
            eob: 0,
            // `new()`, not `pooled()`: the absent placeholder never grows, so
            // taking a parked buffer for it would only shuffle the free list.
            qcoeff: PoolVec::new(),
            recon: PoolVec::new(),
            dist: 0,
            dist_pred: 0,
            bits: 0,
            cul: 0,
            txb_culs: [0; 4],
        }
    }
}

/// C's per-tx-type OUTPUT slots, `ctx->quant_coeff_ptr[txt_itr]` and
/// `ctx->recon_ptr[txt_itr]` (`md_process.c:585-600`).
///
/// C allocates them ONCE per encoder thread, in
/// `svt_aom_mode_decision_context_ctor` (`md_process.c:214`, reached from
/// `svt_aom_enc_dec_context_ctor`'s `EB_NEW` at `enc_dec_process.c:108`), as
/// three `TX_TYPES`-deep picture-buffer pools, and reuses them for every
/// tx-type trial of every transform unit of every block of every frame — which
/// is why C's whole-encode allocator traffic is ~2,600 calls at every preset
/// and every content. `tx_type_search` writes trial `txt_itr` into slot
/// `txt_itr` and remembers `best_tx_type`; nothing is copied and nothing is
/// freed.
///
/// This is the port's equivalent: the caller owns the buffers, [`tx_unit_inner`]
/// writes into them, and the winner is materialised into an owned `Vec` exactly
/// once per transform unit — where C hands out its pooled `coeff_tmp` slot.
///
/// NEITHER BUFFER IS RE-ZEROED, and that is the point (a recycled buffer that
/// is re-zeroed pays a `memset` that `vec![0; n]`'s `calloc` gets for free —
/// `700357e2`'s finding from the other direction). It is sound because every
/// position is written before it is read on every path:
///   * `qcoeff`: `quant_coding::{fp_one, b_one}` assign `qcoeff[rc]` on BOTH
///     arms of their `if tmp32 != 0`, for `rc` in `0..min(coeffs.len(),
///     qcoeff.len(), dqcoeff.len())`, and `packed` is exactly `pw * ph`; the
///     two QM paths open with their own `qcoeff[..coeffs.len()].fill(0)`
///     (`qm.rs:134`/`:195`). `optimize_b` and `perform_noise_normalization`
///     only revise positions the quantizer already wrote.
///   * `recon`: `residual::recon_add_clamp` writes every `h * w`, the
///     `eob == 0` arm copies the prediction over every row, and the
///     coded-lossless arm zips all 16.
pub(super) struct TxOutBufs {
    /// C `ctx->quant_coeff_ptr[txt_itr]`.
    pub(super) qcoeff: PoolVec<i32>,
    /// C `ctx->recon_ptr[txt_itr]`.
    pub(super) recon: PoolVec<u8>,
}

impl Default for TxOutBufs {
    /// EMPTY, and deliberately not pooled here: [`grown_out`] takes from the
    /// free list lazily, so the `recon` of a `need_recon == false` call — the
    /// majority — never touches a thread-local at all.
    fn default() -> Self {
        TxOutBufs {
            qcoeff: PoolVec::new(),
            recon: PoolVec::new(),
        }
    }
}

/// What [`tx_unit_inner`] returns when its outputs live in a caller-owned
/// [`TxOutBufs`]: the scalars, plus the VALID PREFIX LENGTH of each buffer.
///
/// The lengths are explicit because a pooled buffer keeps the largest capacity
/// it has ever been grown to, so `bufs.qcoeff.len()` is NOT this unit's
/// `pw * ph`. `recon_len == 0` reproduces [`TxUnitOut::recon`]'s empty-when-
/// skipped contract exactly.
pub(super) struct TxUnitMeta {
    pub(super) eob: u16,
    pub(super) q_len: usize,
    pub(super) recon_len: usize,
    pub(super) dist: u64,
    /// C `y_distortion[DIST_SSD][DIST_CALC_PREDICTION]` — the distortion with
    /// NO residual coded (coeff energy in the freq arm, `sse(src,pred)<<4` in
    /// the spatial arm), the `dist` argument of `svt_aom_full_cost`'s
    /// `blk_skip_decision` skip arm (rd_cost.c:1380-1383). Equals `dist` when
    /// `eob == 0` on the freq arm.
    pub(super) dist_pred: u64,
    pub(super) bits: i32,
    pub(super) cul: u8,
}

/// Grow `buf` to at least `n` and hand back the first `n` — WITHOUT zeroing a
/// buffer that already exists. The [`TxOutBufs`] twin of [`TxScratch::grown`];
/// see that doc for why the re-zero is the thing being removed and
/// [`TxOutBufs`] for the per-path proof that every returned position is written
/// before it is read.
///
/// This used to special-case an EMPTY buffer with `vec![0; n]`, because an
/// empty `TxOutBufs` was what the owned-output wrapper and the one-candidate
/// arm of `txt_search` handed in on EVERY call, and `resize`-from-empty was
/// measured to cost +0.88 M `memset` calls while moving 2 M allocations from
/// `calloc` to `malloc`. Both halves of that trade-off are gone now that the
/// buffers are [`crate::vecpool::PoolVec`]s: an empty pooled buffer arrives
/// with the capacity its last user grew it to, so `resize` allocates NOTHING
/// after warmup and its zero-fill is the same fill `calloc` was doing. On the
/// canonical alloc cell this site went from 1,661,174 allocating calls to
/// effectively none.
///
/// The zero-fill itself is belt-and-braces, not load-bearing: see
/// [`TxOutBufs`] for the per-path proof that every returned position is written
/// before it is read.
///
/// It also does the POOL TAKE, lazily, rather than [`TxOutBufs::default`] doing
/// it eagerly for both buffers. That matters because most calls pass
/// `need_recon == false` and never grow `recon` at all: an eager take would pay
/// a thread-local round trip per call for a buffer nobody touches. Taking here
/// means only the buffers a call actually uses reach the free list.
#[inline]
pub(super) fn grown_out<T: crate::vecpool::Pooled>(
    buf: &mut PoolVec<T>,
    n: usize,
) -> crate::EncodeResult<&mut [T]> {
    if buf.capacity() < n {
        // Assigning DROPS the undersized buffer, which parks it in its own
        // size class rather than freeing it. Growing it in place would
        // `realloc` on every call whose transform unit is bigger than the last.
        *buf = PoolVec::try_recycled_dirty(n)?;
    }
    if buf.len() < n {
        buf.resize(n, T::default());
    }
    Ok(&mut buf[..n])
}

/// Reusable per-thread scratch for [`tx_unit`]'s five purely-internal buffers.
///
/// `tx_unit` used to heap-allocate seven `Vec`s per transform unit, and it runs
/// once per (candidate x tx type x tx unit) — the hottest allocation site in the
/// encoder. Profiling the port at 512x512 measured the malloc/free family at
/// **5.5 % of preset-6 self time, 6.7 % at preset 10 and ~9.9 % at preset 2**,
/// against 0.01–0.15 ms on the C side, which allocates none of this per TU.
///
/// SIX of the seven never escape the function (`residual`, `coeffs`, `packed`,
/// `dq_full`, `inv`, `dqcoeff`) and are hoisted here. The remaining two
/// (`qcoeff`, `recon`) are moved into the returned [`TxUnitOut`] and still
/// allocate.
///
/// **`dqcoeff` was the miscounted one** (this comment said "five of seven" and
/// "the remaining two" while the body allocated three). It is written by the
/// quantizer, read by the `dq_full` fold and the frequency-domain SSE, and
/// returned to nobody. On a 512x512 video-mode key frame at preset 8,
/// `tx_unit_inner` was the single largest allocation SITE in the whole encoder
/// — 72,919 calls to the allocator, measured by heaptrack on r7900x — and this
/// is a third of them.
///
/// Byte-identity argument, buffer by buffer — the whole point is that a reused
/// buffer must not leak a previous TU's bytes into this one:
/// * `residual` and `packed` were `Vec::with_capacity` + a loop that pushes
///   EVERY element, so they were never zero-initialised to begin with; here they
///   are `clear()`ed and refilled the same way. Same values, same order.
/// * `coeffs` under `skip_tx` is `fill(0)`ed over the working length before
///   use — the quantizer reads it with no transform having run. `dq_full` and
///   `inv` need no fill: `inv` is fully written by the inverse transform
///   before `recon_add_clamp` reads it, and `dq_full`'s only reader
///   (`mod_input_64` inside `inv_txfm2d_dispatch`) touches exactly the
///   `pw x ph` corner the fold copies — never the unwritten tail.
///
/// Sizes are bounded by the largest AV1 transform, 64x64, so the scratch tops out
/// at 4096 i32 per full-size buffer and never reallocates after warmup.
#[derive(Default)]
pub(super) struct TxScratch {
    pub(super) residual: Vec<i16>,
    pub(super) coeffs: Vec<i32>,
    pub(super) packed: Vec<i32>,
    pub(super) dq_full: Vec<i32>,
    pub(super) inv: Vec<i32>,
    pub(super) dqcoeff: Vec<i32>,
}

impl TxScratch {
    /// Resize `buf` to `n` and zero it — the exact replacement for a
    /// `vec![0; n]` that the reused-buffer version must reproduce byte for byte.
    #[inline]
    pub(super) fn zeroed(buf: &mut Vec<i32>, n: usize) -> crate::EncodeResult<&mut [i32]> {
        crate::vecpool::try_grow_vec(buf, n)?;
        let s = &mut buf[..n];
        s.fill(0);
        Ok(s)
    }

    /// Resize `buf` to at least `n` and hand back the first `n` — WITHOUT
    /// zeroing, for a buffer whose every element is written before it is read.
    ///
    /// The `s.fill(0)` in [`TxScratch::zeroed`] is a real `memset` of up to
    /// 4 KiB per transform unit, and `tx_unit` is the hottest allocation and
    /// memory-traffic site in the funnel — the #1 caller of the
    /// `memset`/`memmove`/`memcpy` family on the still arm, 192 of 753 self
    /// samples (25.5 %, 5.61 ms of a 552.9 ms frame at gradient 512x512
    /// preset 2, `tools/perf_profile/ancestor.py`). `vec![0; n]` gets its zeros
    /// from fresh calloc pages for free; an explicit re-zero of a recycled
    /// buffer does not (`700357e2`'s finding, from the other direction).
    ///
    /// USE THIS ONLY WHERE THE FULL-WRITE IS PROVEN, and say where. It is NOT
    /// interchangeable with [`TxScratch::zeroed`]: `coeffs` under `skip_tx`
    /// is consumed by the quantizer with nothing having written it, so that
    /// fill stays load-bearing.
    #[inline]
    pub(super) fn grown(buf: &mut Vec<i32>, n: usize) -> crate::EncodeResult<&mut [i32]> {
        crate::vecpool::try_grow_vec(buf, n)?;
        Ok(&mut buf[..n])
    }
}

/// The per-thread state one `txt_search` needs: the CURRENT trial's output
/// slot, the BEST trial's, and the one residual every trial transforms.
///
/// C keeps `TX_TYPES` output slots (`ctx->quant_coeff_ptr[]` / `recon_ptr[]`,
/// `md_process.c:585-600`) because it indexes by `txt_itr`; the port only ever
/// needs the current trial and the best so far, so two suffice and a
/// `mem::swap` on a new best does what C's `best_tx_type` index does. The
/// residual is C's `cand_bf->residual->y_buffer`, which
/// `perform_tx_partitioning` fills ONCE per (tx-depth, TXB) at
/// `product_coding_loop.c:5336` and every tx-type trial then transforms
/// (`svt_aom_estimate_transform` reads it at `:4730`).
#[derive(Default)]
pub(super) struct TxtScratch {
    pub(super) cur: TxOutBufs,
    pub(super) bst: TxOutBufs,
    pub(super) residual: Vec<i16>,
}

#[cfg(feature = "std")]
std::thread_local! {
    static TXT_OUT: core::cell::RefCell<TxtScratch> =
        const { core::cell::RefCell::new(TxtScratch {
            cur: TxOutBufs { qcoeff: PoolVec::new(), recon: PoolVec::new() },
            bst: TxOutBufs { qcoeff: PoolVec::new(), recon: PoolVec::new() },
            residual: Vec::new(),
        }) };
}

/// Run `f` over the per-thread [`TxtScratch`].
///
/// `try_borrow_mut` + closure hand-back, the same contract as
/// [`tx_unit_screened_into`]'s `TX_SCRATCH` borrow: a re-entrant caller gets
/// fresh buffers rather than a panic.
pub(super) fn with_txt_out<R>(f: impl FnOnce(&mut TxtScratch) -> R) -> R {
    #[cfg(feature = "std")]
    {
        let taken = TXT_OUT.with(move |cell| match cell.try_borrow_mut() {
            Ok(mut sc) => Ok(f(&mut sc)),
            Err(_) => Err(f),
        });
        match taken {
            Ok(r) => r,
            Err(f) => f(&mut TxtScratch::default()),
        }
    }
    #[cfg(not(feature = "std"))]
    {
        f(&mut TxtScratch::default())
    }
}

#[cfg(feature = "std")]
std::thread_local! {
    static TX_SCRATCH: core::cell::RefCell<TxScratch> =
        const { core::cell::RefCell::new(TxScratch {
            residual: Vec::new(), coeffs: Vec::new(), packed: Vec::new(),
            dq_full: Vec::new(), inv: Vec::new(), dqcoeff: Vec::new(),
        }) };
}

/// C `svt_av1_compute_cul_level` (full_loop.c:1366). The sum runs over
/// `scan[0..eob]` in C, but every position at or past `eob` in scan order
/// is zero by construction (`eob_from_qcoeff` derives eob FROM the buffer;
/// `optimize_b` zeroes the tail it truncates), so the same total comes
/// straight off the raster — no gather, and the abs+add reduction
/// vectorises. C's own AVX2 port (`svt_av1_compute_cul_level_avx2`,
/// convolve_avx2.c:1981) still pays an `_mm256_i32gather_epi32` per
/// 8 positions; this arm is strictly less work. The 63-cap early exit
/// survives per chunk: once `cul` reaches COEFF_CONTEXT_MASK the answer
/// cannot change.
pub(crate) fn compute_cul_level(qcoeff: &[i32]) -> u8 {
    let mut cul: u32 = 0;
    // The per-element `.min(64)` is free under pminud and keeps the u32
    // accumulator unwrappable (any |q| >= 64 already saturates the answer).
    for chunk in qcoeff.chunks(32) {
        cul += chunk.iter().map(|q| q.unsigned_abs().min(64)).sum::<u32>();
        if cul >= 63 {
            break;
        }
    }
    cul = cul.min(63);
    let dc = qcoeff.first().copied().unwrap_or(0);
    if dc < 0 {
        cul |= 1 << 6;
    } else if dc > 0 {
        cul += 2 << 6;
    }
    cul as u8
}

/// [`compute_cul_level`] in C's form (`svt_av1_compute_cul_level`,
/// full_loop.c:1366): the scan prefix `0..eob`, stopping once the sum
/// saturates.
pub(crate) fn compute_cul_level_scan(qcoeff: &[i32], scan: &[u16], eob: u16) -> u8 {
    let mut cul: u32 = 0;
    for &pos in &scan[..eob as usize] {
        cul += qcoeff[pos as usize].unsigned_abs();
        if cul >= 63 {
            break;
        }
    }
    let mut cul = cul.min(63);
    let dc = qcoeff.first().copied().unwrap_or(0);
    if dc < 0 {
        cul |= 1 << 6;
    } else if dc > 0 {
        cul += 2 << 6;
    }
    cul as u8
}

/// C's coefficient-SATD early exit, carried across one `tx_type_search` loop.
///
/// C `tx_type_search`, `product_coding_loop.c:4741-4755`, verbatim:
///
/// ```text
/// if (satd_early_exit_th) {
///     int satd = svt_aom_satd(&tx_coeffs[txb_1d_offset], txbwidth * txbheight)
///                << ctx->mds_subres_step;
///     if (satd < best_satd_tx_search) { best_satd_tx_search = satd; }
///     else if ((satd - best_satd_tx_search) * 100
///              > best_satd_tx_search * satd_early_exit_th) { continue; }
///     ...
/// }
/// svt_aom_quantize_inv_quantize(...)   // survivors only
/// ```
///
/// `best` is a RUNNING minimum over the whole search (C initialises it once at
/// `:4643`, before the tx-type-group loop, not per group), so the admitted set
/// depends on candidate ORDER — which is why the screen is threaded through the
/// loop as one object rather than recomputed per call. DCT_DCT is always the
/// first candidate and always faces `best == i64::MAX`, so it is never rejected
/// and `dct_cost` (the rate gate's denominator) is always populated.
///
/// `<< ctx->mds_subres_step` is absent because the port has no subsampled-
/// residual mode (`mds_subres_step` is 0 at every preset it expresses); the
/// shift would scale both sides of every comparison identically anyway.
pub(super) struct SatdScreen {
    /// C `satd_early_exit_th`, already qp-scaled by the caller. The screen is
    /// only constructed when this is non-zero (C's `if (satd_early_exit_th)`).
    th: i64,
    /// C `best_satd_tx_search`.
    best: i64,
    /// The last trial's SATD and the `best` it faced BEFORE being folded in —
    /// for the `SVTAV1_TXT_XY` dump only, which prints the pre-update value.
    last: (i64, i64),
}

impl SatdScreen {
    /// C `best_satd_tx_search = INT_MAX` (`product_coding_loop.c:4643`).
    pub(super) fn new(th: i64) -> Self {
        SatdScreen {
            th,
            best: i64::MAX,
            last: (0, 0),
        }
    }

    /// The last trial's `(satd, best_before_update)`, for the dump.
    pub(super) fn last(&self) -> (i64, i64) {
        self.last
    }

    /// Fold one trial's coefficients in; `true` promotes it to quantize.
    ///
    /// C's SATD is an i32 sum (common_dsp_rtcd.c:48); this screen retains
    /// the port's wider i64 sum. Narrowing would change large-coefficient
    /// inputs, witnessed by the DSP reduction test's closed-form edge cases.
    fn admit(&mut self, coeffs: &[i32]) -> bool {
        #[cfg(target_arch = "x86_64")]
        let satd = svtav1_dsp::hadamard::sum_abs_coeffs_wide(coeffs);
        // Preserve the existing inlined reduction on other architectures.
        #[cfg(not(target_arch = "x86_64"))]
        let satd = {
            let mut satd: i64 = 0;
            for &c in coeffs.iter() {
                satd += c.unsigned_abs() as i64;
            }
            satd
        };
        self.last = (satd, self.best);
        if satd < self.best {
            self.best = satd;
            true
        } else {
            (satd - self.best) * 100 <= self.best * self.th
        }
    }
}

mod bd8;
mod hbd;
pub(super) use bd8::{try_tx_unit_gated, tx_unit, tx_unit_screened_into};
pub(super) use hbd::{Bd10Rd, tx_unit_hbd_screened};
pub(crate) use hbd::{
    TxRdArgs, TxUnitOutHbd, predict_unit_hbd, try_tx_unit_hbd_gated, tx_unit_hbd,
};

#[cfg(feature = "std")]
pub(super) fn neigh_dbg(
    recon: &[u16],
    stride: usize,
    abs_x: usize,
    abs_y: usize,
    w: usize,
    h: usize,
    mode: u8,
) {
    use crate::leaf_funnel::predict::dbg_xy;
    static XY: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
    if dbg_xy(&XY, "SVTAV1_NEIGH_XY") != Some((abs_x, abs_y)) {
        return;
    }
    let tl = if abs_x > 0 && abs_y > 0 {
        recon[(abs_y - 1) * stride + abs_x - 1]
    } else {
        0
    };
    let top: Vec<u16> = (0..8.min(w))
        .map(|i| recon[(abs_y - 1) * stride + abs_x + i])
        .collect();
    let left: Vec<u16> = (0..8.min(h))
        .map(|j| recon[(abs_y + j) * stride + abs_x - 1])
        .collect();
    eprintln!("PNEIGH org=({abs_x},{abs_y}) mode={mode} tl={tl} top={top:?} left={left:?}");
}

#[cfg(not(feature = "std"))]
pub(super) fn neigh_dbg(
    _recon: &[u16],
    _stride: usize,
    _abs_x: usize,
    _abs_y: usize,
    _w: usize,
    _h: usize,
    _mode: u8,
) {
}

pub(super) fn energy_region(coeffs: &[i32], stride: usize, w: usize, h: usize) -> u64 {
    let mut e: u64 = 0;
    for r in 0..h {
        for c in 0..w {
            let v = coeffs[r * stride + c] as i64;
            e += (v * v) as u64;
        }
    }
    e
}

#[allow(clippy::too_many_arguments)]

/// C `svt_get_qmpsnr_matrix` for this tx unit. The allocation is the port's
/// uncached equivalent of C's encoder-init `qmpsnr_weights` table; it is inert
/// unless the resolved Ratchet QM-PSNR switch is on.
/// C `svt_use_qmpsnr` (full_loop.c:688-695): transform-type-independent gate
/// controlling coefficient-domain distortion, `DEFAULT_SHAPE`, and `skip_tx`
/// suppression.
pub(super) fn use_qmpsnr(
    qmpsnr: bool,
    coded_lossless: bool,
    qm_level: u8,
    allintra: bool,
    tx_search: bool,
) -> bool {
    (allintra || tx_search) && qmpsnr && qm_level < 15 && !coded_lossless
}

#[inline]
pub(super) fn bias_mode_class(intra_dir: usize) -> crate::tx_bias::BiasModeClass {
    match intra_dir {
        0 | 9 | 10 | 11 => crate::tx_bias::BiasModeClass::IntraBlurry,
        1 | 2 | 12 => crate::tx_bias::BiasModeClass::IntraNeutral,
        _ => crate::tx_bias::BiasModeClass::IntraOther,
    }
}

#[inline]
pub(super) fn tx_bias_tuple(
    intra_dir: usize,
    w: usize,
    h: usize,
    ac_bias_eff: f64,
    tx_bias: u8,
) -> Option<(crate::tx_bias::BiasModeClass, u32, u32, f64, u8)> {
    (tx_bias > 0).then(|| {
        (
            bias_mode_class(intra_dir),
            w as u32,
            h as u32,
            if ac_bias_eff > 0.0 { 1.0 } else { 0.0 },
            tx_bias,
        )
    })
}

/// Spatial `(residual_dist, pred_dist)` pair in pixel-space `<< 4` units for
/// the 8-bit TX unit and video TX-search winner recomputation.
#[allow(clippy::too_many_arguments)]
pub(super) fn spatial_dist_pair_u8(
    src: &[u8],
    src_off: usize,
    src_stride: usize,
    pred: &[u8],
    pred_off: usize,
    pred_stride: usize,
    recon: &[u8],
    recon_stride: usize,
    crop_w: usize,
    crop_h: usize,
    intra_dir: usize,
    frame: &FunnelFrame,
    pred_tx_bias: bool,
) -> (u64, u64) {
    let mut sse: u64 = svtav1_dsp::variance::sse(
        &src[src_off..],
        src_stride,
        recon,
        recon_stride,
        crop_w,
        crop_h,
    );
    if frame.tx_bias > 0 {
        sse = crate::tx_bias::facade_bias(
            sse as i64,
            bias_mode_class(intra_dir),
            true,
            crop_w as u32,
            crop_h as u32,
            0,
            if frame.ac_bias_eff > 0.0 { 1.0 } else { 0.0 },
            frame.tx_bias,
        ) as u64;
    }
    if frame.ac_bias_eff > 0.0 {
        sse += svtav1_dsp::ac_bias::psy_full_dist(
            src,
            src_off,
            src_stride,
            recon,
            0,
            recon_stride,
            crop_w,
            crop_h,
            frame.ac_bias_eff,
        );
    }
    let mut pd = svtav1_dsp::variance::sse(
        &src[src_off..],
        src_stride,
        &pred[pred_off..],
        pred_stride,
        crop_w,
        crop_h,
    );
    if pred_tx_bias && frame.tx_bias > 0 {
        pd = crate::tx_bias::facade_bias(
            pd as i64,
            bias_mode_class(intra_dir),
            true,
            crop_w as u32,
            crop_h as u32,
            0,
            if frame.ac_bias_eff > 0.0 { 1.0 } else { 0.0 },
            frame.tx_bias,
        ) as u64;
    }
    if frame.ac_bias_eff > 0.0 && frame.reference == crate::reference::SvtReference::Ratchet {
        pd += svtav1_dsp::ac_bias::psy_full_dist(
            src,
            src_off,
            src_stride,
            pred,
            pred_off,
            pred_stride,
            crop_w,
            crop_h,
            frame.ac_bias_eff,
        );
    }
    (sse << 4, pd << 4)
}

/// Spatial `(residual_dist, pred_dist)` pair in pixel-space `<< 4` units for
/// the HBD TX unit and video TX-search winner recomputation.
#[allow(clippy::too_many_arguments)]
pub(super) fn spatial_dist_pair_hbd(
    src: &[u16],
    src_off: usize,
    src_stride: usize,
    pred: &[u16],
    pred_off: usize,
    pred_stride: usize,
    recon: &[u16],
    recon_stride: usize,
    crop_w: usize,
    crop_h: usize,
    intra_dir: usize,
    tx_bias: u8,
    ac_bias_eff: f64,
    pred_tx_bias: bool,
) -> (u64, u64) {
    let mut sse = svtav1_dsp::hbd::full_distortion_kernel16_bits(
        src,
        src_off,
        src_stride,
        recon,
        0,
        recon_stride,
        crop_w,
        crop_h,
    );
    if tx_bias > 0 {
        sse = crate::tx_bias::facade_bias(
            sse as i64,
            bias_mode_class(intra_dir),
            true,
            crop_w as u32,
            crop_h as u32,
            0,
            0.0,
            tx_bias,
        ) as u64;
    }
    if ac_bias_eff > 0.0 {
        sse += svtav1_dsp::ac_bias::psy_full_dist_hbd(
            src,
            src_off,
            src_stride,
            recon,
            0,
            recon_stride,
            crop_w,
            crop_h,
            ac_bias_eff,
        );
    }
    let mut dp_sse = svtav1_dsp::hbd::full_distortion_kernel16_bits(
        src,
        src_off,
        src_stride,
        pred,
        pred_off,
        pred_stride,
        crop_w,
        crop_h,
    );
    if pred_tx_bias && tx_bias > 0 {
        dp_sse = crate::tx_bias::facade_bias(
            dp_sse as i64,
            bias_mode_class(intra_dir),
            true,
            crop_w as u32,
            crop_h as u32,
            0,
            0.0,
            tx_bias,
        ) as u64;
    }
    if ac_bias_eff > 0.0 {
        dp_sse += svtav1_dsp::ac_bias::psy_full_dist_hbd(
            src,
            src_off,
            src_stride,
            pred,
            pred_off,
            pred_stride,
            crop_w,
            crop_h,
            ac_bias_eff,
        );
    }
    (sse << 4, dp_sse << 4)
}

/// Frequency-domain residual/prediction distortion pair for the packed
/// coefficient corner, QM-PSNR weighted when `weights` is present.
fn freq_dist_pair(
    packed: &[i32],
    dqcoeff: &[i32],
    pw: usize,
    ph: usize,
    eob: u16,
    weights: Option<&[u8]>,
    three_quad_energy: u64,
    log_scale: i32,
    bias: Option<(crate::tx_bias::BiasModeClass, u32, u32, f64, u8)>,
) -> (u64, u64) {
    let (mut d, mut dp) = if let Some(wts) = weights {
        crate::qm::qm_full_distortion(packed, dqcoeff, pw, pw, ph, u32::from(eob), Some(wts), pw)
    } else if eob > 0 {
        (
            svtav1_dsp::residual::sse_i32(&packed[..pw * ph], &dqcoeff[..pw * ph]),
            svtav1_dsp::residual::sq_sum_i32(&packed[..pw * ph]),
        )
    } else {
        let energy = svtav1_dsp::residual::sq_sum_i32(&packed[..pw * ph]);
        (energy, energy)
    };
    // The facade bias is part of the distortion kernel and therefore applies
    // BEFORE C's caller adds the discarded 64-wide quadrant energy and scales
    // the result (pic_operators.c:191-253, product_coding_loop.c:5138-5148).
    if let Some((class, area_w, area_h, ac_bias, tx_bias)) = bias {
        d = crate::tx_bias::facade_bias(d as i64, class, true, area_w, area_h, 0, ac_bias, tx_bias)
            as u64;
        dp = crate::tx_bias::facade_bias(
            dp as i64, class, true, area_w, area_h, 0, ac_bias, tx_bias,
        ) as u64;
    }
    d += three_quad_energy;
    dp += three_quad_energy;
    let shift = (1 - log_scale) * 2;
    if shift < 0 {
        (d << (-shift), dp << (-shift))
    } else {
        (d >> shift, dp >> shift)
    }
}

/// C TxType index -> Rust TxType (identical numbering).
pub(crate) const TX_TYPE_FROM_C: [svtav1_types::transform::TxType; 16] = {
    use svtav1_types::transform::TxType::*;
    [
        DctDct,
        AdstDct,
        DctAdst,
        AdstAdst,
        FlipAdstDct,
        DctFlipAdst,
        FlipAdstFlipAdst,
        AdstFlipAdst,
        FlipAdstAdst,
        Idtx,
        VDct,
        HDct,
        VAdst,
        HAdst,
        VFlipAdst,
        HFlipAdst,
    ]
};

/// The port's `TxSize` for each C `TxSize` INDEX (`coeff_c::TX_*`, C's
/// `TX_SIZES_ALL` order) — the two enumerations of the same 19 shapes.
///
/// Indexed, not matched on `(w, h)`: `tx_unit_inner` already computes the C
/// index once as `c_tx`, and the second 19-arm branch chain was 6,984,051 calls
/// and 167.4 M Ir (0.36 % of a 512x512 photo frame at preset 2) for a value it
/// was holding. Pinned against `rs_tx_size_match` by
/// `rs_tx_size_table_matches_the_match_form`.
#[rustfmt::skip]
pub(crate) const TX_SIZE_FROM_C: [svtav1_types::transform::TxSize; 19] = {
    use svtav1_types::transform::TxSize::*;
    [
        Tx4x4, Tx8x8, Tx16x16, Tx32x32, Tx64x64,
        Tx4x8, Tx8x4, Tx8x16, Tx16x8, Tx16x32,
        Tx32x16, Tx32x64, Tx64x32, Tx4x16, Tx16x4,
        Tx8x32, Tx32x8, Tx16x64, Tx64x16,
    ]
};

/// `(w, h)` -> the port's `TxSize`, for the call sites that do not already hold
/// the C index. Prefer `TX_SIZE_FROM_C[c_tx]` where `c_tx` is in scope.
#[inline]
pub(super) fn rs_tx_size(w: usize, h: usize) -> svtav1_types::transform::TxSize {
    TX_SIZE_FROM_C[cc::tx_size_from_dims(w, h)]
}

/// The readable form of [`rs_tx_size`], kept as the table's oracle.
#[cfg(test)]
pub(super) fn rs_tx_size_match(w: usize, h: usize) -> Option<svtav1_types::transform::TxSize> {
    use svtav1_types::transform::TxSize;
    Some(match (w, h) {
        (4, 4) => TxSize::Tx4x4,
        (8, 8) => TxSize::Tx8x8,
        (16, 16) => TxSize::Tx16x16,
        (32, 32) => TxSize::Tx32x32,
        (64, 64) => TxSize::Tx64x64,
        (4, 8) => TxSize::Tx4x8,
        (8, 4) => TxSize::Tx8x4,
        (8, 16) => TxSize::Tx8x16,
        (16, 8) => TxSize::Tx16x8,
        (16, 32) => TxSize::Tx16x32,
        (32, 16) => TxSize::Tx32x16,
        (32, 64) => TxSize::Tx32x64,
        (64, 32) => TxSize::Tx64x32,
        (4, 16) => TxSize::Tx4x16,
        (16, 4) => TxSize::Tx16x4,
        (8, 32) => TxSize::Tx8x32,
        (32, 8) => TxSize::Tx32x8,
        (16, 64) => TxSize::Tx16x64,
        (64, 16) => TxSize::Tx64x16,
        _ => return None,
    })
}
