//! One full-loop chroma evaluation of a candidate's chroma prediction.
//!
//! C `svt_aom_full_loop_uv` (full_loop.c:2161), reached from two places with
//! identical settings: `search_best_mds3_uv_mode`'s full loop and MDS3's own
//! chroma pass. Three arms, because the PREDICTION differs while everything
//! after it does not -- an intra `(uv_mode, uv_delta)` pair at 8 bits, the
//! same at 10, and the IntraBC DV copy at 10 (an IBC candidate's chroma is a
//! block copy, not an intra mode, so scoring it through the intra arm would
//! score it against a prediction it does not use).
//!
//! These were three closures in `evaluate_leaf`, defined near the top and
//! called from candidate injection, the independent-uv search and MDS3 --
//! i.e. they spanned the whole 5,000-line body and pinned every one of their
//! ~14 captured locals into that scope. [`ChromaCtx`] names that capture set
//! instead: it is the per-leaf chroma geometry and quantiser state, derived
//! once and unchanged for the leaf's lifetime.

use super::*;

/// The per-leaf chroma constants every `eval_*` call reads.
///
/// Candidate-INDEPENDENT by construction: the chroma pair geometry comes from
/// the block's `ROUND_UV` origin and the neighbour txb contexts are read once
/// before the search (the neighbouring bytes cannot change during this block's
/// own evaluation). That is what makes a shared context correct here rather
/// than a per-candidate recompute.
pub(super) struct ChromaCtx {
    /// Chroma pair dims (C `blk_geom` `bsize_uv`).
    pub(super) cw: usize,
    pub(super) chh: usize,
    /// Equal horizontal/vertical chroma subsampling shift for the supported
    /// 4:2:0/4:4:4 surfaces (1 or 0).
    pub(super) ss: usize,
    /// Chroma-plane origin of the pair (C `ROUND_UV(luma) >> 1`).
    pub(super) ccx: usize,
    pub(super) ccy: usize,
    /// Prediction geometry for the chroma unit (availability tables +
    /// frame-edge clamps), anchored at the PAIR for sub-8 chroma-ref blocks.
    pub(super) uv_geom: UnitGeom,
    /// C `get_filt_type` for the chroma plane -- the above/left coded modes'
    /// smoothness, which selects the edge filter strength.
    pub(super) filt_type_uv: i32,
    /// Spatial-distortion crop: the part of the chroma txb inside the ALIGNED
    /// frame (C `cropped_tx_width_uv`/`_height_uv`, full_loop.c:2228). The
    /// identity on any block that does not straddle the aligned extent.
    pub(super) uv_crop: (usize, usize),
    /// Cb/Cr txb-skip and dc-sign contexts (C `svt_aom_get_txb_ctx`). Zero
    /// unless the config prices real coefficient contexts.
    pub(super) cb_tsc: usize,
    pub(super) cb_dsc: usize,
    pub(super) cr_tsc: usize,
    pub(super) cr_dsc: usize,
    /// `ctx->rdoq_ctrls` for this leaf's lane — `frame.rdoq` on the regular
    /// lane, the per-SB bypass-cleared `LightPd1Signals::rdoq` on the light
    /// lane (selected by the caller at construction).
    pub(super) rdoq: RdoqCtrls,
    /// Per-plane 8-bit quantiser tables (equal to the luma table when the
    /// frame header carries no chroma qindex delta).
    pub(super) qt_u: QuantTable,
    pub(super) qt_v: QuantTable,
}

/// C's chroma RD args, shared by all three arms: MDS3 chroma scores the
/// SPATIAL SSE, and the crop applies only to that arm.
fn rd_args(cx: &ChromaCtx, frame: &FunnelFrame, plane_dir: usize) -> TxRdArgs {
    TxRdArgs {
        spatial_dist: true, // MDS3 chroma is the spatial SSE (<<4)
        intra_dir: plane_dir,
        coeff_rate_est_lvl: frame.cfg.coeff_rate_est_lvl,
        tx_bias: frame.tx_bias,
        ac_bias_eff: if frame.reference == crate::reference::SvtReference::Ratchet {
            frame.ac_bias_eff
        } else {
            0.0
        },
        crop: cx.uv_crop,
    }
}

