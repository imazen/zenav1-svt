//! High-bit-depth (10-bit) TX pipeline, split from `tx_pipeline.rs`.

use super::*;

// ===========================================================================
// bd10 u16 MD path (task #94): high-bit-depth mirrors of the intra-block
// chain. ADDITIVE — the u8 predict_unit / tx_unit above are untouched, so the
// bd8 path is byte-identical. These run only from the bd10 re-encode pass
// (pipeline.rs), gated on bit_depth == 10.
// ===========================================================================

/// u16 mirror of [`predict_unit`] for a whole prediction unit.
#[allow(clippy::too_many_arguments)]
pub(crate) fn predict_unit_hbd(
    recon: &[u16],
    stride: usize,
    abs_x: usize,
    abs_y: usize,
    w: usize,
    h: usize,
    mode: u8,
    delta: i8,
    fi_mode: u8,
    geom: &UnitGeom,
    edge_filter: bool,
    filt_type: i32,
    dst: &mut [u16],
    bd: u8,
) {
    predict_txb_hbd(
        recon,
        stride,
        abs_x,
        abs_y,
        w,
        h,
        mode,
        delta,
        fi_mode,
        geom,
        (0, 0),
        edge_filter,
        filt_type,
        dst,
        bd,
    );
}

/// Predict a transform at an absolute plane origin. Keep the coded block's
/// geometry for the availability tables and pass the TXB's local offset in
/// plane MI units, as in Ratchet's `svt_av1_intra_prediction_uv_txb`.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn predict_txb_hbd(
    recon: &[u16],
    stride: usize,
    abs_x: usize,
    abs_y: usize,
    w: usize,
    h: usize,
    mode: u8,
    delta: i8,
    fi_mode: u8,
    geom: &UnitGeom,
    (col_off, row_off): (usize, usize),
    edge_filter: bool,
    filt_type: i32,
    dst: &mut [u16],
    bd: u8,
) {
    use svtav1_dsp::hbd as hp;
    // Directional: modes D45..D203 (3..=8) OR V/H with a nonzero angle delta.
    // Mirrors the u8 `predict_unit` directional arm: same DrGeom, routed to the
    // hbd edge/kernel twin `dr_predict_hbd`. (task #94 follow-up)
    if matches!(mode, 3..=8) || (matches!(mode, 1 | 2) && delta != 0) {
        let p_angle = crate::intra_edge::MODE_TO_ANGLE_MAP[mode as usize] + delta as i32 * 3;
        debug_assert!(fi_mode == FI_NONE);
        let g = crate::intra_edge::DrGeom {
            px: abs_x,
            py: abs_y,
            txw: w,
            txh: h,
            mi_row: geom.mi_row,
            mi_col: geom.mi_col,
            bw_px: geom.bw_px,
            bh_px: geom.bh_px,
            row_off,
            col_off,
            ss: geom.ss,
            frame_w: geom.frame_w,
            frame_h: geom.frame_h,
            sb_mi_size: geom.sb_mi_size,
            tile: geom.tile,
        };
        neigh_dbg(recon, stride, abs_x, abs_y, w, h, mode);
        crate::intra_edge::dr_predict_hbd(
            |x, y| recon[y * stride + x],
            &g,
            p_angle,
            edge_filter,
            filt_type,
            geom.partition,
            dst,
            bd,
        );
        return;
    }
    neigh_dbg(recon, stride, abs_x, abs_y, w, h, mode);
    let (above, left, top_left, has_above, has_left) = crate::partition::extract_neighbors_hbd(
        recon,
        stride,
        abs_x,
        abs_y,
        w,
        h,
        bd,
        // ISSUE #18: tile-scoped neighbour availability, exactly as the u8
        // twin `predict_unit` passes it. The directional arm above already
        // carried `geom.tile` into `dr_predict_hbd`; this arm (DC / V / H /
        // smooth* / paeth / filter-intra) did not, so a forced multi-tile
        // bd10 frame predicted across the tile edge. `geom.tile` is the whole
        // frame for a single-tile encode, where both are 0 and this is
        // bit-for-bit the previous behaviour.
        geom.tile.top_px(geom.ss),
        geom.tile.left_px(geom.ss),
        // C n_top_px/n_left_px: this plane's ALIGNED extent (u8 twin's comment).
        geom.frame_w >> geom.ss,
        geom.frame_h >> geom.ss,
    );
    if fi_mode != FI_NONE {
        // Filter-intra (highbd). C `build_intra_predictors_high` sets
        // above_row[-1] via the standard need_above_left logic (the base=512
        // fallback for the frame corner) — which is exactly `top_left` from
        // extract_neighbors_hbd — then calls
        // `svt_aom_highbd_filter_intra_predictor(above_row, left_col, ...)`.
        // `predict_filter_intra_hbd` expects `above[0]` = top-left,
        // `above[1..]` = the above row. Mirrors the u8 `predict_unit` fi arm.
        let mut above_c = alloc::vec![0u16; w + 1];
        above_c[0] = top_left;
        above_c[1..].copy_from_slice(&above);
        hp::predict_filter_intra_hbd(dst, w, &above_c, &left, w, h, fi_mode, bd);
        return;
    }
    match mode {
        0 => hp::predict_dc_hbd(dst, w, &above, &left, w, h, has_above, has_left, bd),
        1 => hp::predict_v_hbd(dst, w, &above, w, h),
        2 => hp::predict_h_hbd(dst, w, &left, w, h),
        9 => hp::predict_smooth_hbd(dst, w, &above, &left, w, h),
        10 => hp::predict_smooth_v_hbd(dst, w, &above, &left, w, h),
        11 => hp::predict_smooth_h_hbd(dst, w, &above, &left, w, h),
        12 => hp::predict_paeth_hbd(dst, w, &above, &left, top_left, w, h),
        m => unreachable!("funnel bd10 mode {m}"),
    }
}

