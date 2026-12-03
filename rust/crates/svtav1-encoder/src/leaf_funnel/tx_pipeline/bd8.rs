//! 8-bit TX pipeline, split from `tx_pipeline.rs`.

use super::*;

/// Forward transform + (optional RDOQ) quantize + inverse recon + dist +
/// coeff bits for one TX unit. Mirrors the DCT/TXT iteration body of
/// `tx_type_search` / `perform_dct_dct_tx` / `svt_aom_full_loop_uv`.
///
/// `spatial_dist`: MDS3 (recon vs source SSE << 4); else the MDS1
/// freq-domain path. `rdoq` is the resolved `ctx->rdoq_ctrls` row for the
/// caller's stage — `frame.rdoq` on the regular lane, the bypass-cleared
/// `LightPd1Signals::rdoq` on the light lane, `RdoqCtrls::DISABLED` where C
/// has `mds_do_rdoq == false`. The `eob_th`/`eob_fast_th`/`skip_uv`/
/// `dct_dct_only` gates are applied inside (full_loop.c:1765-1894).
///
/// `crop`: the cropped-TX distortion extent — C `cropped_tx_width` /
/// `cropped_tx_height` (product_coding_loop.c:4664, and the chroma
/// `_uv` twin at full_loop.c:2228), from `frame_geom::cropped_tx_dims`.
/// It clips ONLY the spatial distortion kernels (SSE / psy / tx-bias
/// facade) to the part of this TX block that is inside the ALIGNED
/// frame — never the residual, transform, quantizer, RDOQ, recon or
/// coefficient rate, all of which C runs over the FULL tx block. On a
/// 64-aligned frame `crop == (w, h)` and every expression below is
/// unchanged; only a partial-superblock straddle can make them differ.
///
/// `need_recon`: does the CALLER read [`TxUnitOut::recon`]? C gates its inverse
/// transform on `ctx->mds_do_spatial_sse || (!is_inter && cand->tx_depth)`
/// (`product_coding_loop.c:4783-4784`, chroma twin `full_loop.c:2313`), and the
/// all-intra derivation pins `spatial_sse_full_loop_level = 3`, so C's MDS1 and
/// MDS2 invert nothing at all. This is an EXPLICIT caller parameter, not
/// `spatial_dist` reused: `spatial_dist == false && need_recon == true` is a
/// legal combination the moment a depth-1 neighbour prediction needs the
/// reconstruction, and inferring it would make a future caller silently wrong.
/// Default `true`.
///
/// `rate_mode`: which of C's coefficient-rate tiers this call site consumes —
/// see [`RateMode`].
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn tx_unit(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
) -> TxUnitOut {
    tx_unit_gated(
        src,
        src_stride,
        src_off,
        pred,
        pred_stride,
        pred_off,
        w,
        h,
        tx_type,
        plane_type,
        txb_skip_ctx,
        dc_sign_ctx,
        intra_dir,
        qt,
        frame,
        rates,
        rdoq,
        spatial_dist,
        crop,
        need_recon,
        rate_mode,
        TxGate::default(),
    )
}

/// Fallible [`tx_unit_gated`].
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn try_tx_unit_gated(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
    gate: TxGate,
) -> crate::EncodeResult<TxUnitOut> {
    Ok(tx_unit_screened(
        src,
        src_stride,
        src_off,
        pred,
        pred_stride,
        pred_off,
        w,
        h,
        tx_type,
        plane_type,
        txb_skip_ctx,
        dc_sign_ctx,
        intra_dir,
        qt,
        frame,
        rates,
        rdoq,
        spatial_dist,
        crop,
        need_recon,
        rate_mode,
        None,
        gate,
    )?
    .expect("no screen was passed, so the unit is always committed"))
}

/// [`tx_unit`] with a caller-supplied [`TxGate`] — the chroma N4
/// (`full_loop.c:2240-2252`) and `tx_search_skip_flag` paths need a
/// non-default gate; every other caller goes through [`tx_unit`].
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn tx_unit_gated(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
    gate: TxGate,
) -> TxUnitOut {
    try_tx_unit_gated(
        src,
        src_stride,
        src_off,
        pred,
        pred_stride,
        pred_off,
        w,
        h,
        tx_type,
        plane_type,
        txb_skip_ctx,
        dc_sign_ctx,
        intra_dir,
        qt,
        frame,
        rates,
        rdoq,
        spatial_dist,
        crop,
        need_recon,
        rate_mode,
        gate,
    )
    .expect("tx_unit allocation")
}