/// C `svt_aom_full_loop_uv`'s per-`txb_itr` spatial crop. The origin is the
/// transform's own plane-space origin (`blk_org + txb_origin`, shifted into
/// chroma samples), not the whole chroma block's origin: at 4:4:4 a 64x64
/// block is four independent 32x32 transforms, and the whole-block crop is
/// oversized for every one of them.
#[allow(clippy::too_many_arguments)]
pub(super) fn uv_txb_crop(
    frame_w: usize,
    frame_h: usize,
    ss: usize,
    x: usize,
    y: usize,
    txw: usize,
    txh: usize,
) -> (usize, usize) {
    let fd = crate::frame_geom::FrameDims {
        true_w: frame_w,
        true_h: frame_h,
        aligned_w: frame_w,
        aligned_h: frame_h,
        ss_x: ss,
        ss_y: ss,
    };
    crate::frame_geom::cropped_tx_dims_uv(&fd, x, y, txw, txh)
}

/// Coefficient-neighbor context for one independent chroma TXB. External
/// edges come from the frame entropy arrays; internal edges are the cul bytes
/// of the already-coded TXBs inside this same chroma plane block (C's local
/// `cul` update across the `txb_itr` loop).
#[allow(clippy::too_many_arguments)]
fn uv_txb_ctx(
    fx: &FunnelCtx<'_>,
    uv: usize,
    x: usize,
    y: usize,
    ox: usize,
    oy: usize,
    txw: usize,
    txh: usize,
    txb: usize,
    cols: usize,
    culs: &[u8; 4],
    larger: bool,
) -> (usize, usize) {
    let mut above_buf = [0u8; 16];
    let above: &[u8] = if oy == 0 {
        fx.ectx.coeff_neighbors_uv(uv, x, y, txw, 4).0
    } else {
        let n = txw / 4;
        above_buf[..n].fill(culs[txb - cols]);
        &above_buf[..n]
    };
    let mut left_buf = [0u8; 16];
    let left: &[u8] = if ox == 0 {
        fx.ectx.coeff_neighbors_uv(uv, x, y, 4, txh).1
    } else {
        let n = txh / 4;
        left_buf[..n].fill(culs[txb - 1]);
        &left_buf[..n]
    };
    cc::get_txb_ctx(1, above, left, true, larger)
}

#[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
struct WorkerCleanupGuard(Option<alloc::sync::Arc<crate::leaf_funnel::TestAllocFault>>);

#[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
impl Drop for WorkerCleanupGuard {
    fn drop(&mut self) {
        if let Some(fault) = self.0.take() {
            let discarded = crate::vecpool::take_test_pool_return_discarded();
            fault
                .worker_discards
                .store(discarded, core::sync::atomic::Ordering::Release);
        }
    }
}

#[cfg(all(test, feature = "fallible-alloc"))]
fn take_test_multi_uv_alloc_fault(
    frame: &FunnelFrame,
    area: usize,
    gate: &mut TxGate,
    #[cfg(feature = "std")] cleanup_guard: Option<&mut WorkerCleanupGuard>,
) -> (usize, usize) {
    use core::sync::atomic::Ordering;
    let Some(slot) = frame.test_fail_multi_uv_alloc.as_ref() else {
        return (area, area);
    };
    if slot
        .mode
        .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        return (usize::MAX, area);
    }
    if slot
        .mode
        .compare_exchange(2, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        gate.fail_alloc = true;
        return (area, area);
    }
    if slot
        .mode
        .compare_exchange(3, 0, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        return (area, usize::MAX);
    }
    #[cfg(feature = "std")]
    if let Some(guard) = cleanup_guard {
        if slot
            .mode
            .compare_exchange(6, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            crate::vecpool::clear_current_thread_pools();
            crate::vecpool::arm_test_fail_pool_return_reserve(16);
            guard.0 = Some(alloc::sync::Arc::clone(slot));
            return (area, usize::MAX);
        }
        if slot
            .mode
            .compare_exchange(7, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            crate::vecpool::clear_current_thread_pools();
            crate::vecpool::arm_test_fail_pool_return_reserve(16);
            guard.0 = Some(alloc::sync::Arc::clone(slot));
            gate.fail_alloc = true;
            return (area, area);
        }
    }
    #[cfg(not(feature = "std"))]
    let _ = ();
    (area, area)
}