/// u16 mirror of [`TxUnitOut`] — recon in the 10-bit domain.
pub(crate) struct TxUnitOutHbd {
    pub eob: u16,
    /// Packed (32-capped) quantized levels — the CODED levels.
    pub qcoeff: Vec<i32>,
    /// Reconstructed pixels (w x h raster, 10-bit).
    pub recon: Vec<u16>,
    /// `(dc_sign << 6) | min(cul_level, 63)` neighbor byte.
    pub cul: u8,
    /// RD distortion in the 10-bit domain — the freq-domain RESIDUAL form
    /// (MDS1) or spatial SSE << 4 (MDS3), matching [`TxUnitOut::dist`].
    /// ZERO unless the caller passed [`TxRdArgs`] (the level-only re-encode
    /// post-pass does not, so it stays byte-inert).
    pub dist: u64,
    /// C `y_distortion[DIST_SSD][DIST_CALC_PREDICTION]` — the skip arm's
    /// distortion input in `svt_aom_full_cost`'s `blk_skip_decision`
    /// (rd_cost.c:1380-1383); mirrors [`TxUnitMeta::dist_pred`]. ZERO unless
    /// [`TxRdArgs`] was passed.
    pub dist_pred: u64,
    /// Coefficient bits (or skip-txb bits when `eob == 0`), matching
    /// [`TxUnitOut::bits`]. ZERO unless [`TxRdArgs`] was passed.
    pub bits: i32,
    /// Diagnostic metadata for the active encode-pass RDOQ: the fp-quantized
    /// pre-trellis EOB, whether the fork's chroma light-RDOQ row fired, and
    /// the effective multiplier handed to `optimize_b`. Zero/false when no
    /// trellis ran.
    pub pre_trellis_eob: u16,
    pub light_rdoq: bool,
    pub rdoq_rdmult: i64,
    /// Per-TXB neighbor bytes for a multi-TXB 4:4:4 chroma block in raster
    /// order; index 0 mirrors `cul` on single-TXB units — see
    /// [`TxUnitOut::txb_culs`].
    pub txb_culs: [u8; 4],
}