/// [`tx_unit`] with C's SATD early exit wired into its middle.
///
/// C's `tx_type_search` (`product_coding_loop.c:4729-4776`) runs the tx-type
/// trial in TWO phases: the CHEAP one is the forward transform alone
/// (`svt_aom_estimate_transform`, `:4729`) plus a SATD over the coefficients it
/// just produced (`svt_aom_satd`, `:4742`); the EXPENSIVE one — quantize,
/// conditional RDOQ, inverse, distortion, coefficient rate
/// (`svt_aom_quantize_inv_quantize`, `:4757`, and everything after it) — runs
/// only for the trials the SATD admits (`:4753`'s `continue` skips the rest of
/// the loop body entirely). `screen` is that gate, evaluated at exactly C's
/// position in the pipeline; `None` restores the single-phase [`tx_unit`].
///
/// Returns `None` for a REJECTED trial — one C never quantizes. A rejected
/// trial contributes nothing on either side (C's `continue` is before every
/// write to `eob_txt` / `y_txb_coeff_bits_txt` / `best_cost_tx_search`), so
/// admitting it and discarding its result afterwards — which is what this port
/// did until 2026-09-04 — produces the same bytes and pays for the whole
/// expensive phase to do it. Measured on `benchmarks/callcount_2026-09-04`:
/// 488,414 committed trials against C's 270,415 at gradient 512x512 qp40
/// preset 2, one edge worth 45.20 % of the port's instruction count.
///
/// OWNED-OUTPUT form: allocates a fresh [`TxOutBufs`] for this one call and
/// moves it into the returned [`TxUnitOut`]. The tx-type SEARCH does not use
/// it — `txt_search` drives [`tx_unit_screened_into`] over two pooled buffers,
/// C's shape — but the ~19 % of call sites that consume the buffers by value
/// (chroma, CFL, MDS1, the CFL-alpha loop) do, and their allocation count is
/// unchanged.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn tx_unit_screened(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
    screen: Option<&mut SatdScreen>,
    gate: TxGate,
) -> crate::EncodeResult<Option<TxUnitOut>> {
    // EMPTY, deliberately: `grown_out` then fills each buffer with the same
    // `vec![0; n]`, of the same size, at the same point in `tx_unit_inner` as
    // before this change — so an owned-output call site's allocation count,
    // sizes, allocator entry points AND live-set interleaving are unchanged.
    // Both cheaper alternatives were measured and rejected: `grown_out`'s
    // `resize` on an empty buffer cost +0.88 M `memset` calls and moved 2 M
    // allocations from `calloc` to `malloc`, and pre-sizing here instead moved
    // the aarch64 inter peak RSS at 2048 by +4.4 %.
    let mut bufs = TxOutBufs::default();
    let Some(m) = tx_unit_screened_into(
        src,
        src_stride,
        src_off,
        pred,
        pred_stride,
        pred_off,
        w,
        h,
        tx_type,
        plane_type,
        txb_skip_ctx,
        dc_sign_ctx,
        intra_dir,
        qt,
        frame,
        rates,
        rdoq,
        spatial_dist,
        crop,
        need_recon,
        rate_mode,
        screen,
        // The owned-output sites are single-shot: there is no tx-type loop
        // above them to share a residual across, so each derives its own,
        // exactly as C's `perform_dct_dct_tx` / `full_loop_uv` do.
        None,
        gate,
        &mut bufs,
    )?
    else {
        return Ok(None);
    };
    // `bufs` started empty, so each buffer was allocated exactly once, at its
    // final size: the `truncate`s are no-ops on this path and only exist so a
    // future caller that hands in a warm `TxOutBufs` still gets the exact
    // `TxUnitOut` contract (`qcoeff` of length `pw * ph`, `recon` of length
    // `w * h` or EMPTY).
    let mut qcoeff = bufs.qcoeff;
    qcoeff.truncate(m.q_len);
    let mut recon = bufs.recon;
    recon.truncate(m.recon_len);
    Ok(Some(TxUnitOut {
        eob: m.eob,
        qcoeff,
        recon,
        dist: m.dist,
        dist_pred: m.dist_pred,
        bits: m.bits,
        cul: m.cul,
        txb_culs: [m.cul, 0, 0, 0],
    }))
}

/// [`tx_unit_screened`] writing its two outputs into CALLER-OWNED buffers —
/// C's `ctx->quant_coeff_ptr[txt_itr]` / `ctx->recon_ptr[txt_itr]` shape. See
/// [`TxOutBufs`].
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn tx_unit_screened_into(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
    screen: Option<&mut SatdScreen>,
    pre_residual: Option<&[i16]>,
    gate: TxGate,
    out: &mut TxOutBufs,
) -> crate::EncodeResult<Option<TxUnitMeta>> {
    // Borrow the per-thread scratch (see [`TxScratch`]). `try_borrow_mut`
    // rather than `borrow_mut`: tx_unit calls only DSP / quant / rate kernels
    // and never re-enters itself, but a future re-entrant caller should get a
    // fresh scratch, not a panic.
    //
    // `Result<_, screen>`: on a failed borrow the `&mut SatdScreen` is handed
    // BACK out of the closure rather than dropped inside it, so the fallback
    // path below can still run the gate. Same contract as
    // `detect::with_satd_scratch`'s closure hand-back.
    #[cfg(feature = "std")]
    let screen = {
        let taken = TX_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut sc) => Ok(tx_unit_inner(
                &mut sc,
                src,
                src_stride,
                src_off,
                pred,
                pred_stride,
                pred_off,
                w,
                h,
                tx_type,
                plane_type,
                txb_skip_ctx,
                dc_sign_ctx,
                intra_dir,
                qt,
                frame,
                rates,
                rdoq,
                spatial_dist,
                crop,
                need_recon,
                rate_mode,
                screen,
                pre_residual,
                gate,
                out,
            )),
            Err(_) => Err(screen),
        });
        match taken {
            Ok(o) => return o,
            Err(screen) => screen,
        }
    };
    let mut sc = TxScratch::default();
    tx_unit_inner(
        &mut sc,
        src,
        src_stride,
        src_off,
        pred,
        pred_stride,
        pred_off,
        w,
        h,
        tx_type,
        plane_type,
        txb_skip_ctx,
        dc_sign_ctx,
        intra_dir,
        qt,
        frame,
        rates,
        rdoq,
        spatial_dist,
        crop,
        need_recon,
        rate_mode,
        screen,
        pre_residual,
        gate,
        out,
    )
}