/// Multi-TXB 4:4:4 arm of [`eval_uv`]. C re-predicts every independent
/// chroma TXB (`svt_av1_intra_prediction_uv_txb`) against a candidate-local
/// recon that already contains the preceding TXBs, then accumulates rate and
/// spatial distortion across the `txb_itr` loop.
fn eval_uv_multi(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    uv: u8,
    uv_delta: i8,
    #[cfg_attr(not(all(test, feature = "fallible-alloc")), allow(unused_mut))] mut gate: TxGate,
) -> crate::EncodeResult<(TxUnitOut, TxUnitOut)> {
    let (frame, rates) = (fx.frame(), fx.rates);
    let (cw, chh, ccx, ccy) = (cx.cw, cx.chh, cx.ccx, cx.ccy);
    let count = uv_tx_count(cw, chh);
    let cols = cw / max_uv_tx_dims(cw, chh).0;
    let larger = count > 1;
    let area = cw * chh;
    #[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
    let mut _cleanup_guard = WorkerCleanupGuard(None);
    #[cfg(all(test, feature = "fallible-alloc"))]
    let (u_recon_len, v_recon_len) = take_test_multi_uv_alloc_fault(
        frame,
        area,
        &mut gate,
        #[cfg(feature = "std")]
        Some(&mut _cleanup_guard),
    );
    #[cfg(not(all(test, feature = "fallible-alloc")))]
    let (u_recon_len, v_recon_len) = (area, area);
    let mut u_recon = crate::vecpool::PoolVec::<u8>::try_zeroed(u_recon_len)?;
    let mut v_recon = crate::vecpool::PoolVec::<u8>::try_zeroed(v_recon_len)?;
    let mut u_qcoeff = crate::vecpool::PoolVec::<i32>::try_pooled(area)?;
    let mut v_qcoeff = crate::vecpool::PoolVec::<i32>::try_pooled(area)?;
    let (mut u_eobmask, mut u_dist, mut u_dist_pred, mut u_bits, mut u_cul) =
        (0u16, 0u64, 0u64, 0i32, 0u8);
    let (mut v_eobmask, mut v_dist, mut v_dist_pred, mut v_bits, mut v_cul) =
        (0u16, 0u64, 0u64, 0i32, 0u8);
    let mut u_culs = [0u8; 4];
    let mut v_culs = [0u8; 4];
    for txb in 0..count {
        let (ox, oy, txw, txh) = uv_txb_origin(cw, chh, txb);
        debug_assert!(txw * txh <= 32 * 32);
        let (x, y) = (ccx + ox, ccy + oy);
        let tt = uv_tx_type(uv, txw, txh);
        let crop = uv_txb_crop(
            cx.uv_geom.frame_w,
            cx.uv_geom.frame_h,
            cx.ss,
            x,
            y,
            txw,
            txh,
        );
        let (ubc, udc) = uv_txb_ctx(fx, 0, x, y, ox, oy, txw, txh, txb, cols, &u_culs, larger);
        let (vbc, vdc) = uv_txb_ctx(fx, 1, x, y, ox, oy, txw, txh, txb, cols, &v_culs, larger);

        let mut u_pred = [0u8; 32 * 32];
        let u_pred = &mut u_pred[..txw * txh];
        predict_unit_overlay(
            fx.u_recon,
            fx.c_stride,
            ccx,
            ccy,
            &u_recon,
            cw,
            chh,
            ox,
            oy,
            txw,
            txh,
            uv,
            uv_delta,
            FI_NONE,
            &cx.uv_geom,
            frame.cfg.edge_filter,
            cx.filt_type_uv,
            u_pred,
        );
        let u_out = try_tx_unit_gated(
            fx.u_src,
            fx.c_stride,
            y * fx.c_stride + x,
            u_pred,
            txw,
            0,
            txw,
            txh,
            tt,
            1,
            ubc,
            udc,
            0,
            &cx.qt_u,
            frame,
            rates,
            cx.rdoq,
            true,
            crop,
            true,
            RateMode::Exact,
            gate,
        )?;
        if u_out.eob != 0 {
            u_eobmask |= 1u16 << txb;
        }
        u_dist += u_out.dist;
        u_dist_pred += u_out.dist_pred;
        u_bits += u_out.bits;
        u_cul = u_out.cul;
        u_culs[txb] = u_out.cul;
        u_qcoeff.extend_from_slice(&u_out.qcoeff);
        for r in 0..txh {
            let dst = (oy + r) * cw + ox;
            let src = r * txw;
            u_recon[dst..dst + txw].copy_from_slice(&u_out.recon[src..src + txw]);
        }

        let mut v_pred = [0u8; 32 * 32];
        let v_pred = &mut v_pred[..txw * txh];
        predict_unit_overlay(
            fx.v_recon,
            fx.c_stride,
            ccx,
            ccy,
            &v_recon,
            cw,
            chh,
            ox,
            oy,
            txw,
            txh,
            uv,
            uv_delta,
            FI_NONE,
            &cx.uv_geom,
            frame.cfg.edge_filter,
            cx.filt_type_uv,
            v_pred,
        );
        let v_out = try_tx_unit_gated(
            fx.v_src,
            fx.c_stride,
            y * fx.c_stride + x,
            v_pred,
            txw,
            0,
            txw,
            txh,
            tt,
            1,
            vbc,
            vdc,
            0,
            &cx.qt_v,
            frame,
            rates,
            cx.rdoq,
            true,
            crop,
            true,
            RateMode::Exact,
            gate,
        )?;
        if v_out.eob != 0 {
            v_eobmask |= 1u16 << txb;
        }
        v_dist += v_out.dist;
        v_dist_pred += v_out.dist_pred;
        v_bits += v_out.bits;
        v_cul = v_out.cul;
        v_culs[txb] = v_out.cul;
        v_qcoeff.extend_from_slice(&v_out.qcoeff);
        for r in 0..txh {
            let dst = (oy + r) * cw + ox;
            let src = r * txw;
            v_recon[dst..dst + txw].copy_from_slice(&v_out.recon[src..src + txw]);
        }
    }
    Ok((
        TxUnitOut {
            eob: u_eobmask,
            qcoeff: u_qcoeff,
            recon: u_recon,
            dist: u_dist,
            dist_pred: u_dist_pred,
            bits: u_bits,
            cul: u_cul,
            txb_culs: u_culs,
        },
        TxUnitOut {
            eob: v_eobmask,
            qcoeff: v_qcoeff,
            recon: v_recon,
            dist: v_dist,
            dist_pred: v_dist_pred,
            bits: v_bits,
            cul: v_cul,
            txb_culs: v_culs,
        },
    ))
}