/// Opt-in RD outputs for [`tx_unit_hbd`].
///
/// `tx_unit_hbd` began life as a LEVEL producer for the bd10 re-encode
/// post-pass, which needs no RD terms. The bd10 full-RD stages (MDS1/MDS3)
/// need exactly the two the u8 [`tx_unit`] returns, in the same domains and
/// with the same shifts — so they are computed here, but only when asked.
/// `None` keeps every existing caller bit-for-bit unchanged.
pub(crate) struct TxRdArgs {
    /// MDS3 (recon-vs-source spatial SSE << 4) when true; the MDS1
    /// freq-domain residual form when false. Mirrors `tx_unit`'s flag.
    pub spatial_dist: bool,
    /// Intra direction feeding the ext-tx-type rate row (fi-MAPPED for
    /// FILTER candidates, exactly as the u8 sites do it).
    pub intra_dir: usize,
    /// `FunnelCfg::coeff_rate_est_lvl` — level 2 (M7/M8) replaces the LUMA
    /// coeff rate with C's fast per-txb approximation.
    pub coeff_rate_est_lvl: u8,
    /// `[SVT_HDR_MODE]` fork tx-bias facade strength (`FunnelFrame::tx_bias`).
    /// The facade is pure arithmetic on the SSE, so it applies at any depth.
    pub tx_bias: u8,
    /// Fork `get_effective_ac_bias` (`FunnelFrame::ac_bias_eff`) — drives
    /// the hbd `get_svt_psy_full_dist` adds on the spatial dist pair.
    pub ac_bias_eff: f64,
    /// The cropped-TX distortion extent (`frame_geom::cropped_tx_dims` /
    /// `_uv`), exactly as the u8 [`tx_unit`]'s `crop` — C reaches the same
    /// `svt_spatial_full_distortion_kernel_facade` at both depths (only the
    /// kernel behind it is bit-depth-selected), so the cropped dims are the
    /// same inputs. Clips ONLY the spatial arm; `(w, h)` on a 64-aligned
    /// frame.
    pub crop: (usize, usize),
}

/// bd10 FULL-RD context for the MDS1 / MDS3 stages (task #94, MODE axis).
///
/// At `hbd_md != 0` — i.e. every M0..M13 bd10 frame (DUAL, see
/// docs/bd10-port-map.md) — C runs the whole full-RD chain at TRUE 10 bits:
/// the prediction, the residual, the quantizer table, the lambda and the
/// distortion kernel are all the 10-bit ones. Below eff-M9 `nic_counts` is
/// (6,6,6) or wider, so the coded mode is NOT the MDS0 survivor — it is the
/// MDS1/MDS3 full-RD winner, and deciding it on 8-bit pixels picks C's *bd8*
/// winner. That is the entire p6 MODE-flip class.
///
/// This carries the bit-depth-specific inputs those stages need. It is `Some`
/// only when [`FunnelCtx::full_rd10`] is set (bd10, complete-SB, mainline
/// tools); the u8 path never constructs one and is byte-identical.
pub(in super::super) struct Bd10Rd {
    /// The block's TRUE 10-bit luma source, w*h at stride w. The harness
    /// ingestion model is `src10 == src8 << (bd - 8)` (docs/bd10-port-map.md
    /// "PORT: use plain u16 planes"), the same relation `hadamard_satd_hbd`
    /// and the re-encode post-pass already assume.
    pub(in super::super) y_src10: Vec<u16>,
    /// The block's 10-bit chroma sources, cw*chh at stride cw. Empty when the
    /// block carries no chroma (`has_uv == 0`).
    pub(in super::super) u_src10: Vec<u16>,
    pub(in super::super) v_src10: Vec<u16>,
    /// bd10 quant tables (`build_quant_table_bd`): Q10 is ~4x Q8 but NOT
    /// exactly, which is precisely why the RD ordering is not scale-invariant.
    pub(in super::super) qt: QuantTable,
    pub(in super::super) qt_u: QuantTable,
    pub(in super::super) qt_v: QuantTable,
    /// C `full_lambda_md[EB_10_BIT_MD]` (md_process.c:753) — the bd10 rdmult
    /// base, x16. NOT a x16 of the bd8 lambda; see `kf_full_lambda_bd10`.
    pub(in super::super) lambda: u64,
    pub(in super::super) bd: u8,
}