pub(in super::super) fn tx_unit_inner(
    sc: &mut TxScratch,
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    spatial_dist: bool,
    crop: (usize, usize),
    need_recon: bool,
    rate_mode: RateMode,
    screen: Option<&mut SatdScreen>,
    pre_residual: Option<&[i16]>,
    gate: TxGate,
    out: &mut TxOutBufs,
) -> crate::EncodeResult<Option<TxUnitMeta>> {
    #[cfg(all(test, feature = "fallible-alloc"))]
    if gate.fail_alloc {
        let _ = crate::vecpool::try_zeroed_vec::<u8>(usize::MAX)?;
    }
    let (crop_w, crop_h) = crop;
    debug_assert!(crop_w <= w && crop_h <= h, "crop must clip, never extend");
    let n = w * h;
    let c_tx = cc::tx_size_from_dims(w, h);
    let rs_tx_type = TX_TYPE_FROM_C[tx_type];
    let qmpsnr_enabled = use_qmpsnr(
        frame.qmpsnr,
        frame.coded_lossless,
        qt.qm_level,
        frame.allintra,
        gate.tx_search,
    );
    // C `perform_dct_dct_tx` / `tx_type_search`: a spatial skip estimate has
    // no transform coefficients to weight, so QM-PSNR disables tx_search_skip_flag.
    let skip_tx = gate.skip_tx && !qmpsnr_enabled;

    // Build directly (clear + push, into the reused scratch) rather than
    // `vec![0; n]` + full overwrite: every element is written below, so the
    // zero-fill was dead. This pushes exactly h*w = n values in row-major order
    // — byte-identical contents, no `calloc`/`memset`, and after warmup no
    // allocation either.
    let TxScratch {
        residual,
        coeffs,
        packed: packed_buf,
        dq_full,
        inv,
        dqcoeff: dqcoeff_buf,
    } = sc;
    // C `tx_search_skip_flag` (product_coding_loop.c:5413/6990): the MDS3
    // `bypass_tx_th` shortcut — the residual and forward transform are
    // skipped entirely and the quantized output is all-zero, producing
    // `eob = 0` (recon = pred copy, dist = sse(src,pred)) through the
    // normal zero-coeff path below.
    let residual: &[i16] = if skip_tx {
        // Under the shortcut C never fills `cand_bf->residual` — the
        // transform is skipped and `coeffs` stays zeroed. The residual
        // derivation is dead work here; return an empty slice (the
        // transform branches below are gated off too).
        &[]
    } else {
        // C derives the residual ONCE per (tx-depth, TXB) —
        // `perform_tx_partitioning`'s `svt_aom_residual_kernel` at
        // `product_coding_loop.c:5336`, into `cand_bf->residual->y_buffer` — and
        // every tx-type trial then transforms THAT buffer
        // (`svt_aom_estimate_transform` reads it at `:4730`; `tx_type_search` has
        // no edge into the residual kernel at all). `pre_residual` is that shared
        // buffer: `txt_search` fills it once before its group loop and hands the
        // same slice to every trial. `None` restores the per-call derivation, which
        // is what a single-shot call site (MDS1, chroma, CfL, the owned-output
        // wrapper) wants — C's `perform_dct_dct_tx` and `full_loop_uv` likewise
        // derive their own.
        match pre_residual {
            Some(r) => &r[..n],
            None => {
                crate::vecpool::try_grow_vec(residual, n)?;
                let r = &mut residual[..n];
                // Every element is written by the kernel, so no zero-fill is needed
                // and the reused buffer cannot leak a previous TU's values.
                svtav1_dsp::residual::residual_i16(
                    &src[src_off..],
                    src_stride,
                    &pred[pred_off..],
                    pred_stride,
                    w,
                    h,
                    r,
                );
                &*r
            }
        }
    };
    // `coeffs` is `zeroed` ONLY for the `skip_tx` arm — every other branch
    // (the lossless WHT, the SIMD/scalar transform, and the N4 mask on top)
    // writes all `n` elements before anything reads them. The `memset` the
    // `zeroed` pays is the #1 allocator-side cost in the funnel (see
    // [`TxScratch::grown`]'s doc for the measured share); the transform's own
    // stores make it dead on the common path.
    let coeffs = if skip_tx {
        TxScratch::zeroed(coeffs, n)?
    } else {
        TxScratch::grown(coeffs, n)?
    };
    // Coded-lossless (issue #5): C `svt_av1_estimate_transform`
    // (transforms.c:3950-3963) takes the 4x4 Walsh-Hadamard instead of the
    // DCT when the segment is lossless AND the tx is TX_4X4 (larger sizes fall
    // through — they cannot occur here because `mimic_only_tx_4x4` forces
    // every 8x8 block to depth 1, but the guard is kept as C keeps it), and
    // stores the kernel's output TRANSPOSED: `coeff_buffer[(j << 2) + i] =
    // dst[(i << 2) + j]`. The lossless tx type is always DCT_DCT (asserted
    // in C; the injection filter and `txt_on = false` guarantee it here).
    let lossless_wht = frame.coded_lossless && w == 4 && h == 4;
    if skip_tx {
        // `tx_search_skip_flag` — C skips the transform; `coeffs` is
        // already zeroed. The quantizer below sees all-zero input and
        // produces eob = 0.
    } else if lossless_wht {
        debug_assert_eq!(tx_type, cc::DCT_DCT, "lossless txb must be DCT_DCT");
        let mut res16 = [0i16; 16];
        res16.copy_from_slice(&residual[..16]);
        let mut dst = [0i32; 16];
        svtav1_dsp::fwd_txfm::fwht4x4(&res16, &mut dst, 4);
        for i in 0..4 {
            for j in 0..4 {
                coeffs[(j << 2) + i] = dst[(i << 2) + j];
            }
        }
    } else {
        let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch(
            residual,
            coeffs,
            w,
            TX_SIZE_FROM_C[c_tx],
            rs_tx_type,
        );
        debug_assert!(ok, "fwd txfm {w}x{h} type {tx_type}");
        // C `svt_get_qmpsnr_coeff_shape` (`full_loop.h:31-34`): QM-PSNR
        // forces `DEFAULT_SHAPE` whenever `svt_use_qmpsnr` is true, regardless
        // of transform type (`tx_type`).
        if gate.n4 && !qmpsnr_enabled {
            let kw = w >> 2;
            let kh = h >> 2;
            for r in kh..h {
                for c in 0..w {
                    coeffs[r * w + c] = 0;
                }
            }
            for r in 0..kh.min(h) {
                for c in kw..w {
                    coeffs[r * w + c] = 0;
                }
            }
        }
    }

    // ---- C's SATD early exit, at C's position: after the forward transform,
    // BEFORE the quantizer (product_coding_loop.c:4741-4755 sits between
    // `svt_aom_estimate_transform` at :4729 and `svt_aom_quantize_inv_quantize`
    // at :4757). A rejected trial returns here having paid only the residual
    // and the transform, exactly as C's `continue` does.
    //
    // Placed before the 64-dim fold to match C's ORDER; the two are
    // order-independent in practice because the fold only exists for w or h
    // > 32, and `search_dct_dct_only` forces `only_dct_dct` — hence
    // `satd_early_exit_th = 0` and no screen at all — on exactly those shapes.
    //
    // Placed AFTER the coded-lossless Walsh-Hadamard branch for the same
    // reason C's is after `svt_aom_estimate_transform`: C's SATD reads
    // whatever that call wrote, WHT included. The old post-hoc screen read a
    // DCT of the same residual instead. Both are unreachable — lossless
    // implies `txt_on == false` implies `only_dct` implies no screen — but
    // this position is the faithful one.
    if let Some(screen) = screen
        && !screen.admit(&coeffs[..n])
    {
        return Ok(None);
    }

    // 64-dim fold (svt_handle_transform64x64) + energy of discarded coeffs.
    let mut three_quad_energy: u64 = 0;
    let (pw, ph) = (w.min(32), h.min(32));
    let packed: &[i32] = if w > 32 || h > 32 {
        if w == 64 && h == 64 {
            three_quad_energy = energy_region(&coeffs[32..], 64, 32, 32)
                + energy_region(&coeffs[32 * 64..], 64, 64, 32);
        } else if w == 64 {
            // 64x32 / 64x16: top-right (w-32)-wide, h-tall region
            // (svt_handle_transform64x32_c / 64x16_c, transforms.c:3223).
            three_quad_energy = energy_region(&coeffs[32..], 64, 32, h.min(32));
        } else {
            // 32x64 / 16x64: bottom w-wide, (h-32)-tall region.
            three_quad_energy = energy_region(&coeffs[32 * w..], w, w, h - 32);
        }
        // Clear + extend rather than `vec![0; pw*ph]` + full copy: the loop
        // copies every one of the pw*ph elements, so the zero-fill was dead.
        // Byte-identical contents (same pw-wide rows in order).
        packed_buf.clear();
        crate::vecpool::try_reserve_vec(packed_buf, pw * ph)?;
        for r in 0..ph {
            packed_buf.extend_from_slice(&coeffs[r * w..r * w + pw]);
        }
        &packed_buf[..pw * ph]
    } else {
        // No 64-dim fold: the packed coefficients ARE `coeffs` (pw*ph == n), so
        // borrow instead of cloning. `packed` is read-only from here on — the
        // quantizer writes qcoeff/dqcoeff, never its input — which is what makes
        // dropping the copy byte-inert.
        &coeffs[..n]
    };

    let scan = crate::entropy::scan_tables::scan(
        c_tx,
        crate::entropy::scan_tables::TX_TYPE_TO_SCAN_INDEX[tx_type] as usize,
    );
    let log_scale = TX_SCALE_TAB[c_tx];
    // [SVT_HDR_MODE] QM slices for this txb (2D transforms only; U and V
    // share the chroma table class, the LEVEL is plane-selected by the
    // caller via `qt.qm_level`).
    let qm = if tx_type < 9 && qt.qm_level < 15 {
        crate::qm::qm_slices(usize::from(qt.qm_level), plane_type == 1, c_tx)
    } else {
        None
    };
    // GROWN, NOT ZEROED — C's `ctx->quant_coeff_ptr[txt_itr]` slot (see
    // [`TxOutBufs`]), which C allocates once per encoder thread and never
    // clears between trials. The same full-write proof the `dqcoeff` comment
    // below gives for the dequantized twin covers this buffer: every one of the
    // four quantizer paths defines all `pw * ph` positions before anything
    // reads them.
    let qcoeff: &mut [i32] = grown_out(&mut out.qcoeff, pw * ph)?;
    // GROWN, NOT ZEROED. Only `pw * ph` of this is ever indexed, and all four
    // quantizer paths write EVERY one of those positions before anything reads
    // them, so the re-zero this used to do was dead:
    //   * `quant::quantize_fp` / `quantize_b` reach
    //     `quant_coding::quantize_{fp,b}_raster`, whose cores loop
    //     `for rc in 0..min(coeffs.len(), qcoeff.len(), dqcoeff.len())` and
    //     write both outputs at every position — and `packed` is exactly
    //     `pw * ph` on both of its branches, so that minimum IS `pw * ph`;
    //   * `qm::quantize_fp_qm` / `quantize_b_qm` open with their OWN
    //     `dqcoeff[..coeffs.len()].fill(0)`, so on the QM path the caller's
    //     fill was a SECOND memset of the same bytes.
    // `optimize_b` then only revises positions the quantizer already wrote.
    // CONTROL: poisoning this buffer with 0x5A5A5A5A instead of zeroing it,
    // unconditionally in a release build, leaves regression_spotcheck 102/102
    // and identity_full_8bit 1100/1100 — nothing reads an unwritten position.
    let dqcoeff: &mut [i32] = TxScratch::grown(dqcoeff_buf, pw * ph)?;
    // C `perform_rdoq` (full_loop.c:1765-1771): `!is_lossless_segment &&
    // (mds_do_rdoq || is_encode_pass) && rdoq_ctrls.enabled`, then the
    // `!is_encode_pass` gates `dct_dct_only` / `skip_uv` — on the encode
    // pass BOTH are ignored, so a chroma txb RDOQs there even under a
    // `skip_uv` rdoq level. `rdoq.enabled`
    // IS the caller's `(mds_do_rdoq || is_encode_pass) && enabled` — a
    // caller on a stage where C has `mds_do_rdoq == false` (MDS1/MDS2)
    // passes `RdoqCtrls::DISABLED`. `frame.coded_lossless` is the port's
    // frame-level `is_lossless_segment` (the pipeline also forces
    // `rdoq_level = 0` there — both halves kept, they are C's two facts).
    let mut perform_rdoq = rdoq.enabled
        && !frame.coded_lossless
        && (gate.enc_pass
            || (!(rdoq.dct_dct_only && tx_type != cc::DCT_DCT)
                && !(rdoq.skip_uv && plane_type != 0)));
    let mut eob = if perform_rdoq {
        let mut e = match qm {
            Some((wt, iwt)) => {
                crate::qm::quantize_fp_qm(packed, scan, qt, log_scale, wt, iwt, qcoeff, dqcoeff)
            }
            None => crate::quant::quantize_fp(packed, scan, qt, log_scale, qcoeff, dqcoeff),
        };
        if e != 0 {
            // full_loop.c:1820-1844 — the eob-percentage gates.
            // `width * height` is the FULL txb area
            // (`tx_size_wide[txsize] * tx_size_high[txsize]`), not the
            // 32-capped pw*ph corner.
            let eob_perc = (u32::from(e) * 100) / (w * h) as u32;
            if eob_perc >= u32::from(rdoq.eob_th) {
                perform_rdoq = false;
            }
            if perform_rdoq && eob_perc >= u32::from(rdoq.eob_fast_th) {
                // full_loop.c:1827-1829 — `svt_fast_optimize_b`: the cheap
                // zbin-widened tail retraction on the fp-quantized coeffs.
                // `p->dequant_qtx` is C's int16 DC/AC pair; `QuantTable`
                // stores the same values widened to i32.
                crate::port_full_loop::fast_optimize_b(
                    packed,
                    &[qt.dequant[0] as i16, qt.dequant[1] as i16],
                    qcoeff,
                    dqcoeff,
                    &mut e,
                    c_tx,
                    tx_type,
                );
            }
            if !perform_rdoq {
                // full_loop.c:1831-1844 — RDOQ shut: the txb is RE-quantized
                // with `quantize_b`, discarding the fp result wholesale.
                e = match qm {
                    Some((wt, iwt)) => crate::qm::quantize_b_qm(
                        packed, scan, qt, log_scale, wt, iwt, qcoeff, dqcoeff,
                    ),
                    None => crate::quant::quantize_b(packed, scan, qt, log_scale, qcoeff, dqcoeff),
                };
            }
        }
        e
    } else {
        match qm {
            Some((wt, iwt)) => {
                crate::qm::quantize_b_qm(packed, scan, qt, log_scale, wt, iwt, qcoeff, dqcoeff)
            }
            None => crate::quant::quantize_b(packed, scan, qt, log_scale, qcoeff, dqcoeff),
        }
    };
    // full_loop.c:1875-1894 — the full trellis, only when RDOQ survived the
    // eob gates AND coefficients remain (`svt_fast_optimize_b` can retract
    // eob to 0).
    if perform_rdoq && eob != 0 {
        let tx_class = cc::TX_TYPE_TO_CLASS[tx_type];
        let light_rdoq = crate::quant::light_rdoq_low_dc_chroma(
            frame.allintra && frame.reference == crate::reference::SvtReference::Ratchet,
            gate.enc_pass,
            tx_type == svtav1_types::transform::TxType::Idtx as usize,
            plane_type,
            qcoeff[0],
            eob,
            (pw * ph) as u32,
        );
        let o_rdmult = crate::quant::rdoq_rdmult_full(
            frame.lambda as u32,
            plane_type,
            frame.sharpness,
            light_rdoq,
            frame.sharp_tx_active && plane_type == 0,
            frame.rdoq_allintra_rd_mult,
            // C `pred_mode >= NEARESTMV` — real inter only, so
            // the IBC sentinel stays on the intra axis.
            intra_dir == INTER_TXT_DIR,
        );
        #[cfg(feature = "std")]
        if crate::dbgenv::rdoqdbg() && plane_type == 0 {
            std::eprintln!(
                "RDOQCTX lam={} rdmult={} sharp={} sflag={} alli={} iinter={} eobth={} fastth={} cut=({},{}), qm={} tsc={} dsc={} eob0={}",
                frame.lambda,
                o_rdmult,
                frame.sharpness,
                frame.sharp_tx_active && plane_type == 0,
                frame.rdoq_allintra_rd_mult,
                intra_dir == INTER_TXT_DIR,
                rdoq.eob_th,
                rdoq.eob_fast_th,
                rdoq.cut_off_num,
                rdoq.cut_off_denum,
                qm.is_some(),
                txb_skip_ctx,
                dc_sign_ctx,
                eob,
            );
        }
        let o = crate::quant::OptimizeCtx {
            txb_costs: rates.coeff.txb(cc::txsize_entropy_ctx(c_tx), plane_type),
            eob_costs: &rates.coeff.eob[cc::TXSIZE_LOG2_MINUS4[c_tx]][plane_type],
            rdmult: o_rdmult,
            sharpness_flag: frame.sharp_tx_active && plane_type == 0,
            iwt: qm.map(|(_, iwt)| iwt),
            // C RDOQ prices coefficients with the ORIGINAL quantization
            // matrix (`qparam->qmatrix`, indexed at raster `ci`), not with the
            // row-major QM-PSNR distortion weights reserved for full
            // distortion (full_loop.c:1251 versus md_config_process.c:240).
            // C optimize_b weights RDOQ whenever the resolved
            // `enable_qmpsnr` config is on and a quantization matrix
            // exists (full_loop.c:1251). It does NOT use the narrower
            // `svt_use_qmpsnr` full-distortion gate (`qmpsnr_w`).
            qmpsnr: if qt.qmpsnr {
                qm.map(|(wt, _)| wt)
            } else {
                None
            },
            tx_size: c_tx,
            tx_class,
            txb_skip_ctx,
            dc_sign_ctx,
            cut_off_num: rdoq.cut_off_num,
            cut_off_denum: rdoq.cut_off_denum,
        };
        #[cfg(feature = "std")]
        let q194_fp = qcoeff.get(194).copied().unwrap_or(0);
        crate::quant::optimize_b(packed, qcoeff, dqcoeff, &mut eob, scan, qt, &o);
        #[cfg(feature = "std")]
        if crate::dbgenv::q194() && plane_type == 0 && w == 16 && h == 16 && tx_type == 2 {
            eprintln!(
                "Q194 t={} qfp={} q={} dq={} eob={} pk=[{},{},{}] rdm={}",
                packed.get(194).copied().unwrap_or(0),
                q194_fp,
                qcoeff.get(194).copied().unwrap_or(0),
                dqcoeff.get(194).copied().unwrap_or(0),
                eob,
                packed.first().copied().unwrap_or(0),
                packed.get(1).copied().unwrap_or(0),
                packed.get(2).copied().unwrap_or(0),
                o_rdmult,
            );
        }
    }
    // [SVT_HDR_MODE] fork noise normalization (see FunnelFrame field doc).
    // C runs it only on the ENCODE pass (`svt_aom_quantize_inv_quantize`,
    // full_loop.c:1989: `is_encode_pass && *eob != 0 && tx_type != IDTX &&
    // luma`), and the encode pass exists only when `pic_bypass_encdec` is 0
    // (allintra <= M3, video <= M2 at 8 bits / <= M7 at 10 bits). Normalizing
    // during mode-decision evaluation bumped one luma level per txb and
    // flipped MDS3 winners the evaluation should never have priced through
    // (plan 3.3s, photo_64_q20_p2_b8 (16,0): bits 172113 vs C 171180), so
    // this site is gated on `gate.enc_pass` — set only from
    // [`super::enc_pass::encode_pass_luma_sb`], which re-quantizes the
    // COMMITTED winner on the evolving recon canvas in C's per-SB order.
    if frame.noise_norm_strength > 0 && gate.enc_pass && plane_type == 0 && eob != 0 && tx_type != 9
    {
        crate::noise_norm::perform_noise_normalization(
            &qt.dequant,
            qm.map(|(_, iwt)| iwt),
            packed,
            qcoeff,
            dqcoeff,
            &mut eob,
            scan,
            c_tx,
            frame.noise_norm_strength,
        );
    }

    // ---- Reconstruction, gated on C's own predicate ----
    //
    // C: `if (ctx->mds_do_spatial_sse || (!is_inter && cand_bf->cand->
    // block_mi.tx_depth))` (product_coding_loop.c:4783-4784), with the chroma
    // twin at full_loop.c:2313 (`is_full_loop && ctx->mds_do_spatial_sse`) and
    // the single-TX luma site at :5727. The all-intra derivation pins
    // `spatial_sse_full_loop_level = 3` (SSSE_MDS3, enc_mode_config.c:10010),
    // so `mds_do_spatial_sse` is false at MDS1 (:7025) and MDS2 (:7047) and C
    // inverse-transforms NOTHING at those stages.
    //
    // `need_recon` is the caller's answer to "do I read `out.recon`", proven
    // per site at the three call sites that pass `false`. `|| spatial_dist` is
    // belt-and-braces, not redundancy: the spatial-SSE arm below reads `recon`,
    // so a future caller that mislabels `need_recon` still gets correct
    // distortion instead of an empty slice.
    let do_recon = need_recon || spatial_dist;
    // Empty, not zeroed, when skipped: a consumer that appears later gets an
    // index panic rather than a plausible black block.
    //
    // C's `ctx->recon_ptr[txt_itr]` slot (see [`TxOutBufs`]): grown, never
    // re-zeroed — every path below writes all `n` positions. `&mut []` when
    // skipped keeps the old `Vec::new()` contract (a consumer that reads it
    // gets an index panic, never a plausible black block), and `recon_len == 0`
    // carries that out to the caller.
    let recon: &mut [u8] = if do_recon {
        grown_out(&mut out.recon, n)?
    } else {
        &mut []
    };
    if !do_recon {
        // C's branch is simply not taken here.
    } else if eob > 0 {
        // `dq_full` re-lays the pw x ph quantised corner into a w-stride
        // buffer, because the inverse dispatch reads its input at the SAME
        // stride it writes its output at. When there is no 64-dim fold
        // (`pw == w && ph == h`, i.e. every TX up to 32x32) that buffer is a
        // byte-for-byte COPY of `dqcoeff` at the same stride, so the zero-fill
        // and the row copy are both dead: pass `dqcoeff` straight through.
        // Only the 64-dim shapes, where `dqcoeff` is packed at stride
        // `pw = 32` and the dispatch wants stride `w`, still need the re-lay —
        // and there the zero-fill is dead too: this branch exists only for
        // `w > 32 || h > 32`, which routes the dispatch through
        // `mod_input_64` (`inv_txfm.rs`), and that reads ONLY the top-left
        // `min(w,32) x min(h,32)` = `pw x ph` corner the copy below writes.
        // Nothing ever reads `dq_full` outside that corner (`dq_src`'s only
        // other consumer, the lossless WHT, exists only at w == h == 4, where
        // this branch cannot be taken), so the tail bytes are never observed.
        let dq_src: &[i32] = if pw == w && ph == h {
            &dqcoeff[..n]
        } else {
            let dq_full = TxScratch::grown(dq_full, n)?;
            for r in 0..ph {
                dq_full[r * w..r * w + pw].copy_from_slice(&dqcoeff[r * pw..(r + 1) * pw]);
            }
            &dq_full[..n]
        };
        if lossless_wht {
            // C `svt_aom_inv_transform_recon8bit` (inv_transforms.c:3141):
            // widens the 8-bit prediction into a u16 scratch, runs the highbd
            // inverse with bd 8 (`svt_av1_inv_txfm_add_c`, :3266), and narrows.
            // Its read and write buffers differ, so it forces `eob =
            // av1_get_max_eob(TX_4X4)` and `highbd_iwht4x4_add` (:2874) always
            // takes the 16-coefficient kernel — never the eob <= 1 shortcut.
            let mut pred16 = [0u16; 16];
            for r in 0..4 {
                for c in 0..4 {
                    pred16[r * 4 + c] = u16::from(pred[pred_off + r * pred_stride + c]);
                }
            }
            let mut out16 = [0u16; 16];
            svtav1_dsp::inv_txfm::highbd_iwht4x4_16_add(dq_src, &pred16, 4, &mut out16, 4, 8);
            for (d, &s) in recon.iter_mut().zip(out16.iter()) {
                *d = s as u8;
            }
        } else {
            // GROWN, NOT ZEROED — `inv_txfm2d_dispatch` writes all `w*h`
            // positions before `recon_add_clamp` reads them. The `memset`
            // the `zeroed` paid was dead on every non-skip call.
            let inv = TxScratch::grown(inv, n)?;
            let ok = svtav1_dsp::txfm_dispatch::inv_txfm2d_dispatch(
                dq_src,
                inv,
                w,
                TX_SIZE_FROM_C[c_tx],
                rs_tx_type,
            );
            debug_assert!(ok, "inv txfm {w}x{h} type {tx_type}");
            svtav1_dsp::residual::recon_add_clamp(&pred[pred_off..], pred_stride, inv, w, h, recon);
        }
    } else {
        for r in 0..h {
            let prow = pred_off + r * pred_stride;
            recon[r * w..(r + 1) * w].copy_from_slice(&pred[prow..prow + w]);
        }
    }

    let spatial_mode_decision = !frame.allintra && spatial_dist;
    let qmpsnr_search =
        qmpsnr_enabled && (!spatial_mode_decision || (w < 64 && h < 64 && !gate.qmpsnr_only_dct));
    let qmpsnr_dist = qmpsnr_search && (!spatial_mode_decision || eob > 0);
    let mut qmpsnr_buf;
    let qmpsnr_w = if qmpsnr_dist && tx_type < 9 {
        qmpsnr_buf = [0u8; 1024];
        crate::qm::qmpsnr_weights_into(
            usize::from(qt.qm_level),
            plane_type == 1,
            c_tx,
            &mut qmpsnr_buf,
        )
        .map(|len| &qmpsnr_buf[..len])
    } else {
        None
    };

    let (dist, dist_pred) = if spatial_dist && !qmpsnr_dist {
        spatial_dist_pair_u8(
            src,
            src_off,
            src_stride,
            pred,
            pred_off,
            pred_stride,
            recon,
            w,
            crop_w,
            crop_h,
            intra_dir,
            frame,
            qmpsnr_enabled && spatial_mode_decision,
        )
    } else {
        // Freq-domain: svt_aom_picture_full_distortion32_bits_single_facade's
        // kernel arm. Ratchet QM-PSNR switches `svt_use_qmpsnr` channels into
        // coefficient distortion (weighted when 2D, unweighted for IDTX/1D) and
        // bypasses the plain spatial-SSE base.
        freq_dist_pair(
            packed,
            dqcoeff,
            pw,
            ph,
            eob,
            qmpsnr_w,
            three_quad_energy,
            log_scale,
            tx_bias_tuple(intra_dir, w, h, frame.ac_bias_eff, frame.tx_bias),
        )
    };
    // Ratchet QM-PSNR keeps only the PSY part of the spatial-SSE arm: C
    // zeroes the plain spatial facade under qmpsnr, but still adds
    // `get_svt_psy_full_dist` for prediction and residual and carries both
    // `<<4` values into the frequency-domain metric.
    let (dist, dist_pred) = if qmpsnr_dist
        && spatial_dist
        && frame.ac_bias_eff > 0.0
        && frame.reference == crate::reference::SvtReference::Ratchet
    {
        (
            dist + (svtav1_dsp::ac_bias::psy_full_dist(
                src,
                src_off,
                src_stride,
                recon,
                0,
                w,
                crop_w,
                crop_h,
                frame.ac_bias_eff,
            ) << 4),
            dist_pred
                + (svtav1_dsp::ac_bias::psy_full_dist(
                    src,
                    src_off,
                    src_stride,
                    pred,
                    pred_off,
                    pred_stride,
                    crop_w,
                    crop_h,
                    frame.ac_bias_eff,
                ) << 4),
        )
    } else {
        (dist, dist_pred)
    };

    // ---- coefficient rate: C's `if / else if / else` tier, in C's order ----
    //
    // C never calls the real estimator when a closed form applies — the tiers
    // are literally an if/else-if/else and only the taken arm runs
    // (product_coding_loop.c:4914-4934, identically :5540-5564, :5883-5890).
    // The port used to compute `cost_coeffs_txb` FIRST and then throw it away
    // on the closed-form branches. Same numbers, in C's order.
    //
    // `coeff_rate_est_lvl == 2` (M7/M8 allintra, rate_est_level 4): the LUMA
    // coeff RATE used in the RD compare is the fast per-txb approximation, not
    // the real entropy cost — `th = (txw*txh)>>6`, `eob < th ? 6000+eob*1000 :
    // real`. C applies it identically in every luma tx path (tx_type_search
    // product_coding_loop.c:4976, perform_dct_dct_tx :5619, the multi-txb loop
    // :5951), all reached from the shared `full_loop_core`, so it prices BOTH
    // the MDS1 NIC pruning and the MDS3 mode/tx-type decision. Chroma keeps the
    // real cost here; its own eob-approximation (`skip_chroma_rate_est`,
    // full_loop.c:1922) is applied by the caller. Level 1 (M6) keeps the real
    // cost. `eob==0` folds into `eob < th` (th >= 1 for every >= 8x8 TX) ->
    // 6000, matching C's tx_type_search / coeff-shaving eob==0 luma price.
    //
    // `RateMode::Lvl0Closed` is level 0 (eff-M9) on the
    // `perform_tx_partitioning` path: the depth loop applied this same formula
    // to `tx_unit`'s output and dropped the exact rate entirely. Producing it
    // here is the identical arithmetic on the identical inputs (`eob`, `w*h`),
    // so the depth loop's own expression — left untouched — still computes the
    // same number it always did.
    //
    // `coeff_rate_est_lvl == 0` (eff-M9+ allintra; the video arm's
    // rate_est_level is a flat 1 so level 0 is stills-only): C prices BOTH
    // planes by closed form and never runs the estimator. LUMA splits by
    // which `full_loop_core` path the caller is on: `perform_dct_dct_tx`
    // (sq <= 64 && start == end == 0 && only_dct — `only_dct` holds at
    // every level-0 preset because txt is off) is
    // `eob < th ? 6000+eob*1000 : 6000+eob*400` (product_coding_loop.c:5883),
    // while `perform_tx_partitioning`/`tx_type_search` is
    // `eob < th ? 6000+eob*1000 : 3000+eob*100` (:4914). `RateMode::Exact`
    // on luma at level 0 is only ever selected on the end_tx_depth == 0
    // arm, so `w,h <= 64` (a block whose depth-0 txb covers it whole)
    // distinguishes the two. CHROMA is `skip_chroma_rate_est`
    // (full_loop.c:1787-1815), which writes the per-plane approximation
    // into `*cb/cr_coeff_bits` directly and returns "skip" for the whole
    // level-0 arm: `eob == 0 -> 0` (NOT the skip-txb rate — the port's
    // `cost_skip_txb` call here was dead: the value is re-derived by the
    // `skip_chroma_rate_est` replication in `mds3`), `eob < th ->
    // 3000+500e`, else `1500+50e`, th = (txw_uv*txh_uv)>>6 = (w*h)>>6.
    // Level >= 2 chroma stays exact because the `cr_eob >= th` leak arm of
    // the replication consumes the RAW estimator value.
    let closed_lvl2 =
        plane_type == 0 && frame.cfg.coeff_rate_est_lvl == 2 && (eob as usize) < ((w * h) >> 6);
    let bits = match rate_mode {
        RateMode::Lvl0Closed => {
            let th = (w * h) >> 6;
            if (eob as usize) < th {
                6000 + eob as i32 * 1000
            } else {
                3000 + eob as i32 * 100
            }
        }
        RateMode::LightPd1(lvl) => {
            // `th` is over the 32-CAPPED transform dims (C's `txbwidth` /
            // `txbheight` = `tx_depth_to_tx_size[0][bsize]`), which `pw`/`ph`
            // already carry — NOT the block dims (`w*h` would read 64 for a
            // 64x64 where C's txb is 32x32).
            let th = (pw * ph) >> 6;
            if (lvl >= 2 || lvl == 0) && (eob as usize) < th {
                6000 + eob as i32 * 1000
            } else if lvl == 0 {
                6000 + eob as i32 * 400
            } else if eob > 0 {
                cost_coeffs_txb(
                    qcoeff,
                    eob,
                    c_tx,
                    tx_type,
                    plane_type,
                    txb_skip_ctx,
                    dc_sign_ctx,
                    intra_dir,
                    rates,
                )
            } else {
                // C `svt_aom_txb_estimate_coeff_bits` gates the real
                // estimator on `if (y_eob)` and prices an empty TXB with
                // `av1_cost_skip_txb` (rd_cost.c:1243-1263). Level 1's
                // arm reaches here with `eob == 0` — the crash the
                // completion scan saw at 152x152/168x168 p13 was this
                // call missing that guard.
                cost_skip_txb(c_tx, plane_type, txb_skip_ctx, rates)
            }
        }
        RateMode::Exact => {
            let th = (w * h) >> 6;
            let lvl = frame.cfg.coeff_rate_est_lvl;
            if closed_lvl2 {
                6000 + eob as i32 * 1000
            } else if plane_type == 1 && lvl == 0 {
                // `skip_chroma_rate_est`'s level-0 arm (full_loop.c:1798):
                // the per-plane approximation replaces the estimator
                // entirely at level 0.
                if eob == 0 {
                    0
                } else if (eob as usize) < th {
                    3000 + eob as i32 * 500
                } else {
                    1500 + eob as i32 * 50
                }
            } else if plane_type == 0 && lvl == 0 {
                // Level-0 luma closed forms (see the block comment above);
                // `Exact` at level 0 is only selected on the
                // end_tx_depth == 0 arm, so `w,h <= 64` selects
                // `perform_dct_dct_tx`'s `6000+eob*400` second arm and the
                // multi-txb / over-64 cases take `tx_type_search`'s
                // `3000+eob*100`.
                if (eob as usize) < th {
                    6000 + eob as i32 * 1000
                } else if w <= 64 && h <= 64 {
                    6000 + eob as i32 * 400
                } else {
                    3000 + eob as i32 * 100
                }
            } else if eob > 0 {
                cost_coeffs_txb(
                    qcoeff,
                    eob,
                    c_tx,
                    tx_type,
                    plane_type,
                    txb_skip_ctx,
                    dc_sign_ctx,
                    intra_dir,
                    rates,
                )
            } else {
                cost_skip_txb(c_tx, plane_type, txb_skip_ctx, rates)
            }
        }
    };
    // C `perform_dct_dct_tx_light_pd1` (product_coding_loop.c:5731-5735):
    // `*y_coeff_bits = svt_psy_adjust_rate_light(recon_coeff, *y_coeff_bits,
    // bwidth, bheight, effective_ac_bias)` — the fork's ac-bias subtracts
    // the block's AC energy × eff from the estimated rate (floor 1). LUMA
    // light-PD1 only: the Exact and Lvl0Closed paths' C twins carry no
    // adjust, and the light chroma lane has its own unadjusted estimate.
    let bits = if matches!(rate_mode, RateMode::LightPd1(_))
        && plane_type == 0
        && frame.ac_bias_eff > 0.0
        && frame.reference == crate::reference::SvtReference::Ratchet
    {
        svtav1_dsp::ac_bias::psy_adjust_rate_light(
            &dqcoeff[..pw * ph],
            bits as u64,
            pw,
            ph,
            frame.ac_bias_eff,
        ) as i32
    } else {
        bits
    };
    // C's own form (`svt_av1_compute_cul_level`: `scan[0..eob]`, early exit)
    // when eob is a small part of the block; the raster sum otherwise. Every
    // position past eob is zero, so both give the same value.
    let cul = if (eob as usize) * 8 <= qcoeff.len() {
        compute_cul_level_scan(qcoeff, scan, eob)
    } else {
        compute_cul_level(qcoeff)
    };

    Ok(Some(TxUnitMeta {
        eob,
        q_len: pw * ph,
        recon_len: recon.len(),
        dist,
        dist_pred,
        bits,
        cul,
    }))
}