/// The 8-bit arm: predict a `(uv_mode, uv_delta)` pair and run both chroma
/// planes through the transform pipeline. `gate` carries the chroma N4
/// (`full_loop.c:2240-2252`) — `TxGate::default()` on callers that have no
/// tx-shortcut state (the ind-uv search and CfL alternative paths).
pub(super) fn eval_uv(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    uv: u8,
    uv_delta: i8,
    gate: TxGate,
) -> crate::EncodeResult<(TxUnitOut, TxUnitOut)> {
    let (frame, rates) = (fx.frame(), fx.rates);
    let (cw, chh, ccx, ccy) = (cx.cw, cx.chh, cx.ccx, cx.ccy);
    if cx.ss == 0 && uv_tx_count(cw, chh) > 1 {
        return eval_uv_multi(cx, fx, uv, uv_delta, gate);
    }
    // Pooled: `eval_uv` runs per UV candidate per leaf, 548,918 allocating
    // calls on the canonical alloc cell.
    let mut u_pred = crate::vecpool::try_dirty_pool::<u8>(cw * chh)?;
    let mut v_pred = crate::vecpool::try_dirty_pool::<u8>(cw * chh)?;
    predict_unit(
        fx.u_recon,
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        uv,
        uv_delta,
        FI_NONE,
        &cx.uv_geom,
        frame.cfg.edge_filter,
        cx.filt_type_uv,
        &mut None,
        &mut u_pred,
    );
    predict_unit(
        fx.v_recon,
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        uv,
        uv_delta,
        FI_NONE,
        &cx.uv_geom,
        frame.cfg.edge_filter,
        cx.filt_type_uv,
        &mut None,
        &mut v_pred,
    );
    let tt = uv_tx_type(uv, cw, chh);
    let u_out = try_tx_unit_gated(
        fx.u_src,
        fx.c_stride,
        ccy * fx.c_stride + ccx,
        &u_pred,
        cw,
        0,
        cw,
        chh,
        tt,
        1,
        cx.cb_tsc,
        cx.cb_dsc,
        0,
        &cx.qt_u,
        frame,
        rates,
        cx.rdoq,
        true,
        cx.uv_crop,
        true,
        RateMode::Exact,
        gate,
    )?;
    let v_out = try_tx_unit_gated(
        fx.v_src,
        fx.c_stride,
        ccy * fx.c_stride + ccx,
        &v_pred,
        cw,
        0,
        cw,
        chh,
        tt,
        1,
        cx.cr_tsc,
        cx.cr_dsc,
        0,
        &cx.qt_v,
        frame,
        rates,
        cx.rdoq,
        true,
        cx.uv_crop,
        true,
        RateMode::Exact,
        gate,
    )?;
    Ok((u_out, v_out))
}