/// u16 / bd10 mirror of the level-producing core of [`tx_unit`]: 10-bit
/// residual -> forward TX -> Q10 quantize (+ optional RDOQ) -> 10-bit recon.
///
/// The forward/inverse transforms are bit-depth-INDEPENDENT (i32 coeffs) and
/// the quantize/RDOQ kernels are table-driven, so this reuses them verbatim;
/// only the residual (u16 src/pred), the quant table (`qt` = the bd10 row),
/// and the recon-add clip (`clip_pixel_highbd(bd)`) are bit-depth-specific.
/// ac-bias / noise-norm are NOT applied here (both are fork-only and both need
/// a u16 psy kernel that is not ported; the bd10 full-RD funnel refuses to
/// engage when either is active, so this is never silently wrong). RD
/// distortion + coeff bits are computed only when `rd` is `Some` — the
/// level-only re-encode post-pass passes `None` and is byte-inert.
/// `txb_skip_ctx` / `dc_sign_ctx` are the RDOQ contexts (0/0 at eff-M9,
/// rate_est_level 0) and, when `rd` is set, also the coeff-rate contexts.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tx_unit_hbd(
    coded_lossless: bool,
    src: &[u16],
    src_stride: usize,
    src_off: usize,
    pred: &[u16],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    qt: &QuantTable,
    rdoq_level: u8,
    lambda: u64,
    sharpness: i8,
    // C `svt_av1_optimize_b`'s sharp-tx arm: `(use_sharpness || sharp_tx == 1)
    // && delta_q_present && plane == 0` zeroes the RDOQ rate weight. The
    // caller resolves the frame-level `sharp_tx_active`; the plane gate is
    // applied inside. FALSE on mainline.
    sharp_tx_active: bool,
    allintra_rd_mult: bool,
    // C `is_inter = (pred_mode >= NEARESTMV)` — the second PLANE_RD_MULT
    // axis (video luma 17 -> 16). The funnel's MDS callers carry it in
    // `TxRdArgs::intra_dir`; the level-only re-encode post-pass passes
    // rd=None, so it supplies the flag explicitly here. IntraBC's mode is
    // DC_PRED — intra on this axis, matching C.
    is_inter: bool,
    rates: &MdRates,
    do_rdoq: bool,
    bd: u8,
    qm_level: u8,
    rd: Option<&TxRdArgs>,
) -> TxUnitOutHbd {
    tx_unit_hbd_screened(
        coded_lossless,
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
        qt,
        rdoq_level,
        lambda,
        sharpness,
        sharp_tx_active,
        allintra_rd_mult,
        is_inter,
        rates,
        do_rdoq,
        bd,
        qm_level,
        rd,
        None,
        TxGate::default(),
    )
    .expect("high-bit-depth transform allocation")
    .expect("no screen was passed, so the unit is always committed")
}

/// [`tx_unit_hbd`] with a caller-supplied [`TxGate`] — the bd10 twin of
/// [`tx_unit_gated`], used by the chroma N4 path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_tx_unit_hbd_gated(
    coded_lossless: bool,
    src: &[u16],
    src_stride: usize,
    src_off: usize,
    pred: &[u16],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    qt: &QuantTable,
    rdoq_level: u8,
    lambda: u64,
    sharpness: i8,
    // See [`tx_unit_hbd`]'s `sharp_tx_active` — self-gates to plane 0, so
    // chroma callers pass the frame flag unchanged.
    sharp_tx_active: bool,
    allintra_rd_mult: bool,
    // See [`tx_unit_hbd`]'s `is_inter` — chroma follows the LUMA mode's
    // `pred_mode >= NEARESTMV` answer (C uses the block's own mode, and
    // an inter block's chroma quantize sees the same `is_inter`).
    is_inter: bool,
    rates: &MdRates,
    do_rdoq: bool,
    bd: u8,
    qm_level: u8,
    rd: Option<&TxRdArgs>,
    gate: TxGate,
) -> crate::EncodeResult<TxUnitOutHbd> {
    Ok(tx_unit_hbd_screened(
        coded_lossless,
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
        qt,
        rdoq_level,
        lambda,
        sharpness,
        sharp_tx_active,
        allintra_rd_mult,
        is_inter,
        rates,
        do_rdoq,
        bd,
        qm_level,
        rd,
        None,
        gate,
    )?
    .expect("no screen was passed, so the unit is always committed"))
}