/// Multi-TXB 4:4:4 arm of [`eval_uv_hbd`] — the 10-bit twin of
/// [`eval_uv_multi`]: re-predict every independent chroma TXB via bounded
/// block-local overlay against the preceding TXBs, with per-TXB coefficient
/// contexts matching the 8-bit arm.
fn eval_uv_multi_hbd(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    b: &Bd10Rd,
    uv: u8,
    uv_delta: i8,
    #[cfg_attr(not(all(test, feature = "fallible-alloc")), allow(unused_mut))] mut gate: TxGate,
) -> crate::EncodeResult<(TxUnitOutHbd, TxUnitOutHbd)> {
    let frame = fx.frame();
    let (cw, chh, ccx, ccy) = (cx.cw, cx.chh, cx.ccx, cx.ccy);
    let count = uv_tx_count(cw, chh);
    let cols = cw / max_uv_tx_dims(cw, chh).0;
    let larger = count > 1;
    let u_frame = fx.u_recon10.as_deref().unwrap();
    let v_frame = fx.v_recon10.as_deref().unwrap();
    let area = cw * chh;
    #[cfg(all(test, feature = "fallible-alloc"))]
    let (u_recon_len, v_recon_len) = take_test_multi_uv_alloc_fault(
        frame,
        area,
        &mut gate,
        #[cfg(feature = "std")]
        None,
    );
    #[cfg(not(all(test, feature = "fallible-alloc")))]
    let (u_recon_len, v_recon_len) = (area, area);
    let mut u_recon = crate::vecpool::try_zeroed_vec::<u16>(u_recon_len)?;
    let mut v_recon = crate::vecpool::try_zeroed_vec::<u16>(v_recon_len)?;
    let mut u_qcoeff = svtav1_types::try_with_capacity![area]?;
    let mut v_qcoeff = svtav1_types::try_with_capacity![area]?;
    let (mut u_eobmask, mut u_dist, mut u_dist_pred, mut u_bits, mut u_cul) =
        (0u16, 0u64, 0u64, 0i32, 0u8);
    let (mut v_eobmask, mut v_dist, mut v_dist_pred, mut v_bits, mut v_cul) =
        (0u16, 0u64, 0u64, 0i32, 0u8);
    let mut u_culs = [0u8; 4];
    let mut v_culs = [0u8; 4];
    for txb in 0..count {
        let (ox, oy, txw, txh) = uv_txb_origin(cw, chh, txb);
        debug_assert!(txw * txh <= 32 * 32);
        let (x, y) = (ccx + ox, ccy + oy);
        let tt = uv_tx_type(uv, txw, txh);
        let crop = uv_txb_crop(
            cx.uv_geom.frame_w,
            cx.uv_geom.frame_h,
            cx.ss,
            x,
            y,
            txw,
            txh,
        );
        let mut rd = rd_args(cx, frame, 0);
        rd.crop = crop;
        let (ubc, udc) = uv_txb_ctx(fx, 0, x, y, ox, oy, txw, txh, txb, cols, &u_culs, larger);
        let (vbc, vdc) = uv_txb_ctx(fx, 1, x, y, ox, oy, txw, txh, txb, cols, &v_culs, larger);
        let mut u_pred = [0u16; 32 * 32];
        let u_pred = &mut u_pred[..txw * txh];
        predict_unit_overlay_hbd(
            u_frame,
            fx.c_stride,
            ccx,
            ccy,
            &u_recon,
            cw,
            chh,
            ox,
            oy,
            txw,
            txh,
            uv,
            uv_delta,
            FI_NONE,
            &cx.uv_geom,
            frame.cfg.edge_filter,
            cx.filt_type_uv,
            u_pred,
            b.bd,
        );
        let u_out = try_tx_unit_hbd_gated(
            frame.coded_lossless,
            &b.u_src10,
            cw,
            oy * cw + ox,
            u_pred,
            txw,
            0,
            txw,
            txh,
            tt,
            1,
            ubc,
            udc,
            &b.qt_u,
            frame.rdoq_level,
            b.lambda,
            frame.sharpness,
            frame.sharp_tx_active,
            frame.rdoq_allintra_rd_mult,
            false,
            fx.rates,
            cx.rdoq.enabled,
            b.bd,
            b.qt_u.qm_level,
            Some(&rd),
            gate,
        )?;
        if u_out.eob != 0 {
            u_eobmask |= 1u16 << txb;
        }
        u_dist += u_out.dist;
        u_dist_pred += u_out.dist_pred;
        u_bits += u_out.bits;
        u_cul = u_out.cul;
        u_culs[txb] = u_out.cul;
        u_qcoeff.extend_from_slice(&u_out.qcoeff);
        for r in 0..txh {
            let dst = (oy + r) * cw + ox;
            let src = r * txw;
            u_recon[dst..dst + txw].copy_from_slice(&u_out.recon[src..src + txw]);
        }

        let mut v_pred = [0u16; 32 * 32];
        let v_pred = &mut v_pred[..txw * txh];
        predict_unit_overlay_hbd(
            v_frame,
            fx.c_stride,
            ccx,
            ccy,
            &v_recon,
            cw,
            chh,
            ox,
            oy,
            txw,
            txh,
            uv,
            uv_delta,
            FI_NONE,
            &cx.uv_geom,
            frame.cfg.edge_filter,
            cx.filt_type_uv,
            v_pred,
            b.bd,
        );
        let v_out = try_tx_unit_hbd_gated(
            frame.coded_lossless,
            &b.v_src10,
            cw,
            oy * cw + ox,
            v_pred,
            txw,
            0,
            txw,
            txh,
            tt,
            1,
            vbc,
            vdc,
            &b.qt_v,
            frame.rdoq_level,
            b.lambda,
            frame.sharpness,
            frame.sharp_tx_active,
            frame.rdoq_allintra_rd_mult,
            false,
            fx.rates,
            cx.rdoq.enabled,
            b.bd,
            b.qt_v.qm_level,
            Some(&rd),
            gate,
        )?;
        if v_out.eob != 0 {
            v_eobmask |= 1u16 << txb;
        }
        v_dist += v_out.dist;
        v_dist_pred += v_out.dist_pred;
        v_bits += v_out.bits;
        v_cul = v_out.cul;
        v_culs[txb] = v_out.cul;
        v_qcoeff.extend_from_slice(&v_out.qcoeff);
        for r in 0..txh {
            let dst = (oy + r) * cw + ox;
            let src = r * txw;
            v_recon[dst..dst + txw].copy_from_slice(&v_out.recon[src..src + txw]);
        }
    }
    Ok((
        TxUnitOutHbd {
            eob: u_eobmask,
            qcoeff: u_qcoeff,
            recon: u_recon,
            cul: u_cul,
            dist: u_dist,
            dist_pred: u_dist_pred,
            bits: u_bits,
            pre_trellis_eob: 0,
            light_rdoq: false,
            rdoq_rdmult: 0,
            txb_culs: u_culs,
        },
        TxUnitOutHbd {
            eob: v_eobmask,
            qcoeff: v_qcoeff,
            recon: v_recon,
            cul: v_cul,
            dist: v_dist,
            dist_pred: v_dist_pred,
            bits: v_bits,
            pre_trellis_eob: 0,
            light_rdoq: false,
            rdoq_rdmult: 0,
            txb_culs: v_culs,
        },
    ))
}

/// The 10-bit twin of [`eval_uv`].
///
/// C reaches the same facades at both depths -- the spatial chroma distortion
/// is `svt_full_distortion_kernel16_bits` at `hbd_md != 0` (pic_operators.c:257)
/// -- so only the pixel type, the quantiser table and the lambda move. This
/// matters because the MDS3 block cost is JOINT (luma + chroma): with the luma
/// terms at 10 bits and chroma left at 8, chroma would be ~16x under-weighted
/// and every uv-follows-luma mode flip would be decided on luma alone.
pub(super) fn eval_uv_hbd(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    b: &Bd10Rd,
    uv: u8,
    uv_delta: i8,
    gate: TxGate,
) -> crate::EncodeResult<(TxUnitOutHbd, TxUnitOutHbd)> {
    let frame = fx.frame();
    let (cw, chh, ccx, ccy) = (cx.cw, cx.chh, cx.ccx, cx.ccy);
    if cx.ss == 0 && uv_tx_count(cw, chh) > 1 {
        return eval_uv_multi_hbd(cx, fx, b, uv, uv_delta, gate);
    }
    let mut u_pred = crate::vecpool::try_dirty_pool::<u16>(cw * chh)?;
    let mut v_pred = crate::vecpool::try_dirty_pool::<u16>(cw * chh)?;
    predict_unit_hbd(
        fx.u_recon10.as_deref().unwrap(),
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        uv,
        uv_delta,
        FI_NONE,
        &cx.uv_geom,
        frame.cfg.edge_filter,
        cx.filt_type_uv,
        &mut u_pred,
        b.bd,
    );
    predict_unit_hbd(
        fx.v_recon10.as_deref().unwrap(),
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        uv,
        uv_delta,
        FI_NONE,
        &cx.uv_geom,
        frame.cfg.edge_filter,
        cx.filt_type_uv,
        &mut v_pred,
        b.bd,
    );
    let tt = uv_tx_type(uv, cw, chh);
    tx_pair_hbd(cx, fx, b, &u_pred, &v_pred, tt, gate, false)
}