/// [`tx_unit_hbd`] with C's SATD early exit wired into its middle — the bd10
/// twin of [`tx_unit_screened`], and the arm `txt_search` uses when the 10-bit
/// context is present.
///
/// C computes its trial SATD on `ctx->tx_coeffs` at the ACTIVE MD bit depth
/// (`svt_aom_estimate_transform`'s `ctx->hbd_md ? EB_TEN_BIT : EB_EIGHT_BIT`,
/// `product_coding_loop.c:4737`), so when the port runs bd10 full-RD the gate
/// belongs on THIS transform, not on the u8 twin's — which is why `txt_search`
/// screens here first and only computes the u8 unit for admitted trials.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn tx_unit_hbd_screened(
    coded_lossless: bool,
    src: &[u16],
    src_stride: usize,
    src_off: usize,
    pred: &[u16],
    pred_stride: usize,
    pred_off: usize,
    w: usize,
    h: usize,
    tx_type: usize,
    plane_type: usize,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    qt: &QuantTable,
    rdoq_level: u8,
    lambda: u64,
    sharpness: i8,
    sharp_tx_active: bool,
    // C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    // weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    allintra_rd_mult: bool,
    // C `is_inter = (pred_mode >= NEARESTMV)` (full_loop.c:1742) — the
    // second PLANE_RD_MULT axis. Callers supply it explicitly; IntraBC
    // (mode DC_PRED) is intra on this axis.
    is_inter: bool,
    rates: &MdRates,
    do_rdoq: bool,
    bd: u8,
    qm_level: u8,
    rd: Option<&TxRdArgs>,
    screen: Option<&mut SatdScreen>,
    gate: TxGate,
) -> crate::EncodeResult<Option<TxUnitOutHbd>> {
    #[cfg(all(test, feature = "fallible-alloc"))]
    if gate.fail_alloc {
        let _ = crate::vecpool::try_zeroed_vec::<u8>(usize::MAX)?;
    }
    let n = w * h;
    let c_tx = cc::tx_size_from_dims(w, h);
    let rs_tx_type = TX_TYPE_FROM_C[tx_type];
    let qmpsnr_enabled = use_qmpsnr(
        qt.qmpsnr,
        coded_lossless,
        qm_level,
        qt.allintra,
        gate.tx_search,
    );

    let skip_tx = gate.skip_tx && !qmpsnr_enabled;
    // Build directly (uninit capacity + push) rather than `vec![0; n]` + full
    // overwrite: every element is written below, so the zero-fill was dead. This
    // pushes exactly h*w = n values in row-major order — byte-identical contents,
    // no `calloc`/`memset`.
    let mut residual = svtav1_types::try_with_capacity![n]?;
    if !skip_tx {
        for r in 0..h {
            let srow = src_off + r * src_stride;
            let prow = pred_off + r * pred_stride;
            for c in 0..w {
                residual.push((src[srow + c] as i32 - pred[prow + c] as i32) as i16);
            }
        }
    }
    let mut coeffs = svtav1_types::try_vec![0i32; n]?;
    let lossless_wht = coded_lossless && w == 4 && h == 4;
    if skip_tx {
        // `tx_search_skip_flag` — C skips the transform; `coeffs` is
        // already zeroed. The quantizer below sees all-zero input and
        // produces eob = 0.
    } else if lossless_wht {
        debug_assert_eq!(tx_type, cc::DCT_DCT);
        let mut res = [0i16; 16];
        res.copy_from_slice(&residual[..16]);
        let mut wht = [0i32; 16];
        svtav1_dsp::fwd_txfm::fwht4x4(&res, &mut wht, 4);
        for r in 0..4 {
            for c in 0..4 {
                coeffs[c * 4 + r] = wht[r * 4 + c];
            }
        }
    } else {
        let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch_bd(
            &residual,
            &mut coeffs,
            w,
            rs_tx_size(w, h),
            rs_tx_type,
            bd,
        );
        debug_assert!(ok, "bd10 fwd txfm {w}x{h} type {tx_type}");
        // `svt_get_qmpsnr_coeff_shape` — see the u8 twin in `tx_unit_inner`.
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

    // C's SATD early exit, at C's position — see [`tx_unit_screened`]'s
    // comment at the same point in the u8 pipeline.
    if let Some(screen) = screen
        && !screen.admit(&coeffs[..n])
    {
        return Ok(None);
    }

    // 64-dim fold (svt_handle_transform64x64): keep the 32-capped low-freq
    // quadrant packed at the adjusted stride, exactly like tx_unit. The energy
    // of the DISCARDED region is only needed by the freq-domain distortion, so
    // it is gathered only when RD terms were asked for (byte-inert otherwise).
    let (pw, ph) = (w.min(32), h.min(32));
    let mut three_quad_energy: u64 = 0;
    let packed = if w > 32 || h > 32 {
        if rd.is_some() {
            // Identical region geometry to `tx_unit` (svt_handle_transform64x64
            // / 64x32 / 32x64, transforms.c:3223) — the transforms are
            // bit-depth-independent so the same three quadrants are dropped.
            if w == 64 && h == 64 {
                three_quad_energy = energy_region(&coeffs[32..], 64, 32, 32)
                    + energy_region(&coeffs[32 * 64..], 64, 64, 32);
            } else if w == 64 {
                three_quad_energy = energy_region(&coeffs[32..], 64, 32, h.min(32));
            } else {
                three_quad_energy = energy_region(&coeffs[32 * w..], w, w, h - 32);
            }
        }
        // Uninit capacity + extend rather than `vec![0; pw*ph]` + full copy: the
        // loop copies every one of the pw*ph elements, so the zero-fill was dead.
        // Byte-identical contents (same pw-wide rows in order), no `calloc`/`memset`.
        let mut v = svtav1_types::try_with_capacity![pw * ph]?;
        for r in 0..ph {
            v.extend_from_slice(&coeffs[r * w..r * w + pw]);
        }
        v
    } else {
        let mut v = svtav1_types::try_with_capacity!(coeffs.len())?;
        v.extend_from_slice(&coeffs);
        v
    };

    let scan = crate::entropy::scan_tables::scan(
        c_tx,
        crate::entropy::scan_tables::TX_TYPE_TO_SCAN_INDEX[tx_type] as usize,
    );
    let log_scale = TX_SCALE_TAB[c_tx];
    let mut qcoeff = svtav1_types::try_vec![0i32; pw * ph]?;
    let mut dqcoeff = svtav1_types::try_vec![0i32; pw * ph]?;
    // [SVT_HDR_MODE] QM at bd10. C selects the matrix by qm_level regardless of
    // bit depth (svt_av1_qm_init, md_config_process.c:246-280 — a pure function
    // of base_qindex) and then routes bd>8 through the *_qm HIGHBD kernels via
    // svt_av1_highbd_quantize_{b,fp}_facade (full_loop.c:139-176). This path
    // previously always called the NON-QM highbd kernels and passed `iwt: None`
    // to the trellis, so fork mode (QM on by default) silently dequantized
    // without matrices at bd10 while bd8 applied them. Same 2D-only gate as the
    // bd8 site: the caller passes qm_level 15 for non-2D tx types.
    // IS_2D_TRANSFORM(tx_type) == tx_type < IDTX(9) — definitions.h:1122, the
    // same gate the bd8 sites use (tx_unit:1438, encode_loop.rs:213).
    let qm = if tx_type < 9 && qm_level < 15 {
        crate::qm::qm_slices(usize::from(qm_level), plane_type == 1, c_tx)
    } else {
        None
    };
    let mut rdoq_diag = (0u16, false, 0i64);
    let eob = if do_rdoq && !coded_lossless {
        let mut e = match qm {
            Some((wt, iwt)) => crate::qm::quantize_fp_hbd_qm(
                &packed,
                scan,
                qt,
                log_scale,
                wt,
                iwt,
                &mut qcoeff,
                &mut dqcoeff,
            ),
            None => crate::quant::quantize_fp_hbd(
                &packed,
                scan,
                qt,
                log_scale,
                &mut qcoeff,
                &mut dqcoeff,
            ),
        };
        if e != 0 {
            let (cut_off_num, cut_off_denum) = crate::quant::rdoq_cutoffs(rdoq_level);
            let tx_class = cc::TX_TYPE_TO_CLASS[tx_type];
            // C `svt_aom_quantize_inv_quantize`'s encode-pass chroma light-RDOQ
            // (full_loop.c:2153-2168): low-DC chroma blocks re-run the trellis
            // with the rate weight cut to 10/100 so coefficients are not
            // decimated into color blotching. Computed on the INITIAL fp
            // coefficients, before `optimize_b` — exactly like the u8 still
            // path (`quant.rs`'s `quantize_inv_quantize_still`). Ratchet-only;
            // mode-decision callers never arm `gate.enc_pass`.
            let n_coeffs = (cc::txb_wide(c_tx) * cc::txb_high(c_tx)) as u32;
            let light_rdoq = crate::quant::light_rdoq_low_dc_chroma(
                gate.hdr_fork,
                gate.enc_pass,
                tx_type == 9,
                plane_type,
                qcoeff[scan[0] as usize],
                e,
                n_coeffs,
            );
            let (txb_costs, eob_costs) = gate.hbd_rdoq_rates.unwrap_or_else(|| {
                (
                    rates.coeff.txb(cc::txsize_entropy_ctx(c_tx), plane_type),
                    &rates.coeff.eob[cc::TXSIZE_LOG2_MINUS4[c_tx]][plane_type],
                )
            });
            let o = crate::quant::OptimizeCtx {
                txb_costs,
                eob_costs,
                rdmult: crate::quant::rdoq_rdmult_full(
                    lambda,
                    plane_type,
                    sharpness,
                    light_rdoq,
                    sharp_tx_active && plane_type == 0,
                    allintra_rd_mult,
                    is_inter,
                ),
                sharpness_flag: sharp_tx_active && plane_type == 0,
                // The trellis dequant must use the SAME matrix as the quantize
                // (C optimize_b reads qparam->iqmatrix through get_dqv).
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
                cut_off_num,
                cut_off_denum,
            };
            rdoq_diag = (e, light_rdoq, o.rdmult);
            crate::quant::optimize_b(&packed, &mut qcoeff, &mut dqcoeff, &mut e, scan, qt, &o);
        }
        e
    } else {
        // rdoq level 0 (do_rdoq == false): C routes bd>8 to the highbd b-quant
        // (no INT16 clamp) — the SAME clamp-is-bd8-only class as the fp fix.
        match qm {
            Some((wt, iwt)) => crate::qm::quantize_b_hbd_qm(
                &packed,
                scan,
                qt,
                log_scale,
                wt,
                iwt,
                &mut qcoeff,
                &mut dqcoeff,
            ),
            None => crate::quant::quantize_b_hbd(
                &packed,
                scan,
                qt,
                log_scale,
                &mut qcoeff,
                &mut dqcoeff,
            ),
        }
    };

    // [SVT_HDR_MODE] fork noise normalization — encode-pass luma, non-IDTX,
    // after ALL quantization/RDOQ and before reconstruction (C
    // `svt_aom_quantize_inv_quantize` tail, full_loop.c:2206). Ratchet-only;
    // `gate.enc_pass` is the bypass-adjusted activity flag, so at M8+ (where
    // C ships mode-decision coefficients directly) this never fires.
    let mut eob = eob;
    if gate.noise_norm_strength > 0 && gate.enc_pass && plane_type == 0 && eob != 0 && tx_type != 9
    {
        crate::noise_norm::perform_noise_normalization(
            &qt.dequant,
            qm.map(|(_, iwt)| iwt),
            &packed,
            &mut qcoeff,
            &mut dqcoeff,
            &mut eob,
            scan,
            c_tx,
            gate.noise_norm_strength,
        );
    }

    // 10-bit reconstruction (pred + inverse residual, clipped to [0, 2^bd-1]).
    let mut recon = svtav1_types::try_vec![0u16; n]?;
    if eob > 0 {
        let mut dq_full = svtav1_types::try_vec![0i32; n]?;
        for r in 0..ph {
            dq_full[r * w..r * w + pw].copy_from_slice(&dqcoeff[r * pw..(r + 1) * pw]);
        }
        if lossless_wht {
            // C forces the full inverse when prediction and output differ.
            svtav1_dsp::inv_txfm::highbd_iwht4x4_16_add(
                &dq_full,
                &pred[pred_off..],
                pred_stride,
                &mut recon,
                w,
                bd,
            );
        } else {
            let mut inv = svtav1_types::try_vec![0i32; n]?;
            let ok = svtav1_dsp::txfm_dispatch::inv_txfm2d_dispatch_bd(
                &dq_full,
                &mut inv,
                w,
                rs_tx_size(w, h),
                rs_tx_type,
                bd,
            );
            debug_assert!(ok, "bd10 inv txfm {w}x{h} type {tx_type}");
            let maxv = (1i32 << bd) - 1;
            for r in 0..h {
                let prow = pred_off + r * pred_stride;
                for c in 0..w {
                    recon[r * w + c] =
                        (pred[prow + c] as i32 + inv[r * w + c]).clamp(0, maxv) as u16;
                }
            }
        }
    } else {
        for r in 0..h {
            let prow = pred_off + r * pred_stride;
            for c in 0..w {
                recon[r * w + c] = pred[prow + c];
            }
        }
    }

    // RD terms (MDS1/MDS3 only) — the same two domains and shifts as the u8
    // `tx_unit`, on 10-bit inputs. C reaches them through the SAME facades at
    // both depths; only the kernel behind the facade is bit-depth-selected:
    //   spatial: svt_spatial_full_distortion_kernel_facade
    //            (pic_operators.c:257) dispatches `hbd_md ?
    //            svt_full_distortion_kernel16_bits : svt_spatial_full_
    //            distortion_kernel` -> a plain u16 SSE at bd10, then the
    //            caller's `<<= 4` (product_coding_loop.c:5836-5837).
    //   freq:    svt_aom_picture_full_distortion32_bits_single (pic_operators.c
    //            :172) is bit-depth-INDEPENDENT (i32 coefficients), so the u8
    //            expression is reused verbatim on the bd10 coefficients.
    // The coefficient RATE tables are qindex-driven with no bit-depth term, so
    // `rates` is shared with the u8 path unchanged.
    let (dist, dist_pred, bits) = match rd {
        None => (0u64, 0u64, 0i32),
        Some(a) => {
            let (crop_w, crop_h) = a.crop;
            debug_assert!(crop_w <= w && crop_h <= h, "crop must clip, never extend");
            let spatial_mode_decision = !qt.allintra && a.spatial_dist;
            let qmpsnr_search = qmpsnr_enabled
                && (!spatial_mode_decision || (w < 64 && h < 64 && !gate.qmpsnr_only_dct));
            let qmpsnr_dist = qmpsnr_search && (!spatial_mode_decision || eob > 0);
            let mut qmpsnr_buf;
            let qmpsnr_w = if qmpsnr_dist && tx_type < 9 {
                qmpsnr_buf = [0u8; 1024];
                crate::qm::qmpsnr_weights_into(
                    usize::from(qm_level),
                    plane_type == 1,
                    c_tx,
                    &mut qmpsnr_buf,
                )
                .map(|len| &qmpsnr_buf[..len])
            } else {
                None
            };
            let (dist, dist_pred) = if a.spatial_dist && !qmpsnr_dist {
                spatial_dist_pair_hbd(
                    src,
                    src_off,
                    src_stride,
                    pred,
                    pred_off,
                    pred_stride,
                    &recon,
                    w,
                    crop_w,
                    crop_h,
                    a.intra_dir,
                    a.tx_bias,
                    a.ac_bias_eff,
                    qmpsnr_enabled && spatial_mode_decision,
                )
            } else {
                freq_dist_pair(
                    &packed,
                    &dqcoeff,
                    pw,
                    ph,
                    eob,
                    qmpsnr_w,
                    three_quad_energy,
                    log_scale,
                    tx_bias_tuple(a.intra_dir, w, h, a.ac_bias_eff, a.tx_bias),
                )
            };
            // Ratchet QM-PSNR keeps the PSY half of the spatial-SSE arm and
            // drops only its plain-SSE base; mirror the u8 site at hbd.
            let (dist, dist_pred) = if qmpsnr_dist && a.spatial_dist && a.ac_bias_eff > 0.0 {
                (
                    dist + (svtav1_dsp::ac_bias::psy_full_dist_hbd(
                        src,
                        src_off,
                        src_stride,
                        &recon,
                        0,
                        w,
                        crop_w,
                        crop_h,
                        a.ac_bias_eff,
                    ) << 4),
                    dist_pred
                        + (svtav1_dsp::ac_bias::psy_full_dist_hbd(
                            src,
                            src_off,
                            src_stride,
                            pred,
                            pred_off,
                            pred_stride,
                            crop_w,
                            crop_h,
                            a.ac_bias_eff,
                        ) << 4),
                )
            } else {
                (dist, dist_pred)
            };
            // C `skip_chroma_rate_est`'s level-0 arm (full_loop.c:1798) —
            // identical to the u8 `RateMode::Exact` site, which see for the
            // derivation. Level >= 2 chroma stays exact because the mds3
            // replication's `cr_eob >= th` leak arm needs the raw value.
            // Computing `bits` directly (rather than real-then-replace)
            // skips the estimator entirely on the closed-form arms.
            let bits = if plane_type == 1 && a.coeff_rate_est_lvl == 0 {
                let th = (w * h) >> 6;
                if eob == 0 {
                    0
                } else if (eob as usize) < th {
                    3000 + eob as i32 * 500
                } else {
                    1500 + eob as i32 * 50
                }
            } else {
                let real_bits = if eob > 0 {
                    cost_coeffs_txb(
                        &qcoeff,
                        eob,
                        c_tx,
                        tx_type,
                        plane_type,
                        txb_skip_ctx,
                        dc_sign_ctx,
                        a.intra_dir,
                        rates,
                    )
                } else {
                    cost_skip_txb(c_tx, plane_type, txb_skip_ctx, rates)
                };
                // C `coeff_rate_est_lvl == 2` LUMA fast approximation —
                // identical to the u8 site (see its comment); bit-depth-
                // independent.
                if plane_type == 0 && a.coeff_rate_est_lvl == 2 && (eob as usize) < ((w * h) >> 6) {
                    6000 + eob as i32 * 1000
                } else {
                    real_bits
                }
            };
            (dist, dist_pred, bits)
        }
    };

    let cul = compute_cul_level(&qcoeff);
    Ok(Some(TxUnitOutHbd {
        eob,
        qcoeff,
        recon,
        cul,
        dist,
        dist_pred,
        bits,
        pre_trellis_eob: rdoq_diag.0,
        light_rdoq: rdoq_diag.1,
        rdoq_rdmult: rdoq_diag.2,
        txb_culs: [cul, 0, 0, 0],
    }))
}