/// The IntraBC twin of [`eval_uv_hbd`]: an IBC candidate's chroma is the DV
/// copy / half-pel bilinear from the chroma recon (NOT an intra uv mode), so
/// the bd10 arm cannot reuse [`eval_uv_hbd`] -- that would score the candidate
/// against a prediction it does not use. The tx type is the INTER rule the u8
/// arm already applies (the luma winner's txb-0 type when the chroma ext set
/// allows it, else DCT; `tx_type_search`, product_coding_loop.c:5087-5096),
/// which is why the caller passes it in.
pub(super) fn eval_uv_ibc_hbd(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    b: &Bd10Rd,
    dv: svtav1_types::motion::Mv,
    tt: usize,
    gate: TxGate,
) -> crate::EncodeResult<(TxUnitOutHbd, TxUnitOutHbd)> {
    let (cw, chh, ccx, ccy) = (cx.cw, cx.chh, cx.ccx, cx.ccy);
    let mut u_pred = crate::vecpool::try_dirty_pool::<u16>(cw * chh)?;
    let mut v_pred = crate::vecpool::try_dirty_pool::<u16>(cw * chh)?;
    let frame_ch = fx.frame().frame_h_px / 2;
    crate::intrabc_pred::predict_intrabc_chroma(
        fx.u_recon10.as_deref().unwrap(),
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        fx.c_stride,
        frame_ch,
        dv,
        &mut u_pred,
    );
    crate::intrabc_pred::predict_intrabc_chroma(
        fx.v_recon10.as_deref().unwrap(),
        fx.c_stride,
        ccx,
        ccy,
        cw,
        chh,
        fx.c_stride,
        frame_ch,
        dv,
        &mut v_pred,
    );
    // IntraBC is intra on the PLANE_RD_MULT axis (C's `pred_mode >=
    // NEARESTMV` sees the IBC block's DC_PRED mode).
    tx_pair_hbd(cx, fx, b, &u_pred, &v_pred, tt, gate, false)
}

/// The bd10 chroma full loop's INTER arm.
///
/// It is deliberately NOT a prediction: like the 8-bit inter chroma arm in
/// `mds3`, the motion-compensated chroma was produced with the luma in ONE
/// `av1_inter_prediction_light_pd1_hbd` call at injection, because C's chroma
/// arm reuses the LUMA block's `compute_subpel_params` result at a halved
/// origin. Predicting it here would be different arithmetic, not a refactor —
/// which is exactly why this takes the carried pair rather than an MV.
///
/// The tx type is the caller's, and it is the INTER rule (`tx_type_search`,
/// product_coding_loop.c:5087) — the same one the IntraBC arm uses.
pub(super) fn eval_uv_inter_hbd(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    b: &Bd10Rd,
    u_pred10: &[u16],
    v_pred10: &[u16],
    tt: usize,
    gate: TxGate,
) -> crate::EncodeResult<(TxUnitOutHbd, TxUnitOutHbd)> {
    tx_pair_hbd(cx, fx, b, u_pred10, v_pred10, tt, gate, true)
}

/// The shared 10-bit tail of both hbd arms: given a Cb/Cr prediction pair and
/// a tx type, run each plane through the 10-bit transform pipeline. The two
/// arms differ ONLY in how `u_pred`/`v_pred` were produced.
fn tx_pair_hbd(
    cx: &ChromaCtx,
    fx: &FunnelCtx<'_>,
    b: &Bd10Rd,
    u_pred: &[u16],
    v_pred: &[u16],
    tt: usize,
    gate: TxGate,
    // C `pred_mode >= NEARESTMV` on the owning luma block — true only for
    // `eval_uv_inter_hbd`.
    is_inter: bool,
) -> crate::EncodeResult<(TxUnitOutHbd, TxUnitOutHbd)> {
    let (frame, rates) = (fx.frame(), fx.rates);
    let (cw, chh) = (cx.cw, cx.chh);
    let u_out = try_tx_unit_hbd_gated(
        frame.coded_lossless,
        &b.u_src10,
        cw,
        0,
        u_pred,
        cw,
        0,
        cw,
        chh,
        tt,
        1,
        cx.cb_tsc,
        cx.cb_dsc,
        &b.qt_u,
        frame.rdoq_level,
        b.lambda,
        frame.sharpness,
        frame.sharp_tx_active,
        frame.rdoq_allintra_rd_mult,
        is_inter,
        rates,
        cx.rdoq.enabled,
        b.bd,
        b.qt_u.qm_level,
        Some(&rd_args(cx, frame, 0)),
        gate,
    )?;
    let v_out = try_tx_unit_hbd_gated(
        frame.coded_lossless,
        &b.v_src10,
        cw,
        0,
        v_pred,
        cw,
        0,
        cw,
        chh,
        tt,
        1,
        cx.cr_tsc,
        cx.cr_dsc,
        &b.qt_v,
        frame.rdoq_level,
        b.lambda,
        frame.sharpness,
        frame.sharp_tx_active,
        frame.rdoq_allintra_rd_mult,
        is_inter,
        rates,
        cx.rdoq.enabled,
        b.bd,
        b.qt_v.qm_level,
        Some(&rd_args(cx, frame, 0)),
        gate,
    )?;
    Ok((u_out, v_out))
}
