//! The 10-bit level re-encode pass, kept beside its pipeline caller.

use super::{Bd10CoeffNeighbors, Bd10ModeNeighbors, EntropyCtx};
use alloc::{boxed::Box, vec, vec::Vec};

pub(super) mod native444;

/// The INTER arm's 10-bit prediction for one committed leaf — the single-
/// reference [`crate::inter_pred_arm::predict_inter_leaf_hbd`] or, for a
/// compound decision (`ref_frame[1] > 0`), the two-reference
/// [`crate::inter_pred_arm::predict_inter_yuv_hbd_compound`]. Compound
/// candidates are always `SimpleTranslation`, but a GLOBAL_GLOBALMV leaf
/// still warps — `is_wm` is per reference against that ref's own model
/// (C `av1_inter_prediction`, enc_inter_prediction.c:3276) — so the
/// compound arm routes through
/// [`crate::inter_pred_arm::predict_inter_yuv_warped_compound_hbd`] when
/// either model is above TRANSLATION.
#[allow(clippy::too_many_arguments)]
fn predict_inter_leaf_hbd_any(
    inter_refs: &[Option<&crate::picture::PaddedRef>; 8],
    ic: &crate::partition::InterDecision,
    x: usize,
    y: usize,
    bw: usize,
    bh: usize,
    sb_size: usize,
    frame_w: usize,
    frame_h: usize,
    bd: u8,
    want_chroma: bool,
    y_out: &mut [u16],
    y_stride: usize,
    u_out: &mut [u16],
    v_out: &mut [u16],
    uv_stride: usize,
) {
    let hbd0 = inter_refs[ic.ref_frame[0].max(0) as usize]
        .and_then(|p| p.hbd.as_ref())
        .expect(
            "an inter leaf reached the bd10 re-encode with no 10-bit reference \
             in the DPB; `bd10_tree_supported` is supposed to have refused the \
             frame before this point",
        );
    if ic.ref_frame[1] > 0 {
        let hbd1 = inter_refs[ic.ref_frame[1].max(0) as usize]
            .and_then(|p| p.hbd.as_ref())
            .expect(
                "a compound inter leaf reached the bd10 re-encode with no \
                 10-bit second reference in the DPB",
            );
        let is_wm = [
            crate::inter_pred_arm::inter_pred_uses_warp(
                ic.motion_mode,
                ic.mode as u8,
                bw,
                bh,
                &ic.wm_params,
            ),
            crate::inter_pred_arm::inter_pred_uses_warp(
                ic.motion_mode,
                ic.mode as u8,
                bw,
                bh,
                &ic.wm_params_l1,
            ),
        ];
        if is_wm[0] || is_wm[1] {
            let mut wm0 = ic.wm_params;
            let mut wm1 = ic.wm_params_l1;
            crate::inter_pred_arm::predict_inter_yuv_warped_compound_hbd(
                [
                    (
                        &hbd0.y,
                        hbd0.uv
                            .as_ref()
                            .map(|(u, v)| (u, v))
                            .filter(|_| want_chroma),
                    ),
                    (
                        &hbd1.y,
                        hbd1.uv
                            .as_ref()
                            .map(|(u, v)| (u, v))
                            .filter(|_| want_chroma),
                    ),
                ],
                &mut wm0,
                &mut wm1,
                is_wm,
                x,
                y,
                bw,
                bh,
                ic.mv,
                ic.interp_filters,
                sb_size,
                frame_w,
                frame_h,
                bd,
                y_out,
                y_stride,
                u_out,
                v_out,
                uv_stride,
            );
            return;
        }
        crate::inter_pred_arm::predict_inter_yuv_hbd_compound(
            [
                (
                    &hbd0.y,
                    if want_chroma {
                        hbd0.uv.as_ref().map(|(u, v)| (u, v))
                    } else {
                        None
                    },
                ),
                (
                    &hbd1.y,
                    if want_chroma {
                        hbd1.uv.as_ref().map(|(u, v)| (u, v))
                    } else {
                        None
                    },
                ),
            ],
            x,
            y,
            bw,
            bh,
            ic.mv,
            ic.interp_filters,
            sb_size,
            frame_w,
            frame_h,
            bd,
            y_out,
            y_stride,
            u_out,
            v_out,
            uv_stride,
        );
        return;
    }
    // OBMC's BASE prediction is the block's own simple translation; the
    // neighbour blend is applied by the caller in place (`ObmcCausal` itself
    // reaches `predict_inter_leaf_hbd` nowhere — it asserts on it).
    let mm_base = match ic.motion_mode {
        crate::port_entropy_inter::modes::MotionMode::ObmcCausal => {
            crate::port_entropy_inter::modes::MotionMode::SimpleTranslation
        }
        other => other,
    };
    crate::inter_pred_arm::predict_inter_leaf_hbd(
        &hbd0.y,
        if want_chroma {
            hbd0.uv.as_ref().map(|(u, v)| (u, v))
        } else {
            None
        },
        mm_base,
        crate::inter_pred_arm::inter_pred_uses_warp(
            ic.motion_mode,
            ic.mode as u8,
            bw,
            bh,
            &ic.wm_params,
        ),
        ic.wm_params,
        x,
        y,
        bw,
        bh,
        ic.mv[0],
        ic.interp_filters,
        sb_size,
        frame_w,
        frame_h,
        bd,
        y_out,
        y_stride,
        u_out,
        v_out,
        uv_stride,
    );
}

/// Returns the frame's 10-bit luma recon as an **SB-extent-sized, ALIGNED-
/// strided** canvas — the same shape the funnel's `tile_frame_recon10` has, and
/// for the same reason: a boundary leaf may STRADDLE the aligned extent, and
/// C's recon picture has SB-extent stride so the straddle lands in place. Here
/// the stride stays aligned (`w`) and the slack absorbs a right-straddle write's
/// wrap; the caller crops the in-frame `w * h` region for `last_recon10_y`.
/// On a 64-aligned frame the extent equals the aligned dims, so the buffer and
/// every write are byte-identical to the pre-partial-SB pass.
#[allow(clippy::too_many_arguments)]
/// Frame-level invariants for the bd10 LUMA re-encode walk. Every field is
/// resolved once per frame — the per-superblock overrides live in
/// [`Bd10Sb`]. Grouped so `bd10_reencode_node`'s recursion and the leaf
/// helper carry one reference instead of ~19 scattered arguments.
struct Bd10LumaFrame<'a> {
    coded_lossless: bool,
    /// C `seq_header.sb_mi_size` (16 SB64 / 32 SB128) — the intra
    /// availability tables index by `mi & (sb_mi_size - 1)` (task #91).
    sb_mi_size: usize,
    /// The 10-bit SOURCE, padded to the SB extent at `src_stride` (the u16
    /// twin of `sb_input` / `in_stride`): a straddling leaf's residual
    /// gather reads the full block width, so an ALIGNED-sized source would
    /// wrap into the next row (right edge) or run past the plane.
    src10: &'a [u16],
    src_stride: usize,
    qt: &'a crate::quant::QuantTable,
    /// Resolved loop-filter sharpness used both to build `qt` and as
    /// `svt_av1_optimize_b`'s trellis shift input.
    sharpness: i8,
    /// C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    /// weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    allintra_rd_mult: bool,
    /// C `svt_av1_optimize_b`'s sharp-tx arm in the ENCODE pass
    /// (full_loop.c:1275): `(use_sharpness || sharp_tx == 1) &&
    /// delta_q_present && plane == 0` zeroes the RDOQ rate weight, so the
    /// trellis stops retracting the coefficients mode decision produced.
    /// The frame-level resolution is the caller's; plane 0 is the only
    /// plane it can fire on. FALSE on mainline.
    sharp_tx_active: bool,
    /// Ratchet-fork frame: arms the encode-pass chroma light-RDOQ in the
    /// tx unit (`light_rdoq` does not exist in mainline svt-av1).
    hdr_fork: bool,
    /// C `static_config.noise_norm_strength` — encode-pass luma noise
    /// normalization (full_loop.c:2206). 0 on mainline.
    noise_norm_strength: u8,
    rates: &'a crate::leaf_funnel::MdRates,
    /// C `rate_est_ctrls.update_skip_ctx_dc_sign_ctx` — a real
    /// `(txb_skip_ctx, dc_sign_ctx)` per TU via the neighbour arrays, vs the
    /// hardcoded `0,0` the pass used before (full_loop.c:2286-2296).
    real_coeff_ctx: bool,
    edge_filter: bool,
    frame_w: usize,
    frame_h: usize,
    bd: u8,
    qm_level: u8,
    /// C's active-EncDec SSIM/IQ/MS-SSIM rdmult input. When present (and
    /// TPL block-lambda tuning is absent), each leaf reprices from the
    /// picture lambda by the geometric mean of the 16x16 factors it covers.
    ssim_rdmult: Option<&'a crate::tune::SsimRdmult>,
    /// The DPB's 10-bit reference pictures the INTER arm predicts from.
    /// `None` on a key frame, where no leaf can be inter.
    inter_refs: Option<&'a [Option<&'a crate::picture::PaddedRef>; 8]>,
    /// The committed mode-info grid the OBMC blend's neighbour walk reads
    /// (`stamp_inter_mi_grid`); `mi_stride` is `frame_w / 4`.
    mi_grid: &'a [crate::intrabc_mvp::MvpMiEntry],
    mi_stride: usize,
}

/// Per-superblock scope for the bd10 re-encode walks — the three values
/// `mode_decision_configure_sb` re-resolves from `sb_idx`. Kept `Copy` so a
/// leaf helper can take it by value.
#[derive(Clone, Copy)]
struct Bd10Sb {
    /// C `ctx->full_lambda_md[EB_10_BIT_MD]`, resolved per SB (`sb_lambda10`
    /// map on inter frames, the frame lambda on key frames).
    lambda: u64,
    /// Per-SB `rdoq_ctrls->enabled` arm: the light-PD1 row zeroes the level
    /// where the frame `rdoq_level` kept it.
    rdoq_level: u8,
    /// ISSUE #18: the tile CONTAINING this superblock, from
    /// `TileGrid::tile_mi_for_sb`. Was `TileMi::whole_frame`.
    tile_mi: crate::intra_edge::TileMi,
}

/// C `aom_av1_set_ssim_rdmult` on the active EncDec path
/// (`coding_loop.c:377-390`): when TPL block-lambda tuning is absent, the
/// SSIM/IQ/MS-SSIM geometric mean scales the PICTURE lambda, replacing the
/// per-SB `av1_lambda_assign_md` value. Every TU in one block uses that
/// block lambda; the caller passes the leaf's LUMA geometry even on chroma.
fn bd10_block_lambda10(
    ssim_rdmult: Option<&crate::tune::SsimRdmult>,
    x: usize,
    y: usize,
    bw: usize,
    bh: usize,
    sb_lambda: u64,
) -> u64 {
    let Some(s) = ssim_rdmult else {
        return sb_lambda;
    };
    let scale = crate::tune::ssim_scale_for_block(
        &s.factors,
        s.num_cols,
        s.num_rows,
        y / 4,
        x / 4,
        bw / 4,
        bh / 4,
    );
    (f64::from(s.pic_full10) * scale + 0.5) as u64
}

/// Frame-level invariants for the bd10 CHROMA re-encode walk — the luma
/// twin of [`Bd10LumaFrame`]. Plane-indexed fields (`qt`, `qm`, recon and
/// source canvases) are passed per-plane to the leaf helper, which is the
/// only place the two planes diverge.
struct Bd10ChromaFrame<'a> {
    stop: &'a dyn enough::Stop,
    trellis_rates: Option<&'a Bd10UvTrellisRates>,
    /// C `seq_header.sb_mi_size` (16 SB64 / 32 SB128), task #91.
    sb_mi_size: usize,
    u_src10: &'a [u16],
    v_src10: &'a [u16],
    /// Chroma-plane stride of the SB-EXTENT-padded source and recon
    /// canvases (the right edge is replicated so a straddle TU reads edge
    /// samples, not the next row — see `bd10_reencode_chroma`'s `u_src10`).
    cstride: usize,
    /// The frame's 10-bit LUMA recon — the CfL AC source for UV_CFL_PRED
    /// leaves (`cfl_ac_from_frame_recon_hbd` reads `max(bh, 8)` rows past
    /// the block origin, which straddles on a partial SB).
    y_recon10: &'a [u16],
    y_stride: usize,
    /// Per-plane chroma quant tables (base + FH u_ac / v_ac delta). Equal
    /// in mainline (deltas 0) -> byte-inert.
    qt_u: &'a crate::quant::QuantTable,
    qt_v: &'a crate::quant::QuantTable,
    /// Resolved loop-filter sharpness used both to build the per-plane
    /// tables and as `svt_av1_optimize_b`'s trellis shift input.
    sharpness: i8,
    /// C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    /// weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    allintra_rd_mult: bool,
    /// Ratchet-fork frame: arms the encode-pass chroma light-RDOQ in the
    /// tx unit (`light_rdoq` does not exist in mainline svt-av1).
    hdr_fork: bool,
    /// C `static_config.noise_norm_strength` — 0 on mainline. Chroma never
    /// normalizes (C gates on `COMPONENT_LUMA`); carried so the shared gate
    /// construction matches the luma twin.
    noise_norm_strength: u8,
    rates: &'a crate::leaf_funnel::MdRates,
    /// C `rate_est_ctrls.update_skip_ctx_dc_sign_ctx` + the two per-plane NA
    /// grids (`cb_`/`cr_dc_sign_level_coeff_na`) it gates
    /// (full_loop.c:2286-2296).
    real_coeff_ctx: bool,
    edge_filter: bool,
    cframe_w: usize,
    cframe_h: usize,
    bd: u8,
    /// [SVT_HDR_MODE] per-plane QM levels [U, V] (15 = off) — C derives
    /// them separately from `base_qindex + delta_q_ac[plane]`, so they can
    /// differ between Cb and Cr (md_config_process.c:271-279).
    qm_uv: [u8; 2],
    /// C's active-EncDec SSIM/IQ/MS-SSIM rdmult input — the same leaf
    /// lambda the luma walk resolves, applied to both chroma planes.
    ssim_rdmult: Option<&'a crate::tune::SsimRdmult>,
    /// Frame lossless (chroma_qindex == 0): `av1_get_tx_type`'s early return
    /// forces DCT_DCT for the inter chroma-follows-luma read too.
    lossless: bool,
    /// The DPB's reference pictures, for the INTER arm. `None` on a key
    /// frame.
    inter_refs: Option<&'a [Option<&'a crate::picture::PaddedRef>; 8]>,
    /// The committed mode-info grid (`stamp_inter_mi_grid`) a sub-8 inter
    /// leaf's chroma stitch reads its covered cells' motion from.
    mi_grid: &'a [crate::intrabc_mvp::MvpMiEntry],
    mi_stride: usize,
    /// IN — see `bd10_reencode_luma`'s `committed_skip` (luma pass output).
    committed_skip: &'a alloc::collections::BTreeSet<(u32, u32)>,
}

pub(super) fn bd10_reencode_luma(
    all_trees: &mut [crate::partition::PartitionTree],
    sb_cols: usize,
    sb_size: usize,
    // ISSUE #18: the resolved tile grid. This pass runs POST-merge over the
    // whole frame in raster SB order, so unlike the per-tile funnel it has no
    // tile context to inherit and must derive each SB's tile itself. It used
    // `TileMi::whole_frame`, which let the bd10 predictor read across a tile
    // edge that a conforming decoder cannot see. Raster order is still fine
    // for the RECON reads (every in-tile above/left SB is already written);
    // only the AVAILABILITY had to become tile-scoped.
    tile_grid: &crate::entropy::obu::TileGrid,
    w: usize,
    h: usize,
    // The 10-bit SOURCE, padded to the SB extent at `src_stride` (the u16 twin
    // of `sb_input` / `in_stride`). A straddling leaf's residual gather reads
    // the full block width, so an ALIGNED-sized source would wrap into the next
    // row (right edge) or run past the plane (bottom right).
    src10: &[u16],
    src_stride: usize,
    base_qindex: u8,
    rdoq_level: u8,
    lambda_bd10: u64,
    // C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    // weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    allintra_rd_mult: bool,
    // C `scs->allintra` proper — the sequence flag in `svt_use_qmpsnr`, not
    // the `allintra || rtc` RDOQ rate-weight selector above.
    allintra: bool,
    real_coeff_ctx: bool,
    edge_filter: bool,
    bd: u8,
    qm_level: u8,
    qmpsnr_encode: bool,
    // [SVT_HDR_MODE] fork loop_filter_sharpness (static_config.sharpness). 0 in
    // mainline → the quant table is byte-identical to build_quant_table_bd.
    sharpness: i8,
    // C `svt_av1_optimize_b`'s sharp-tx arm — see `Bd10LumaFrame`.
    sharp_tx_active: bool,
    // Ratchet-fork frame — see `Bd10LumaFrame::hdr_fork`.
    hdr_fork: bool,
    // C `static_config.noise_norm_strength` — see `Bd10LumaFrame`.
    noise_norm_strength: u8,
    // The DPB's reference pictures, whose `hbd` twin the INTER arm predicts
    // from. `None` on a key frame.
    inter_refs: Option<&[Option<&crate::picture::PaddedRef>; 8]>,
    // The frame's MD-rate context: C's encode-pass RDOQ reads
    // `md_ctx->rate_est_table`, estimated from `pcs->md_frame_context`
    // (enc_dec_process.c:2817) — which `init_frame_rate_tables` seeded from
    // the primary reference's SAVED end-of-frame CDFs on inter frames
    // (md_config_process.c:292). `None` → frame-0 defaults, matching C when
    // no primary ref CDFs exist yet.
    frame_cdfs: Option<&crate::port_frame_cdf::FrameCdfs>,
    // OUT: pixel orgs of inter leaves whose FUNNEL commitment was all-zero —
    // C's `md_skip_blk` (`blk_skip_decision` propagated into the encode pass,
    // coding_loop.c:387/1796). Collected here because the chroma pass runs
    // after this walk overwrites the leaf's eob fields.
    committed_skip: &mut alloc::collections::BTreeSet<(u32, u32)>,
    // Signaled per-SB delta-q plan. The encode pass quantizes and
    // reconstructs at the same qindex the bitstream signals; when the frame
    // header does not signal delta-q every SB stays at `base_qindex`.
    sb_qindex_plan: Option<&[u8]>,
    fh_delta_q_present: bool,
    // C `ctx->full_lambda_md[EB_10_BIT_MD]`, which `av1_lambda_assign_md`
    // resolves PER SUPERBLOCK (`svt_aom_mode_decision_configure_sb`,
    // md_process.c:796) — `update_lambda`'s stats-based arm modulates by
    // `me_q_index - base_q_idx`, a per-SB quantity (rc_process.c:437-446).
    // `Some` on an inter frame; `None` keeps the frame-level `lambda_bd10`
    // (every SB's factor is the identity 128 on a key frame anyway).
    sb_lambda10: Option<&[crate::pd0::SbInterLambda]>,
    // C active-EncDec SSIM/IQ/MS-SSIM block rdmult input. This is passed
    // only when TPL block-lambda tuning is absent, preserving C's call order.
    ssim_rdmult: Option<&crate::tune::SsimRdmult>,
    // Per-SB `rdoq_ctrls->enabled` collected during the mode-decision walk:
    // C's encode pass quantizes under the SAME `sig_deriv_enc_dec` arm the
    // SB ran, and the light-PD1 row disables RDOQ outright
    // (`sig_deriv_enc_dec_light_pd1_default`, `lpd1 > LPD1_LVL_4` → level 0)
    // where `pcs->rdoq_level` kept it. `None` keeps the frame-level
    // `rdoq_level` for every SB (key frames, where light-PD1 never fires).
    sb_enc_rdoq: Option<&[bool]>,
) -> crate::EncodeResult<alloc::vec::Vec<u16>> {
    let default_fc;
    let default_cfc;
    let (fc, cfc): (
        &crate::entropy::context::FrameContext,
        &crate::entropy::coeff_c::CoeffFc,
    ) = if let Some(prev) = frame_cdfs {
        (&prev.fc, &prev.coeff)
    } else {
        default_fc = crate::entropy::context::FrameContext::new_default();
        default_cfc = crate::entropy::coeff_c::CoeffFc::default_for_qindex(base_qindex);
        (&default_fc, &default_cfc)
    };
    let rates = crate::leaf_funnel::build_md_rates(fc, cfc);
    let mut qt = crate::quant::build_quant_table_bd_sharp(base_qindex, bd, sharpness);
    qt.qm_level = qm_level;
    qt.qmpsnr = qmpsnr_encode;
    qt.allintra = allintra;
    let ext_w = w.div_ceil(sb_size) * sb_size;
    let ext_h = h.div_ceil(sb_size) * sb_size;
    // Seeded with the 10-bit DC default, NOT 0 — the seed the u8
    // `tile_frame_recon` (128) and the funnel's `tile_frame_recon10` (512)
    // both carry. The reason it is worth carrying: this buffer is now
    // SB-extent-SIZED, so `extract_neighbors_hbd`'s `idx < recon.len()` guard
    // admits slack-region indices that an ALIGNED-sized buffer rejected, and
    // rejecting meant "extend the last available sample" while admitting a
    // ZERO would mean predicting against black.
    // MEASURED byte-inert (2026-08-04) across the whole 198-cell partial-SB
    // eff-M9 grid — 0 of 198 cells changed verdict or byte count — so no read
    // reaches an unwritten cell today. Kept anyway: it costs nothing, it makes
    // the bd10 canvas agree with its u8 twin by construction instead of by
    // luck, and a `0` seed here is a silent wrong-pixels failure the moment one
    // does. (rust/CLAUDE.md: dead-looking translations stay, with the
    // measurement written down.)
    let mut recon10 = svtav1_types::try_vec![128u16 << (bd - 8); ext_w * ext_h]?;
    let mut coeff_neighbors = Bd10CoeffNeighbors::new(w, h)?;
    // C `get_filt_type` needs the neighbour MODES, which this pass used to
    // ignore (it passed `filt_type = 0`) -- correct only with the sequence
    // header's intra edge filter off, which is why the frame gate rejected
    // every directional leaf when it is on. See [`Bd10ModeNeighbors`].
    let mut mode_neighbors = Bd10ModeNeighbors::new(w, h)?;
    // The committed mode-info grid `obmc_nb_spans` reads for an OBMC leaf's
    // neighbour motion — the same `MvpMiEntry` layout `commit_leaf` stamps
    // during MD, rebuilt here from the committed trees. Built only when the
    // frame can carry inter leaves at all.
    let mi_stride = w / 4;
    let mut mi_grid =
        svtav1_types::try_vec![crate::intrabc_mvp::MvpMiEntry::default(); mi_stride * (h / 4)]?;
    if inter_refs.is_some() {
        for (sb_idx, tree) in all_trees.iter().enumerate() {
            let sb_col = sb_idx % sb_cols;
            let sb_row = sb_idx / sb_cols;
            stamp_inter_mi_grid(
                tree,
                sb_col * sb_size,
                sb_row * sb_size,
                svtav1_types::partition::PartitionType::None as u8,
                &mut mi_grid,
                mi_stride,
                w,
                h,
            );
        }
    }
    for (sb_idx, tree) in all_trees.iter_mut().enumerate() {
        let sb_col = sb_idx % sb_cols;
        let sb_row = sb_idx / sb_cols;
        let tile_mi = tile_grid.tile_mi_for_sb(sb_row, sb_col, sb_size, w, h);
        coeff_neighbors.enter_sb(sb_col * sb_size, sb_row * sb_size, sb_size, tile_mi);
        mode_neighbors.enter_sb(sb_col * sb_size, sb_row * sb_size, sb_size, tile_mi);
        // C `svt_aom_mode_decision_configure_sb` selects `sb_qp` whenever the
        // frame header signals delta-q; otherwise the block qindex is the
        // frame base. The encode pass must quantize and reconstruct at the
        // same qindex the coefficient writer signals for this SB.
        let sb_qindex = if fh_delta_q_present {
            sb_qindex_plan.map_or(base_qindex, |plan| plan[sb_idx])
        } else {
            base_qindex
        };
        let mut qt_sb;
        let qt_for_sb = if sb_qindex == base_qindex {
            &qt
        } else {
            qt_sb = crate::quant::build_quant_table_bd_sharp(sb_qindex, bd, sharpness);
            qt_sb.qm_level = qm_level;
            qt_sb.qmpsnr = qmpsnr_encode;
            qt_sb.allintra = allintra;
            &qt_sb
        };
        let cfg = Bd10LumaFrame {
            coded_lossless: sb_qindex == 0,
            sb_mi_size: sb_size / 4,
            src10,
            src_stride,
            qt: qt_for_sb,
            sharpness,
            allintra_rd_mult,
            sharp_tx_active,
            hdr_fork,
            noise_norm_strength,
            rates: &rates,
            real_coeff_ctx,
            edge_filter,
            frame_w: w,
            frame_h: h,
            bd,
            qm_level,
            ssim_rdmult,
            inter_refs,
            mi_grid: &mi_grid,
            mi_stride,
        };
        // C's encode-pass lambda is per-SB (mode_decision_configure_sb
        // recomputes `full_lambda_md` for every superblock) — resolve it
        // here, where `sb_idx` is known, so every leaf of this SB
        // quantizes against its own lambda.
        let lambda = sb_lambda10.map_or(lambda_bd10, |m| u64::from(m[sb_idx].full_10bit));
        // `rdoq_ctrls->enabled` is per-SB too — a light-PD1 arm zeroes the
        // level, which fp-quantizes instead of running the trellis.
        let rdoq_level = if sb_enc_rdoq.map_or(true, |m| m[sb_idx]) {
            rdoq_level
        } else {
            0
        };
        let sb = Bd10Sb {
            rdoq_level,
            lambda,
            tile_mi,
        };
        bd10_reencode_node(
            &cfg,
            sb,
            tree,
            sb_col * sb_size,
            sb_row * sb_size,
            &mut recon10,
            &mut coeff_neighbors,
            &mut mode_neighbors,
            committed_skip,
            svtav1_types::partition::PartitionType::None,
        );
    }
    Ok(recon10)
}

/// Native all-intra luma runs after an SB has finished mode decision. Keep
/// EncDec prediction and coefficient neighbors separate from the MD canvas.
pub(super) struct Bd10LiveLuma<'a> {
    source: &'a [u16],
    stride: usize,
    pub(super) recon: Vec<u16>,
    coeff_neighbors: Bd10CoeffNeighbors,
    mode_neighbors: Bd10ModeNeighbors,
    frame_rates: Box<crate::leaf_funnel::MdRates>,
    pub(super) entropy: EntropyCtx,
    pub(super) chroma_scratch: [Vec<u8>; 2],
}

impl<'a> Bd10LiveLuma<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        w: usize,
        h: usize,
        qindex: u8,
        frame_cdfs: Option<&crate::port_frame_cdf::FrameCdfs>,
        entropy: EntropyCtx,
        source: &'a [u16],
        stride: usize,
    ) -> crate::EncodeResult<Self> {
        let frame_rates = match frame_cdfs {
            Some(cdfs) => crate::leaf_funnel::build_md_rates(&cdfs.fc, &cdfs.coeff),
            None => crate::leaf_funnel::build_md_rates(
                &crate::entropy::context::FrameContext::new_default(),
                &crate::entropy::coeff_c::CoeffFc::default_for_qindex(qindex),
            ),
        };
        Ok(Self {
            source,
            stride,
            recon: svtav1_types::try_vec![512u16; w * h]?,
            coeff_neighbors: Bd10CoeffNeighbors::new(w, h)?,
            mode_neighbors: Bd10ModeNeighbors::new(w, h)?,
            frame_rates,
            entropy,
            chroma_scratch: [
                svtav1_types::try_vec![128u8; w * h / 4]?,
                svtav1_types::try_vec![128u8; w * h / 4]?,
            ],
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_sb(
        &mut self,
        tree: &mut crate::partition::PartitionTree,
        frame: &crate::leaf_funnel::FunnelFrame,
        x: usize,
        y: usize,
        qindex: u8,
        lambda: u64,
        rdoq_enabled: bool,
    ) {
        let mut qt = crate::quant::build_quant_table_bd_sharp(qindex, 10, frame.sharpness);
        qt.qm_level = frame.qm_levels[0];
        qt.qmpsnr = frame.qmpsnr;
        qt.allintra = true;
        let size = frame.sb_mi_size * 4;
        let tile_mi = self.entropy.tile_mi;
        self.coeff_neighbors.enter_sb(x, y, size, tile_mi);
        self.mode_neighbors.enter_sb(x, y, size, tile_mi);
        let cfg = Bd10LumaFrame {
            coded_lossless: qindex == 0,
            sb_mi_size: frame.sb_mi_size,
            src10: self.source,
            src_stride: self.stride,
            qt: &qt,
            sharpness: frame.sharpness,
            allintra_rd_mult: frame.rdoq_allintra_rd_mult,
            sharp_tx_active: frame.sharp_tx_active,
            hdr_fork: true,
            noise_norm_strength: frame.noise_norm_strength,
            rates: &self.frame_rates,
            real_coeff_ctx: frame.cfg.real_coeff_ctx,
            edge_filter: frame.cfg.edge_filter,
            frame_w: frame.frame_w_px,
            frame_h: frame.frame_h_px,
            bd: 10,
            qm_level: frame.qm_levels[0],
            ssim_rdmult: frame.ssim_rdmult.as_deref(),
            inter_refs: None,
            mi_grid: &[],
            mi_stride: frame.frame_w_px / 4,
        };
        let sb = Bd10Sb {
            lambda,
            rdoq_level: if rdoq_enabled { frame.rdoq_level } else { 0 },
            tile_mi,
        };
        bd10_reencode_node(
            &cfg,
            sb,
            tree,
            x,
            y,
            &mut self.recon,
            &mut self.coeff_neighbors,
            &mut self.mode_neighbors,
            &mut alloc::collections::BTreeSet::new(),
            svtav1_types::partition::PartitionType::None,
        );
    }
}

/// Incoming coefficient rates for 4×4, 4×8, 8×4, 8×8 and 16×16 UV transforms.
pub(super) struct Bd10UvTrellisRates {
    txb: [crate::quant::TxbCosts; 3],
    eob: [crate::quant::EobCosts; 4],
}

impl Bd10UvTrellisRates {
    pub(super) fn new(costs: &crate::quant::CoeffCostTables) -> Self {
        Self {
            txb: [
                costs.txb(0, 1).clone(),
                costs.txb(1, 1).clone(),
                costs.txb(2, 1).clone(),
            ],
            eob: [
                costs.eob[0][1],
                costs.eob[1][1],
                costs.eob[2][1],
                costs.eob[4][1],
            ],
        }
    }

    fn for_dimensions(
        &self,
        width: usize,
        height: usize,
    ) -> Option<(&crate::quant::TxbCosts, &crate::quant::EobCosts)> {
        let (txb_row, eob_row) = match (width, height) {
            (4, 4) => (0, 0),
            (8, 8) => (1, 2),
            // Both rectangles share the 8x8 TXB context and have 32 coefficients.
            (4, 8) | (8, 4) => (1, 1),
            // The final stored EOB row is bucket 4 for 256 coefficients.
            (16, 16) => (2, 3),
            _ => return None,
        };
        Some((&self.txb[txb_row], &self.eob[eob_row]))
    }
}

type ChromaDecision = (Vec<i32>, Vec<i32>, u16, u16, Vec<u8>, Vec<u8>);
enum SavedChroma {
    NonOwner,
    Owner(Option<ChromaDecision>),
}

/// Reconstructs the selected UV blocks for the per-SB coefficient chain.
pub(super) struct Bd10LiveChroma<'a> {
    source: [alloc::borrow::Cow<'a, [u16]>; 2],
    stride: usize,
    recon: [Vec<u16>; 2],
    coeff_neighbors: [Bd10CoeffNeighbors; 2],
    mode_neighbors: Bd10ModeNeighbors,
    pub(super) entropy: EntropyCtx,
    pub(super) walk_scratch: [Vec<u8>; 2],
    saved_chroma: Vec<SavedChroma>,
}

impl<'a> Bd10LiveChroma<'a> {
    pub(super) fn new(
        w: usize,
        h: usize,
        stride: usize,
        source: (&'a [u8], &'a [u8]),
        hbd_src: Option<(&'a [u16], &'a [u16], &'a [u16])>,
        entropy: EntropyCtx,
    ) -> crate::EncodeResult<Self> {
        use alloc::borrow::Cow;
        let source = if let Some((_, u, v)) = hbd_src {
            [Cow::Borrowed(u), Cow::Borrowed(v)]
        } else {
            let lift = |plane: &[u8]| -> crate::EncodeResult<_> {
                let mut lifted = svtav1_types::try_with_capacity!(plane.len())?;
                lifted.extend(plane.iter().map(|&px| u16::from(px) << 2));
                Ok(Cow::Owned(lifted))
            };
            [lift(source.0)?, lift(source.1)?]
        };
        Ok(Self {
            source,
            stride,
            recon: [
                svtav1_types::try_vec![512u16; w * h / 4]?,
                svtav1_types::try_vec![512u16; w * h / 4]?,
            ],
            coeff_neighbors: [
                Bd10CoeffNeighbors::new(w / 2, h / 2)?,
                Bd10CoeffNeighbors::new(w / 2, h / 2)?,
            ],
            mode_neighbors: Bd10ModeNeighbors::new(w, h)?,
            entropy,
            walk_scratch: [
                svtav1_types::try_vec![128u8; w * h / 4]?,
                svtav1_types::try_vec![128u8; w * h / 4]?,
            ],
            saved_chroma: Vec::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_sb(
        &mut self,
        tree: &mut crate::partition::PartitionTree,
        luma: &Bd10LiveLuma<'_>,
        trellis_rates: &Bd10UvTrellisRates,
        frame: &crate::leaf_funnel::FunnelFrame,
        x: usize,
        y: usize,
        qindices: [u8; 2],
        lambda: u64,
        rdoq_enabled: bool,
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()> {
        self.saved_chroma = svtav1_types::try_with_capacity!(tree.count_leaves())?;
        let qm_uv = [frame.qm_levels[1], frame.qm_levels[2]];
        let [qt_u, qt_v] = core::array::from_fn(|p| {
            let mut qt = crate::quant::build_quant_table_bd_sharp(qindices[p], 10, frame.sharpness);
            qt.qm_level = qm_uv[p];
            qt.qmpsnr = frame.qmpsnr;
            qt.allintra = true;
            qt
        });
        let cframe_w = frame.frame_w_px / 2;
        let cframe_h = frame.frame_h_px / 2;
        let tile_mi = self.entropy.tile_mi;
        let size = frame.sb_mi_size * 4;
        self.mode_neighbors.enter_sb(x, y, size, tile_mi);
        for neighbors in &mut self.coeff_neighbors {
            neighbors.enter_sb(
                x / 2,
                y / 2,
                size / 2,
                crate::intra_edge::TileMi::whole_frame(cframe_w, cframe_h),
            );
        }
        let cfg = Bd10ChromaFrame {
            stop,
            trellis_rates: Some(trellis_rates),
            sb_mi_size: frame.sb_mi_size,
            u_src10: &self.source[0],
            v_src10: &self.source[1],
            cstride: self.stride,
            y_recon10: &luma.recon,
            y_stride: luma.stride,
            qt_u: &qt_u,
            qt_v: &qt_v,
            sharpness: frame.sharpness,
            allintra_rd_mult: frame.rdoq_allintra_rd_mult,
            hdr_fork: true,
            noise_norm_strength: frame.noise_norm_strength,
            rates: &luma.frame_rates,
            real_coeff_ctx: frame.cfg.real_coeff_ctx,
            edge_filter: frame.cfg.edge_filter,
            cframe_w,
            cframe_h,
            bd: 10,
            qm_uv,
            ssim_rdmult: frame.ssim_rdmult.as_deref(),
            lossless: qindices == [0, 0],
            inter_refs: None,
            mi_grid: &[],
            mi_stride: cframe_w / 2,
            committed_skip: &alloc::collections::BTreeSet::new(),
        };
        let sb = Bd10Sb {
            lambda,
            rdoq_level: if rdoq_enabled { frame.rdoq_level } else { 0 },
            tile_mi,
        };
        let [recon_u, recon_v] = &mut self.recon;
        let [coeff_u, coeff_v] = &mut self.coeff_neighbors;
        bd10_reencode_chroma_node(
            &cfg,
            sb,
            tree,
            x,
            y,
            recon_u,
            recon_v,
            coeff_u,
            coeff_v,
            &mut self.mode_neighbors,
            svtav1_types::partition::PartitionType::None,
            Some(&mut self.saved_chroma),
        )
    }

    // The CDF walk reads the live UV coefficients. Restore MD's UV inputs
    // before reusing the tree for the separate luma walk and finalization.
    pub(super) fn restore_sb(&mut self, tree: &mut crate::partition::PartitionTree) {
        fn restore(
            tree: &mut crate::partition::PartitionTree,
            saved: &mut impl Iterator<Item = SavedChroma>,
        ) {
            use crate::partition::PartitionTree;
            match tree {
                PartitionTree::Leaf(decision) => {
                    if let SavedChroma::Owner(chroma) = saved.next().expect("saved UV leaf") {
                        decision.chroma_dec = chroma;
                    }
                }
                PartitionTree::Split { children, .. } => {
                    for child in children {
                        restore(child, saved);
                    }
                }
            }
        }
        let mut saved = self.saved_chroma.drain(..);
        restore(tree, &mut saved);
        debug_assert!(saved.next().is_none());
    }
}

#[allow(clippy::too_many_arguments)]
fn bd10_reencode_node(
    cfg: &Bd10LumaFrame<'_>,
    sb: Bd10Sb,
    tree: &mut crate::partition::PartitionTree,
    x: usize,
    y: usize,
    recon10: &mut [u16],
    // The neighbour MODE grid `get_filt_type` reads. See [`Bd10ModeNeighbors`].
    coeff_neighbors: &mut Bd10CoeffNeighbors,
    mode_neighbors: &mut Bd10ModeNeighbors,
    // OUT — see `bd10_reencode_luma`'s `committed_skip`.
    committed_skip: &mut alloc::collections::BTreeSet<(u32, u32)>,
    // The leaf's parent partition type, selecting the has_top_right /
    // has_bottom_left availability table row.
    parent_partition: svtav1_types::partition::PartitionType,
) {
    let Bd10LumaFrame {
        coded_lossless,
        sb_mi_size,
        src10,
        src_stride,
        qt,
        sharpness,
        allintra_rd_mult,
        sharp_tx_active,
        hdr_fork,
        noise_norm_strength,
        rates,
        real_coeff_ctx,
        edge_filter,
        frame_w,
        frame_h,
        bd,
        qm_level,
        ssim_rdmult,
        inter_refs,
        mi_grid,
        mi_stride,
    } = *cfg;
    let Bd10Sb {
        rdoq_level,
        lambda,
        tile_mi,
    } = sb;
    // The recon canvas is frame-width — the walk's `stride` was `frame_w`.
    let stride = frame_w;
    use crate::partition::PartitionTree as Tr;
    use crate::partition::PartitionType as PT;
    match tree {
        Tr::Leaf(d) => {
            let bw = d.width as usize;
            let bh = d.height as usize;
            let lambda = bd10_block_lambda10(ssim_rdmult, x, y, bw, bh, lambda);
            if coded_lossless {
                assert_eq!((bw, bh, d.tx_depth), (8, 8, 1));
                let geom = crate::leaf_funnel::UnitGeom {
                    partition: parent_partition,
                    mi_row: y / 4,
                    mi_col: x / 4,
                    bw_px: bw,
                    bh_px: bh,
                    sb_mi_size,
                    ss: 0,
                    frame_w,
                    frame_h,
                    tile: tile_mi,
                };
                let mut local = vec![0u16; 64];
                d.eob = 0;
                d.qcoeffs.clear();
                d.txb_qcoeffs.clear();
                d.txb_eobs.clear();
                d.txb_tx_types = vec![0; 4];
                for tx in 0..4 {
                    let (dx, dy) = ((tx & 1) * 4, (tx >> 1) * 4);
                    let mut pred = [0u16; 16];
                    crate::leaf_funnel::predict_unit_overlay_hbd(
                        recon10,
                        stride,
                        x,
                        y,
                        &local,
                        bw,
                        bh,
                        dx,
                        dy,
                        4,
                        4,
                        d.intra_mode,
                        d.angle_delta,
                        d.filter_intra_mode,
                        &geom,
                        edge_filter,
                        mode_neighbors.filt_type_y(x, y),
                        &mut pred,
                        bd,
                    );
                    let (tsc, dsc) = if real_coeff_ctx {
                        coeff_neighbors.contexts(x + dx, y + dy, 4, 4, bw, bh, 0)
                    } else {
                        (0, 0)
                    };
                    let out = crate::leaf_funnel::try_tx_unit_hbd_gated(
                        true,
                        src10,
                        src_stride,
                        (y + dy) * src_stride + x + dx,
                        &pred,
                        4,
                        0,
                        4,
                        4,
                        0,
                        0,
                        tsc,
                        dsc,
                        qt,
                        0,
                        lambda,
                        0,
                        sharp_tx_active,
                        allintra_rd_mult,
                        false,
                        rates,
                        false,
                        bd,
                        qm_level,
                        None,
                        crate::leaf_funnel::TxGate {
                            enc_pass: hdr_fork,
                            hdr_fork,
                            noise_norm_strength,
                            ..crate::leaf_funnel::TxGate::default()
                        },
                    )
                    .expect("high-bit-depth transform allocation");
                    coeff_neighbors.record(x + dx, y + dy, 4, 4, out.cul);
                    d.eob += out.eob;
                    d.txb_eobs.push(out.eob);
                    d.txb_qcoeffs.push(out.qcoeff);
                    for r in 0..4 {
                        local[(dy + r) * 8 + dx..(dy + r) * 8 + dx + 4]
                            .copy_from_slice(&out.recon[r * 4..r * 4 + 4]);
                    }
                }
                for r in 0..8 {
                    recon10[(y + r) * stride + x..(y + r) * stride + x + 8]
                        .copy_from_slice(&local[r * 8..r * 8 + 8]);
                }
                mode_neighbors.record(x, y, bw, bh, d.intra_mode, d.uv_mode);
                return;
            }
            if d.tx_depth > 0 {
                bd10_reencode_leaf_txs(
                    cfg,
                    sb,
                    d,
                    x,
                    y,
                    recon10,
                    coeff_neighbors,
                    mode_neighbors,
                    committed_skip,
                    parent_partition,
                );
                mode_neighbors.record(
                    x,
                    y,
                    bw,
                    bh,
                    if d.inter.is_some() { 0 } else { d.intra_mode },
                    if d.inter.is_some() { 0 } else { d.uv_mode },
                );
                return;
            }
            // Predict luma at 10-bit from the running 10-bit recon plane.
            let mut pred = alloc::vec![0u16; bw * bh];
            // Luma geom for directional prediction (ss=0; tx_depth 0 ⇒ tx==block,
            // row_off=col_off=0). filt_type is consulted only when edge_filter is
            // set, and the gate (`bd10_tree_supported`) admits directional leaves
            // ONLY when edge_filter is false — so 0 is inert here.
            let geom = crate::leaf_funnel::UnitGeom {
                partition: parent_partition,
                mi_row: y >> 2,
                mi_col: x >> 2,
                bw_px: bw,
                bh_px: bh,
                sb_mi_size,
                ss: 0,
                frame_w,
                frame_h,
                // ISSUE #18 (2026-09-02): this WAS
                // `TileMi::whole_frame(frame_w, frame_h)`. The re-encode runs
                // post-merge over the frame in raster SB order, so it has no
                // tile context to inherit — but "no context to inherit" is a
                // reason to DERIVE the tile, not to pretend there is one tile.
                // With `whole_frame` a block on a tile's own top row / left
                // column predicted from real pixels across the tile edge while
                // the decoder used the unavailable-edge fills, and everything
                // from the boundary onward drifted (MEASURED at preset 9/10/13:
                // gradient 256x256 q20 with 2 tile rows, 49,606 of 98,304
                // samples differ from aomdec; 0 after this line).
                //
                // The 2026-07-22 coverage-combos note that threading this was
                // "BYTE-INERT on the diverging cells" stands and is not a
                // contradiction: it was measured on the C-BYTE-PARITY axis,
                // where the divergence has a separate upstream cause (the
                // eff-M9 partition search picks a different tree at a tile
                // boundary at bd10 — see docs/coverage-combos-map.md). Byte
                // parity cannot see an encoder/decoder prediction MISMATCH at
                // all, which is why that measurement did not catch this.
                tile: tile_mi,
            };
            // THE INTER ARM. C at `hbd_md == 0` runs its mode decision at 8
            // bits and then rebuilds the 10-bit prediction in EncDec before the
            // residual — which is exactly what this pass models. Predicting an
            // inter leaf with `predict_unit_hbd_partition` instead would code
            // DC-based levels under inter syntax: a decoder desync, which is
            // why the gate used to reject the whole frame rather than let that
            // happen.
            match d.inter.as_deref() {
                Some(ic) => {
                    predict_inter_leaf_hbd_any(
                        inter_refs.expect(
                            "an inter leaf reached the bd10 re-encode on a frame with no DPB",
                        ),
                        ic,
                        x,
                        y,
                        bw,
                        bh,
                        sb_mi_size * 4,
                        frame_w,
                        frame_h,
                        bd,
                        false,
                        &mut pred,
                        bw,
                        &mut [],
                        &mut [],
                        0,
                    );
                    // An OBMC leaf's committed prediction is the base
                    // translation with the neighbours' predictions blended
                    // into the edges — the funnel applies
                    // `predict_obmc_in_place_hbd` after the base call, and
                    // this pass does the same from the reconstructed mi grid.
                    apply_obmc_hbd_postpass(
                        inter_refs.expect(
                            "an inter leaf reached the bd10 re-encode on a frame with no DPB",
                        ),
                        mi_grid,
                        mi_stride,
                        ic,
                        x,
                        y,
                        bw,
                        bh,
                        sb_mi_size * 4,
                        frame_w,
                        frame_h,
                        bd,
                        &mut pred,
                        bw,
                        &mut [],
                        &mut [],
                        0,
                    );
                }
                None => crate::leaf_funnel::predict_unit_hbd(
                    recon10,
                    stride,
                    x,
                    y,
                    bw,
                    bh,
                    d.intra_mode,
                    d.angle_delta,
                    d.filter_intra_mode,
                    &geom,
                    edge_filter,
                    // C `get_filt_type(xd, 0)`. Was a hardcoded 0, which is
                    // only right with the edge filter off -- and that is
                    // exactly why the frame gate had to reject every
                    // directional leaf when it is on.
                    mode_neighbors.filt_type_y(x, y),
                    &mut pred,
                    bd,
                ),
            }
            // Stamp this leaf into the neighbour grid, in decode order, so the
            // NEXT block's `get_filt_type` reads what a decoder reads. An inter
            // leaf codes no intra mode: C's `svt_aom_is_smooth` is false for
            // one, and 0 (DC_PRED) is the non-smooth value the grid is seeded
            // with, so it is the faithful stamp rather than a claim about DC.
            mode_neighbors.record(
                x,
                y,
                bw,
                bh,
                if d.inter.is_some() { 0 } else { d.intra_mode },
                if d.inter.is_some() { 0 } else { d.uv_mode },
            );
            // A `skip_mode` leaf is COMMITTED SYNTAX for a zero residual: the
            // decoder reads `skip_mode` = `skip_txfm`, no txbs, and
            // reconstructs the block as its prediction. The 8-bit mode
            // decision guarantees all-zero levels at the u8 quantizer, but the
            // 10-bit re-quantize below can resurrect a small residual the u8
            // table dropped — and then the writer emits coefficient sections
            // the decoder never reads: a tile desync, MEASURED as aomdec
            // "Failed to decode tile data" on johnny 256x256 q40 p6 f3
            // (2026-09-16), where the first diverging block was mi=(48,16), a
            // skip_mode compound leaf with a nonzero 10-bit luma eob. Keep the
            // committed zero residual: code nothing, reconstruct as the
            // prediction.
            //
            // `ed_ctx->md_skip_blk` (coding_loop.c:387) is the same shape
            // without `skip_mode`: when MD committed the block as skip
            // (funnel decision carried no coefficients — `blk_skip_decision`
            // already zeroed them), the encode pass forces every TU's eob to
            // 0 WITHOUT quantizing. Without this arm the 10-bit re-quantize
            // resurrects coefficients C never emits.
            let committed_no_coeffs = d.eob == 0
                && d.txb_eobs.iter().all(|&e| e == 0)
                && d.qcoeffs.iter().all(|&v| v == 0)
                && d.chroma_dec
                    .as_ref()
                    .is_none_or(|(_, _, u_eob, v_eob, _, _)| *u_eob == 0 && *v_eob == 0);
            if d.inter.is_some()
                && (d.inter.as_deref().is_some_and(|ic| ic.skip_mode) || committed_no_coeffs)
            {
                committed_skip.insert((x as u32, y as u32));
                d.qcoeffs = alloc::vec![0i32; bw * bh];
                d.eob = 0;
                coeff_neighbors.record(x, y, bw, bh, 0);
                let wr = bw.min(stride.saturating_sub(x));
                for r in 0..bh {
                    let drow = (y + r) * stride + x;
                    recon10[drow..drow + wr].copy_from_slice(&pred[r * bw..r * bw + wr]);
                }
                return;
            }
            let src_off = y * src_stride + x;
            // C disables context updates at the faster presets. Otherwise
            // derive contexts from the native levels committed in decode order.
            let (txb_skip_ctx, dc_sign_ctx) = if real_coeff_ctx {
                coeff_neighbors.contexts(x, y, bw, bh, bw, bh, 0)
            } else {
                (0, 0)
            };
            let out = crate::leaf_funnel::try_tx_unit_hbd_gated(
                false, // This level-only post-pass currently accepts only lossy depth-0 trees.
                src10,
                src_stride,
                src_off,
                &pred,
                bw,
                0,
                bw,
                bh,
                d.tx_type as usize,
                0, // luma plane
                txb_skip_ctx,
                dc_sign_ctx,
                qt,
                rdoq_level,
                lambda,
                sharpness,
                sharp_tx_active,
                allintra_rd_mult,
                d.inter.as_deref().is_some_and(|ic| ic.mode as usize >= 13),
                rates,
                rdoq_level != 0,
                bd,
                qm_level,
                None, // level-only re-encode: no RD terms
                crate::leaf_funnel::TxGate {
                    enc_pass: hdr_fork,
                    hdr_fork,
                    noise_norm_strength,
                    ..crate::leaf_funnel::TxGate::default()
                },
            )
            .expect("high-bit-depth transform allocation");
            // SVTAV1_QLEV_XY="x,y" (pixel org): post-pass dump joining C's
            // QLEV `co=` — the pre-quant coefficients recomputed from the same
            // (src10, pred, tx_type) triple tx_unit_hbd consumed.
            #[cfg(feature = "std")]
            {
                static XY: std::sync::OnceLock<Option<Option<(usize, usize)>>> =
                    std::sync::OnceLock::new();
                let pin = *XY.get_or_init(|| {
                    let s = crate::dbgenv::raw_var("SVTAV1_QLEV_XY").ok()?;
                    if s.trim() == "all" {
                        return Some(None);
                    }
                    let (a, b) = s.split_once(',')?;
                    Some(Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))
                });
                let fire = match pin {
                    Some(None) => true,
                    Some(Some(p)) => p == (x, y),
                    None => false,
                };
                if fire {
                    let co = if crate::dbgenv::qlev_co() {
                        let n = bw * bh;
                        let mut res = alloc::vec::Vec::with_capacity(n);
                        for r in 0..bh {
                            let srow = src_off + r * src_stride;
                            for c in 0..bw {
                                res.push((src10[srow + c] as i32 - pred[r * bw + c] as i32) as i16);
                            }
                        }
                        let mut cf = alloc::vec![0i32; n];
                        let c_tx = crate::entropy::coeff_c::tx_size_from_dims(bw, bh);
                        let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch(
                            &res,
                            &mut cf,
                            bw,
                            crate::leaf_funnel::TX_SIZE_FROM_C[c_tx],
                            crate::leaf_funnel::TX_TYPE_FROM_C[d.tx_type as usize],
                        );
                        debug_assert!(ok, "fwd txfm {bw}x{bh} type {}", d.tx_type);
                        let (pw0, ph0) = (bw.min(32), bh.min(32));
                        let mut co = alloc::vec::Vec::new();
                        for r in 0..ph0 {
                            for (i, &val) in cf[r * bw..r * bw + pw0].iter().enumerate() {
                                if val != 0 {
                                    co.push(alloc::format!("{}:{val}", r * pw0 + i));
                                }
                            }
                        }
                        co.join(",")
                    } else {
                        alloc::string::String::new()
                    };
                    let nz: alloc::vec::Vec<_> = out
                        .qcoeff
                        .iter()
                        .enumerate()
                        .filter(|&(_, &v)| v != 0)
                        .map(|(i, v)| alloc::format!("{i}:{v}"))
                        .collect();
                    let rdm = out.rdoq_rdmult;
                    std::eprintln!(
                        "PQLEV10 org=({x},{y}) {bw}x{bh} txt={} tsc={txb_skip_ctx} dsc={dc_sign_ctx} lam={lambda} rdm={rdm} sharp={sharpness} pre_eob={} light={} rdoq={rdoq_level} qm={qm_level} eob={} nz=[{}] co=[{co}]",
                        d.tx_type,
                        out.pre_trellis_eob,
                        out.light_rdoq,
                        out.eob,
                        nz.join(","),
                    );
                }
            }
            // Overwrite the coded LUMA levels with the 10-bit result. The walk
            // re-derives the scan-order eob + skip from these coeffs.
            //
            // `out.qcoeff` is the TIGHT (32-capped) packed txb at stride pw; the
            // entropy walk (pipeline.rs `tx_depth==0` arm) — like the u8
            // `funnel_block_decision` (partition.rs) — expects `d.qcoeffs` as a
            // full w*h raster at stride w, from which it re-packs the low-freq
            // quadrant. Re-expand so 64-dim transforms (pw<w) don't read past
            // the tight buffer (was: a 64x64 DC leaf at high qindex panicked in
            // the walk's stride-w pack).
            let (pw, ph) = (bw.min(32), bh.min(32));
            let mut full = alloc::vec![0i32; bw * bh];
            for r in 0..ph {
                full[r * bw..r * bw + pw].copy_from_slice(&out.qcoeff[r * pw..r * pw + pw]);
            }
            d.qcoeffs = full;
            d.eob = out.eob;
            coeff_neighbors.record(x, y, bw, bh, out.cul);
            // Write the 10-bit recon back for neighbour prediction of the next
            // block in decode order.
            //
            // STRADDLE CLIP (task #94 partial-SB) — the same rule `commit_leaf`
            // applies to the funnel's canvases: a boundary leaf whose width
            // reaches past the ALIGNED extent would spill past the row boundary
            // and, this buffer being SB-extent-sized but aligned-strided, WRAP
            // into the next row's low columns, corrupting an already-committed
            // neighbour that a later block predicts from. Nothing ever READS
            // past the aligned extent, so clipping the write matches C's
            // readable recon exactly, and it is a no-op wherever
            // `x + bw <= stride` (every 64-aligned frame).
            let wr = bw.min(stride.saturating_sub(x));
            for r in 0..bh {
                let drow = (y + r) * stride + x;
                recon10[drow..drow + wr].copy_from_slice(&out.recon[r * bw..r * bw + wr]);
            }
        }
        Tr::Split {
            partition_type,
            width,
            height,
            children,
        } => {
            let nw = *width as usize;
            let nh = *height as usize;
            let hw = nw / 2;
            let hh = nh / 2;
            let qw = nw / 4;
            let qh = nh / 4;
            // Child origins, derived EXACTLY the way `encode_partition_tree`
            // derives them (the pack walk), because on a partial SB the child
            // list is no longer a fixed length:
            //   * SPLIT walks the four quadrant SLOTS and SKIPS any whose
            //     ORIGIN is outside the aligned frame, pulling the packed
            //     children in order. Zipping a pruned list against the full
            //     offset table mis-places them — a right-edge-only prune leaves
            //     [q0, q2] and would put the BOTTOM-LEFT child at the
            //     TOP-RIGHT offset.
            //   * HORZ/VERT may carry a single in-frame child (C codes block 1
            //     only if `mi_row + hbs < mi_rows`, entropy_coding.c:5490).
            //   * the extended shapes drop children from the TAIL, so a
            //     zip against the full list still pairs correctly.
            // The previous `(partition_type, children.len())` match would have
            // `panic!`ed on every one of those shapes.
            let mut recurse = |child: &mut crate::partition::PartitionTree, cx, cy| {
                bd10_reencode_node(
                    cfg,
                    // Children are inside the same superblock, hence the same
                    // lambda/rdoq/tile scope (issue #18).
                    sb,
                    child,
                    cx,
                    cy,
                    recon10,
                    coeff_neighbors,
                    mode_neighbors,
                    committed_skip,
                    match partition_type {
                        PT::VertA => svtav1_types::partition::PartitionType::VertA,
                        PT::VertB => svtav1_types::partition::PartitionType::VertB,
                        _ => svtav1_types::partition::PartitionType::None,
                    },
                );
            };
            match *partition_type {
                PT::Split => {
                    let mut ci = 0usize;
                    for i in 0..4usize {
                        let cx = x + (i & 1) * hw;
                        let cy = y + (i >> 1) * hh;
                        if cx >= frame_w || cy >= frame_h {
                            continue;
                        }
                        recurse(&mut children[ci], cx, cy);
                        ci += 1;
                    }
                    debug_assert_eq!(
                        ci,
                        children.len(),
                        "bd10 reencode: in-frame quadrant count must equal the packed child count"
                    );
                }
                PT::Horz => {
                    let (first, rest) = children.split_at_mut(1);
                    recurse(&mut first[0], x, y);
                    if let Some(bot) = rest.first_mut() {
                        recurse(bot, x, y + hh);
                    }
                }
                PT::Vert => {
                    let (first, rest) = children.split_at_mut(1);
                    recurse(&mut first[0], x, y);
                    if let Some(right) = rest.first_mut() {
                        recurse(right, x + hw, y);
                    }
                }
                ext => {
                    let offs: &[(usize, usize)] = match ext {
                        PT::HorzA => &[(0, 0), (hw, 0), (0, hh)],
                        PT::HorzB => &[(0, 0), (0, hh), (hw, hh)],
                        PT::VertA => &[(0, 0), (0, hh), (hw, 0)],
                        PT::VertB => &[(0, 0), (hw, 0), (hw, hh)],
                        PT::Horz4 => &[(0, 0), (0, qh), (0, 2 * qh), (0, 3 * qh)],
                        PT::Vert4 => &[(0, 0), (qw, 0), (2 * qw, 0), (3 * qw, 0)],
                        other => panic!("bd10 reencode: unsupported partition {other:?}"),
                    };
                    for (child, &(dx, dy)) in children.iter_mut().zip(offs) {
                        recurse(child, x + dx, y + dy);
                    }
                }
            }
        }
    }
}

/// Stamps the post-pass's own mode-info grid, read by
/// `inter_md_arm::predict_inter_chroma_sub8_hbd`: C's `inter_chroma_4xn_pred`
/// takes the covered 4x4 cells' motion out of `mi_grid` — which on this pass
/// is the COMMITTED tree, walked once into the same `MvpMiEntry` layout
/// `commit_leaf` maintains during MD. Intra leaves keep the default entry
/// (`ref_frame = {INTRA_FRAME, NONE_FRAME}` -> `!is_inter` -> the stitcher's
/// whole-area fallback, matching C's covered-cell check). The child-origin
/// derivation is `bd10_reencode_chroma_node`'s exactly.
fn stamp_inter_mi_grid(
    tree: &crate::partition::PartitionTree,
    x: usize,
    y: usize,
    partition: u8,
    grid: &mut [crate::intrabc_mvp::MvpMiEntry],
    stride: usize,
    lframe_w: usize,
    lframe_h: usize,
) {
    use crate::partition::PartitionTree as Tr;
    use crate::partition::PartitionType as PT;
    match tree {
        Tr::Leaf(d) => {
            let (bw, bh) = (d.width as usize, d.height as usize);
            let ic = d.inter.as_deref();
            let entry = crate::intrabc_mvp::MvpMiEntry {
                bsize: crate::leaf_funnel::c_bsize_index(bw, bh) as u8,
                mode: ic.map_or(d.intra_mode, |i| i.mode as u8),
                use_intrabc: d.use_intrabc,
                ref_frame: ic.map_or([0, -1], |i| i.ref_frame),
                mv: match (ic, d.use_intrabc) {
                    (Some(i), _) => i.mv,
                    (None, true) => [d.dv, svtav1_types::motion::Mv::default()],
                    (None, false) => [svtav1_types::motion::Mv::default(); 2],
                },
                partition,
                interp_filters: ic.map_or(0, |i| i.interp_filters),
                skip_mode: ic.is_some_and(|i| i.skip_mode),
                // `block_mi.skip` (`!block_has_coeff`); the bd10 re-encode
                // only feeds this grid to neighbour reads the light path
                // never reaches at hbd_md, so the luma-eob proxy is enough.
                skip: ic.is_some_and(|i| i.skip_mode) || d.eob == 0,
                comp_group_idx: ic.map_or(0, |i| i.comp_group_idx),
                compound_idx: ic.map_or(0, |i| i.compound_idx),
            };
            let (mi_x, mi_y) = (x / 4, y / 4);
            for my in mi_y..(mi_y + bh / 4).min(grid.len() / stride) {
                for cell in grid
                    [my * stride + mi_x..(my * stride + mi_x + bw / 4).min((my + 1) * stride)]
                    .iter_mut()
                {
                    *cell = entry;
                }
            }
        }
        Tr::Split {
            partition_type,
            width,
            height,
            children,
        } => {
            let nw = *width as usize;
            let nh = *height as usize;
            let (hw, hh, qw, qh) = (nw / 2, nh / 2, nw / 4, nh / 4);
            let child_part = match partition_type {
                PT::VertA => svtav1_types::partition::PartitionType::VertA,
                PT::VertB => svtav1_types::partition::PartitionType::VertB,
                _ => svtav1_types::partition::PartitionType::None,
            } as u8;
            let mut rec = |child: &crate::partition::PartitionTree, cx, cy| {
                stamp_inter_mi_grid(child, cx, cy, child_part, grid, stride, lframe_w, lframe_h);
            };
            match *partition_type {
                PT::Split => {
                    let mut ci = 0usize;
                    for i in 0..4usize {
                        let cx = x + (i & 1) * hw;
                        let cy = y + (i >> 1) * hh;
                        if cx >= lframe_w || cy >= lframe_h {
                            continue;
                        }
                        rec(&children[ci], cx, cy);
                        ci += 1;
                    }
                }
                PT::Horz => {
                    rec(&children[0], x, y);
                    if let Some(bot) = children.get(1) {
                        rec(bot, x, y + hh);
                    }
                }
                PT::Vert => {
                    rec(&children[0], x, y);
                    if let Some(right) = children.get(1) {
                        rec(right, x + hw, y);
                    }
                }
                ext => {
                    let offs: &[(usize, usize)] = match ext {
                        PT::HorzA => &[(0, 0), (hw, 0), (0, hh)],
                        PT::HorzB => &[(0, 0), (0, hh), (hw, hh)],
                        PT::VertA => &[(0, 0), (0, hh), (hw, 0)],
                        PT::VertB => &[(0, 0), (hw, 0), (hw, hh)],
                        PT::Horz4 => &[(0, 0), (0, qh), (0, 2 * qh), (0, 3 * qh)],
                        PT::Vert4 => &[(0, 0), (qw, 0), (2 * qw, 0), (3 * qw, 0)],
                        other => {
                            panic!("bd10 chroma reencode: unsupported partition {other:?}")
                        }
                    };
                    for (child, &(dx, dy)) in children.iter().zip(offs) {
                        rec(child, x + dx, y + dy);
                    }
                }
            }
        }
    }
}

/// The post-pass twin of the funnel's in-place OBMC blend. The committed
/// `mi_grid` (`stamp_inter_mi_grid`) supplies the neighbour spans
/// `obmc_nb_spans` reads, and the neighbours' 10-bit predictions are rebuilt
/// from the same DPB `hbd` twins the block's own base prediction used — so
/// the blend is the funnel's `predict_obmc_in_place_hbd` verbatim, driven by
/// reconstructed (not live-MD) neighbour state. An empty `u` blends luma
/// only (the luma walk); an empty `y` blends chroma only (the chroma walk,
/// which has no luma prediction buffer to write into).
#[allow(clippy::too_many_arguments)]
fn apply_obmc_hbd_postpass(
    inter_refs: &[Option<&crate::picture::PaddedRef>; 8],
    mi_grid: &[crate::intrabc_mvp::MvpMiEntry],
    mi_stride: usize,
    ic: &crate::partition::InterDecision,
    x: usize,
    y: usize,
    bw: usize,
    bh: usize,
    sb_size: usize,
    frame_w: usize,
    frame_h: usize,
    bd: u8,
    y_out: &mut [u16],
    y_stride: usize,
    u_out: &mut [u16],
    v_out: &mut [u16],
    uv_stride: usize,
) {
    if ic.motion_mode != crate::port_entropy_inter::modes::MotionMode::ObmcCausal {
        return;
    }
    let spans = crate::inter_md_arm::obmc_nb_spans(
        mi_grid,
        mi_stride as i32,
        (frame_h / 4) as i32,
        (frame_w / 4) as i32,
        x,
        y,
        bw,
        bh,
    );
    crate::obmc_pred_arm::predict_obmc_in_place_hbd(
        &crate::obmc_pred_arm::ObmcCtx {
            padded_by_ref: inter_refs,
            above_row: &spans.above[..spans.n_above],
            left_col: &spans.left[..spans.n_left],
            up_available: y > 0,
            left_available: x > 0,
            mi_cols: frame_w / 4,
            mi_rows: frame_h / 4,
            sb_size,
            frame_w,
            frame_h,
            edges: crate::inter_pred_arm::block_mb_edges(x, y, bw, bh, frame_w, frame_h),
        },
        svtav1_types::block::BlockSize::from_u8(crate::leaf_funnel::c_bsize_index(bw, bh) as u8)
            .expect("a committed inter leaf must have a real BlockSize"),
        x,
        y,
        bw,
        bh,
        bd,
        y_out,
        y_stride,
        u_out,
        v_out,
        uv_stride,
    );
}

/// bd10 CHROMA re-encode (task #94). The luma re-encode (`bd10_reencode_luma`)
/// recomputes only luma levels; chroma stays at the u8 MD decision
/// (`chroma_dec`). For content whose CHROMA has a coded residual (e.g. the
/// `diag` diagonal edge — its subsampled chroma is NOT flat), the u8 chroma
/// levels diverge from C's bd10 chroma quant: C's higher-precision chroma
/// prediction (the ~+20/px hbd-predictor rounding) yields a small DC residual
/// that quantizes to ±1 at bd10 where the MSB-truncated u8 path rounds to 0.
/// Decode-both localization proved the LUMA plane is already byte-identical
/// (`bd10_reencode_luma`) and every chroma divergence is exactly this (port
/// codes flat 512 where C codes a coded 511). This walk mirrors the luma pass
/// on the U and V planes: predict at bd10 (`predict_unit_hbd` on the running
/// bd10 chroma recon), residual/tx/quant at bd10 (`tx_unit_hbd`, plane 1, the
/// derived `uv_tx_type` + the bd10 chroma quant table), then OVERWRITE
/// `chroma_dec` with the bd10 levels/eob. Gated to complete-SB, in-envelope
/// trees (`bd10_tree_supported`, which now also rejects CfL / directional-uv-
/// with-edge-filter); flat-chroma content (gradient/uniform) re-encodes to the
/// SAME zero-coefficient result, so bd8 and the existing bd10 gate cells stay
/// byte-unchanged. The stored u8 recon in `chroma_dec` is inert (the walk only
/// copies it into the u8 chroma plane, which no `chroma_dec` block reads).
#[allow(clippy::too_many_arguments)]
pub(super) fn bd10_reencode_chroma(
    stop: &dyn enough::Stop,
    all_trees: &mut [crate::partition::PartitionTree],
    uv_trellis_rates: Option<&[Bd10UvTrellisRates]>,
    sb_cols: usize,
    sb_size: usize,
    // ISSUE #18: see the luma twin. Chroma's `UnitGeom` here is built with
    // `ss: 0` over the CHROMA plane's own dims, so the TileMi handed down is
    // derived in that same domain (`sb_size / 2`, `cframe_*`) rather than
    // converted with `ss` the way the funnel does it.
    tile_grid: &crate::entropy::obu::TileGrid,
    w: usize,
    h: usize,
    // The 10-bit CHROMA source, padded to the SB-EXTENT chroma stride
    // (`chroma_width(ceil(w/sb)*sb)`) with the right edge replicated — the
    // shape C's picture buffers hold after `generate_padding16_bit`, and the
    // shape the funnel's `padded_chroma10` builds for the same reason: at an
    // `acw` stride a right-straddle TU's residual gather wraps into the next
    // row's real samples instead of reading the replicated edge.
    u_src10: &[u16],
    v_src10: &[u16],
    cstride: usize,
    // The frame's 10-bit LUMA recon from `bd10_reencode_luma` — the SB-EXTENT
    // canvas at stride `y_stride`, not the cropped `w*h`. It is the CfL AC
    // source for UV_CFL_PRED leaves, and `cfl_ac_from_frame_recon_hbd` reads
    // `max(bh, 8)` rows from the block origin, which straddles on a partial SB.
    y_recon10: &[u16],
    y_stride: usize,
    // Frame-level chroma qindex (== base_qindex) — sources ONLY the coeff-rate
    // context (`cfc`), which C builds once per frame from base_qindex (never
    // per plane). The per-plane quant TABLES use qindex_u/qindex_v below.
    chroma_qindex: u8,
    // [SVT_HDR_MODE] per-plane chroma quant qindex = base_qindex + the FH
    // u_ac/v_ac delta (chroma_q.rs / pipeline qindex_u/qindex_v). C dequantizes
    // chroma with the signaled per-plane deltas (separate_uv_delta_q=1), and the
    // bd8 walk already quantizes U/V at these qindices — the bd10 chroma
    // re-encode MUST too, or a small residual that survives at the finer plane
    // qindex is dropped at base (the diag q5 Cr off-by-one: V_PRED predicts the
    // no-neighbour default 511, source is flat 512, so +1/px; at qindex_v it
    // codes, at base it rounds to 0 -> the port codes 511 where C codes 512).
    // Using base for both also DESYNCS the port's own chroma recon from its
    // signaled bitstream (the decoder dequantizes at qindex_v). Mainline: both
    // == base_qindex (all FH chroma deltas 0) -> byte-inert.
    qindex_u: u8,
    qindex_v: u8,
    rdoq_level: u8,
    lambda: u64,
    // C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    // weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    allintra_rd_mult: bool,
    // Ratchet-fork frame — arms the encode-pass chroma light-RDOQ
    // (`light_rdoq` does not exist in mainline svt-av1).
    hdr_fork: bool,
    // C `static_config.noise_norm_strength` — see `Bd10ChromaFrame`.
    noise_norm_strength: u8,
    // C `scs->allintra` proper — see `bd10_reencode_luma`.
    allintra: bool,
    // C `ctx->rate_est_ctrls.update_skip_ctx_dc_sign_ctx` — derives a real
    // `(txb_skip_ctx, dc_sign_ctx)` per chroma TU through the
    // `cb_`/`cr_dc_sign_level_coeff_na` neighbour arrays
    // (full_loop.c:2286-2296). TRUE on the video arm (`rate_est_level` is a
    // flat 1 there, enc_mode_config.c:8942), so the hardcoded `0,0` this
    // pass used to feed `optimize_b` was wrong on every video frame.
    real_coeff_ctx: bool,
    edge_filter: bool,
    bd: u8,
    // [SVT_HDR_MODE] per-plane QM levels [U, V] (15 = off). C derives them
    // separately via `aom_get_qmlevel(base_qindex + delta_q_ac[plane], ...)`
    // (md_config_process.c:271-279), so they can differ between Cb and Cr —
    // the fork's chroma path gives Cb a +12 delta.
    qm_uv: [u8; 2],
    qmpsnr_encode: bool,
    // [SVT_HDR_MODE] fork loop_filter_sharpness (static_config.sharpness). 0 in
    // mainline → byte-identical to build_quant_table_bd. C applies the same
    // qzbin/qround sharpening to the chroma quantizer rows (u/v_zbin/round).
    sharpness: i8,
    // The DPB's reference pictures, whose 10-bit twin the INTER arm predicts
    // from. `None` on a key frame.
    inter_refs: Option<&[Option<&crate::picture::PaddedRef>; 8]>,
    // The frame's MD-rate context — see `bd10_reencode_luma`'s `frame_cdfs`.
    frame_cdfs: Option<&crate::port_frame_cdf::FrameCdfs>,
    // IN: the luma pass's committed-skip leaf set — C's `md_skip_blk` zeroes
    // the chroma TUs too (coding_loop.c:464) when MD committed the block as
    // skip, so those leaves must not re-quantize chroma either.
    committed_skip: &alloc::collections::BTreeSet<(u32, u32)>,
    // Signaled per-SB delta-q plan plus the frame chroma AC deltas. C forms
    // each plane's block qindex from the SB qindex when delta-q is signaled.
    sb_qindex_plan: Option<&[u8]>,
    fh_delta_q_present: bool,
    chroma_ac_deltas: (i8, i8),
    // Per-SB encode-pass lambda — see `bd10_reencode_luma`'s `sb_lambda10`.
    // C hands the chroma quantizer the same `full_lambda_md[EB_10_BIT_MD]`
    // (coding_loop.c:517/564), per-SB like the luma value.
    sb_lambda10: Option<&[crate::pd0::SbInterLambda]>,
    // C active-EncDec SSIM/IQ/MS-SSIM block rdmult input — same leaf lambda
    // as the luma walk, applied to both chroma planes.
    ssim_rdmult: Option<&crate::tune::SsimRdmult>,
    // Per-SB `rdoq_ctrls->enabled` — see `bd10_reencode_luma`'s
    // `sb_enc_rdoq`. The chroma quantize gates on the same per-SB row
    // (coding_loop.c's chroma TU loop reads `ctx->rdoq_ctrls` too).
    sb_enc_rdoq: Option<&[bool]>,
) -> crate::EncodeResult<(alloc::vec::Vec<u16>, alloc::vec::Vec<u16>)> {
    let default_fc;
    let default_cfc;
    let (fc, cfc): (
        &crate::entropy::context::FrameContext,
        &crate::entropy::coeff_c::CoeffFc,
    ) = if let Some(prev) = frame_cdfs {
        (&prev.fc, &prev.coeff)
    } else {
        default_fc = crate::entropy::context::FrameContext::new_default();
        default_cfc = crate::entropy::coeff_c::CoeffFc::default_for_qindex(chroma_qindex);
        (&default_fc, &default_cfc)
    };
    let rates = crate::leaf_funnel::build_md_rates(fc, cfc);
    // Per-plane chroma quant tables (== each other, and == the old single
    // base-qindex table, whenever the FH chroma deltas are 0 -> mainline inert).
    let mut qt_u = crate::quant::build_quant_table_bd_sharp(qindex_u, bd, sharpness);
    qt_u.qm_level = qm_uv[0];
    qt_u.qmpsnr = qmpsnr_encode;
    qt_u.allintra = allintra;
    let mut qt_v = crate::quant::build_quant_table_bd_sharp(qindex_v, bd, sharpness);
    qt_v.qm_level = qm_uv[1];
    qt_v.qmpsnr = qmpsnr_encode;
    qt_v.allintra = allintra;
    let (cframe_w, cframe_h) = (w / 2, h / 2);
    // SB-extent-sized AND SB-extent-strided (`cstride`) — the chroma twin of
    // the luma canvas above (and of `fun_u_recon` / `fun_v_recon` in the
    // funnel). The caller row-gathers the in-frame `acw` columns.
    let ext_cbuf = (w.div_ceil(sb_size) * sb_size / 2) * (h.div_ceil(sb_size) * sb_size / 2);
    // Seeded with the 10-bit DC default like the luma canvas above (and like
    // the funnel's `fun_u_recon` / `fun_v_recon`, which are 128u8) — see the
    // note there for why 0 is wrong once the buffer is SB-extent-sized.
    let seed: u16 = 128u16 << (bd - 8);
    let mut recon10_u = svtav1_types::try_vec![seed; ext_cbuf]?;
    let mut recon10_v = svtav1_types::try_vec![seed; ext_cbuf]?;
    // The chroma twin of the luma pass's grid: `get_filt_type(xd, 1)` reads the
    // neighbour UV modes, and this pass passed a hardcoded 0 for the same
    // reason and with the same consequence -- a directional UV leaf under the
    // sequence header's edge filter dropped the whole frame out of the
    // re-encode. Sized on LUMA coordinates because the walk carries those.
    let mut mode_neighbors = Bd10ModeNeighbors::new(cframe_w * 2, cframe_h * 2)?;
    // Per-plane coefficient-context grids — C's `cb_`/`cr_dc_sign_level_
    // coeff_na`, indexed in chroma 4x4 units (chroma px / 4). Only read when
    // `real_coeff_ctx`; allocated unconditionally so `enter_sb` stays cheap.
    let mut coeff_neighbors_u = Bd10CoeffNeighbors::new(cframe_w, cframe_h)?;
    let mut coeff_neighbors_v = Bd10CoeffNeighbors::new(cframe_w, cframe_h)?;
    // The committed mode-info grid `inter_chroma_4xn_pred` reads for a sub-8
    // leaf's covered cells — the MD funnel stamps `commit_leaf`'s; this pass
    // rebuilds it from the committed trees (`stamp_inter_mi_grid`). Built only
    // when the frame can carry inter leaves (the chroma post-pass's INTER arm
    // is what reads it).
    let mi_stride = w / 4;
    let mut mi_grid =
        svtav1_types::try_vec![crate::intrabc_mvp::MvpMiEntry::default(); mi_stride * (h / 4)]?;
    if inter_refs.is_some() {
        for (sb_idx, tree) in all_trees.iter().enumerate() {
            let sb_col = sb_idx % sb_cols;
            let sb_row = sb_idx / sb_cols;
            stamp_inter_mi_grid(
                tree,
                sb_col * sb_size,
                sb_row * sb_size,
                svtav1_types::partition::PartitionType::None as u8,
                &mut mi_grid,
                mi_stride,
                w,
                h,
            );
        }
    }
    for (sb_idx, tree) in all_trees.iter_mut().enumerate() {
        let sb_col = sb_idx % sb_cols;
        let sb_row = sb_idx / sb_cols;
        // The grid is LUMA-indexed, so it takes the LUMA tile bounds.
        let tile_mi_l =
            tile_grid.tile_mi_for_sb(sb_row, sb_col, sb_size, cframe_w * 2, cframe_h * 2);
        // Same signaled block-qindex selection as the luma pass. C applies
        // the plane AC delta to that block qindex when delta-q is signaled;
        // without delta-q every SB uses the frame's per-plane qindex.
        let sb_base_q = if fh_delta_q_present {
            sb_qindex_plan.map_or(chroma_qindex, |plan| plan[sb_idx])
        } else {
            chroma_qindex
        };
        let (sb_qindex_u, sb_qindex_v) = if fh_delta_q_present {
            (
                (i32::from(sb_base_q) + i32::from(chroma_ac_deltas.0)).clamp(0, 255) as u8,
                (i32::from(sb_base_q) + i32::from(chroma_ac_deltas.1)).clamp(0, 255) as u8,
            )
        } else {
            (qindex_u, qindex_v)
        };
        let mut qt_sb_u;
        let mut qt_sb_v;
        let (qt_for_u, qt_for_v) = if (sb_qindex_u, sb_qindex_v) == (qindex_u, qindex_v) {
            (&qt_u, &qt_v)
        } else {
            qt_sb_u = crate::quant::build_quant_table_bd_sharp(sb_qindex_u, bd, sharpness);
            qt_sb_u.qm_level = qm_uv[0];
            qt_sb_u.qmpsnr = qmpsnr_encode;
            qt_sb_u.allintra = allintra;
            qt_sb_v = crate::quant::build_quant_table_bd_sharp(sb_qindex_v, bd, sharpness);
            qt_sb_v.qm_level = qm_uv[1];
            qt_sb_v.qmpsnr = qmpsnr_encode;
            qt_sb_v.allintra = allintra;
            (&qt_sb_u, &qt_sb_v)
        };
        let cfg = Bd10ChromaFrame {
            stop,
            trellis_rates: uv_trellis_rates.map(|rates| &rates[sb_idx]),
            sb_mi_size: sb_size / 4,
            u_src10,
            v_src10,
            cstride,
            y_recon10,
            y_stride,
            qt_u: qt_for_u,
            qt_v: qt_for_v,
            sharpness,
            allintra_rd_mult,
            hdr_fork,
            noise_norm_strength,
            rates: &rates,
            real_coeff_ctx,
            edge_filter,
            cframe_w,
            cframe_h,
            bd,
            qm_uv,
            ssim_rdmult,
            lossless: sb_qindex_u == 0 && sb_qindex_v == 0,
            inter_refs,
            mi_grid: &mi_grid,
            mi_stride,
            committed_skip,
        };
        mode_neighbors.enter_sb(sb_col * sb_size, sb_row * sb_size, sb_size, tile_mi_l);
        if real_coeff_ctx {
            // Chroma-domain tile bounds: the coeff grids index chroma 4x4
            // units, so the SB span is `sb_size / 2` px.
            let tile_mi_c =
                tile_grid.tile_mi_for_sb(sb_row, sb_col, sb_size / 2, cframe_w, cframe_h);
            let (cx0, cy0, csz) = (sb_col * sb_size / 2, sb_row * sb_size / 2, sb_size / 2);
            coeff_neighbors_u.enter_sb(cx0, cy0, csz, tile_mi_c);
            coeff_neighbors_v.enter_sb(cx0, cy0, csz, tile_mi_c);
        }
        // Per-SB `full_lambda_md[EB_10_BIT_MD]` — same value the luma pass
        // resolved for this SB.
        let lambda = sb_lambda10.map_or(lambda, |m| u64::from(m[sb_idx].full_10bit));
        // Same per-SB `rdoq_ctrls->enabled` the luma pass applied.
        let rdoq_level = if sb_enc_rdoq.map_or(true, |m| m[sb_idx]) {
            rdoq_level
        } else {
            0
        };
        let sb = Bd10Sb {
            rdoq_level,
            lambda,
            tile_mi: tile_mi_l,
        };
        bd10_reencode_chroma_node(
            &cfg,
            sb,
            tree,
            sb_col * sb_size,
            sb_row * sb_size,
            &mut recon10_u,
            &mut recon10_v,
            &mut coeff_neighbors_u,
            &mut coeff_neighbors_v,
            &mut mode_neighbors,
            svtav1_types::partition::PartitionType::None,
            None,
        )?;
    }
    // The frame's true 10-bit CHROMA recon — the post-MD canvas the bd10
    // post-filter chain (deblock -> CDEF search -> LR search) reads, the
    // chroma twin of `bd10_reencode_luma`'s return. C keeps the same thing
    // in the 16-bit recon picture (`svt_aom_get_recon_pic(.., is_16bit)`).
    Ok((recon10_u, recon10_v))
}

/// Re-encode ONE chroma plane's leaf at bd10: predict -> residual/tx/quant ->
/// recon, writing the bd10 recon back into `recon10` for neighbour prediction.
/// Returns `(qcoeff raster, eob, u8-recon)`. `uv_tt`/geom/edge params mirror the
/// walk's chroma coding (`write_chroma_txb`, `uv_tx_type`). The u8 recon is a
/// sane truncation (`>> (bd-8)`) — it is inert (see `bd10_reencode_chroma`).
#[allow(clippy::too_many_arguments)]
/// How a chroma leaf's prediction is produced — the three arms are
/// EXCLUSIVE in C, and the old `(uv_mode, uv_angle_delta, cfl, inter_pred)`
/// parameter set let a caller silently pass both an intra mode and an
/// `inter_pred`/`cfl` payload (the mode fields were then ignored).
enum ChromaPred<'a> {
    /// Intra prediction from the leaf's `uv_mode`/`uv_angle_delta`.
    Intra { uv_mode: u8, uv_angle_delta: i8 },
    /// UV_CFL_PRED — DC base + alpha; `predict_unit_hbd` runs at mode 0
    /// (`cfl_prediction` regenerates DC, full_loop.c:3798-3801).
    Cfl {
        ac_luma_q3: &'a [i16],
        alpha_q3: i32,
    },
    /// Inter — the caller already motion-compensated this plane from the
    /// 10-bit reference; no intra prediction runs (C codes no `uv_mode` on
    /// an inter block, so running one would price a mode the stream does
    /// not describe).
    Inter(&'a [u16]),
}

fn bd10_reencode_chroma_plane(
    cfg: &Bd10ChromaFrame<'_>,
    sb: Bd10Sb,
    recon10: &mut [u16],
    src10: &[u16],
    cx: usize,
    cy: usize,
    cw: usize,
    ch: usize,
    uv_tt: usize,
    geom: &crate::leaf_funnel::UnitGeom,
    // C `get_filt_type(xd, 1)`. Was a hardcoded 0 — only right with the edge
    // filter off, which is why the frame gate rejected directional UV leaves.
    filt_type: i32,
    qt: &crate::quant::QuantTable,
    qm_level: u8,
    // The per-TU `(txb_skip_ctx, dc_sign_ctx)` RDOQ contexts — C's
    // `get_txb_ctx(COMPONENT_CHROMA, ..)` output (full_loop.c:2286-2296) or
    // `0,0` when `update_skip_ctx_dc_sign_ctx` is off.
    txb_ctx: (usize, usize),
    plane_idx: usize,
    pred_sel: ChromaPred<'_>,
) -> crate::EncodeResult<(Vec<i32>, u16, Vec<u8>, u8)> {
    let Bd10ChromaFrame {
        cstride,
        edge_filter,
        allintra_rd_mult,
        hdr_fork,
        noise_norm_strength,
        rates,
        bd,
        ..
    } = *cfg;
    let Bd10Sb {
        rdoq_level, lambda, ..
    } = sb;
    crate::stop_check(cfg.stop)?;
    let mut pred = svtav1_types::try_vec![0u16; cw * ch]?;
    match pred_sel {
        ChromaPred::Inter(p) => {
            // An INTER leaf: the caller already motion-compensated this
            // plane from the 10-bit reference. Everything below the
            // prediction is shared.
            pred.copy_from_slice(&p[..cw * ch]);
        }
        ChromaPred::Intra { .. } | ChromaPred::Cfl { .. } => {
            let (mode, angle) = match pred_sel {
                ChromaPred::Intra {
                    uv_mode,
                    uv_angle_delta,
                } => (uv_mode, uv_angle_delta),
                // CFL: the DC base is predicted at UV_DC_PRED.
                ChromaPred::Cfl { .. } => (0, 0),
                ChromaPred::Inter(_) => unreachable!(),
            };
            crate::leaf_funnel::predict_unit_hbd(
                recon10,
                cstride,
                cx,
                cy,
                cw,
                ch,
                mode,
                angle,
                crate::leaf_funnel::FI_NONE,
                geom,
                edge_filter,
                filt_type,
                &mut pred,
                bd,
            );
            if let ChromaPred::Cfl {
                ac_luma_q3,
                alpha_q3,
            } = pred_sel
            {
                let mut dc = svtav1_types::try_with_capacity!(pred.len())?;
                dc.extend_from_slice(&pred);
                svtav1_dsp::hbd::cfl_predict_hbd(
                    ac_luma_q3, &dc, cw, &mut pred, cw, alpha_q3, bd, cw, ch,
                );
            }
        }
    }
    let src_off = cy * cstride + cx;
    let out = crate::leaf_funnel::try_tx_unit_hbd_gated(
        false, // This level-only post-pass currently accepts only lossy depth-0 trees.
        src10,
        cstride,
        src_off,
        &pred,
        cw,
        0,
        cw,
        ch,
        uv_tt,
        1, // chroma plane
        txb_ctx.0,
        txb_ctx.1,
        qt,
        rdoq_level,
        lambda,
        cfg.sharpness,
        // C gates the sharp-tx arm on `plane == 0` (full_loop.c:1275) —
        // chroma can never fire it, so `false` is the exact value here.
        false,
        allintra_rd_mult,
        // C `pred_mode >= NEARESTMV` — an inter leaf reached here iff the
        // caller supplied the MC prediction.
        matches!(pred_sel, ChromaPred::Inter(_)),
        rates,
        rdoq_level != 0,
        bd,
        qm_level,
        None, // level-only re-encode: no RD terms
        crate::leaf_funnel::TxGate {
            hbd_rdoq_rates: cfg
                .trellis_rates
                .and_then(|rates| rates.for_dimensions(cw, ch)),
            enc_pass: hdr_fork,
            hdr_fork,
            noise_norm_strength,
            ..crate::leaf_funnel::TxGate::default()
        },
    )?;
    #[cfg(feature = "std")]
    if let Ok(pin) = crate::dbgenv::raw_var("SVTAV1_QLEV_XY") {
        let fire = pin.trim() == "all" || pin.trim() == alloc::format!("{},{}", cx * 2, cy * 2);
        if fire {
            std::eprintln!(
                "PQLEV10C org=({},{}) plane={} {}x{} tt={} tsc={} dsc={} lam={} rdm={} sharp={} pre_eob={} light={} rdoq={} qm={} eob={}",
                cx * 2,
                cy * 2,
                plane_idx,
                cw,
                ch,
                uv_tt,
                txb_ctx.0,
                txb_ctx.1,
                lambda,
                out.rdoq_rdmult,
                cfg.sharpness,
                out.pre_trellis_eob,
                out.light_rdoq,
                rdoq_level,
                qm_level,
                out.eob,
            );
        }
    }
    // Straddle clip — see the luma twin in `bd10_reencode_node`. A no-op
    // wherever `cx + cw <= cstride`.
    let cwr = cw.min(cstride.saturating_sub(cx));
    for r in 0..ch {
        let drow = (cy + r) * cstride + cx;
        recon10[drow..drow + cwr].copy_from_slice(&out.recon[r * cw..r * cw + cwr]);
    }
    let shift = (bd - 8) as u32;
    let mut rec_u8 = svtav1_types::try_with_capacity!(out.recon.len())?;
    rec_u8.extend(out.recon.iter().map(|&s| (s >> shift).min(255) as u8));
    Ok((out.qcoeff, out.eob, rec_u8, out.cul))
}

/// The chroma half of the `skip_mode` contract — see the luma twin in
/// `bd10_reencode_node`. The decoder reads no residual for the leaf, so the
/// plane's reconstruction is its motion-compensated prediction and the coded
/// state is all-zero; re-quantizing here would emit coefficients the decoder
/// never reads.
fn bd10_chroma_skip_plane(
    recon10: &mut [u16],
    cstride: usize,
    cx: usize,
    cy: usize,
    cw: usize,
    ch: usize,
    inter_pred: &[u16],
    bd: u8,
) -> (alloc::vec::Vec<i32>, u16, alloc::vec::Vec<u8>, u8) {
    let cwr = cw.min(cstride.saturating_sub(cx));
    for r in 0..ch {
        let drow = (cy + r) * cstride + cx;
        if drow + cwr <= recon10.len() {
            recon10[drow..drow + cwr].copy_from_slice(&inter_pred[r * cw..r * cw + cwr]);
        }
    }
    let shift = (bd - 8) as u32;
    let rec_u8 = inter_pred[..cw * ch]
        .iter()
        .map(|&s| (s >> shift).min(255) as u8)
        .collect();
    (alloc::vec![0i32; cw * ch], 0, rec_u8, 0)
}

#[allow(clippy::too_many_arguments)]
fn bd10_reencode_chroma_node(
    cfg: &Bd10ChromaFrame<'_>,
    sb: Bd10Sb,
    tree: &mut crate::partition::PartitionTree,
    x: usize,
    y: usize,
    recon10_u: &mut [u16],
    recon10_v: &mut [u16],
    coeff_neighbors_u: &mut Bd10CoeffNeighbors,
    coeff_neighbors_v: &mut Bd10CoeffNeighbors,
    // The neighbour MODE grid `get_filt_type(xd, 1)` reads.
    mode_neighbors: &mut Bd10ModeNeighbors,
    // The leaf's parent partition type, selecting the has_top_right /
    // has_bottom_left table row — the decoder reads the LUMA partition the
    // chroma block was coded under (`xd->mi[0]->partition`), so this mirrors
    // `bd10_reencode_node`'s threading exactly.
    parent_partition: svtav1_types::partition::PartitionType,
    mut saved_chroma: Option<&mut Vec<SavedChroma>>,
) -> crate::EncodeResult<()> {
    let Bd10ChromaFrame {
        sb_mi_size,
        u_src10,
        v_src10,
        cstride,
        y_recon10,
        y_stride,
        qt_u,
        qt_v,
        real_coeff_ctx,
        cframe_w,
        cframe_h,
        bd,
        qm_uv,
        lossless,
        inter_refs,
        mi_grid,
        mi_stride,
        committed_skip,
        ..
    } = *cfg;
    let Bd10Sb { tile_mi, .. } = sb;
    use crate::partition::PartitionTree as Tr;
    use crate::partition::PartitionType as PT;
    match tree {
        Tr::Leaf(d) => {
            crate::stop_check(cfg.stop)?;
            let bw = d.width as usize;
            let bh = d.height as usize;
            let sb = Bd10Sb {
                lambda: bd10_block_lambda10(cfg.ssim_rdmult, x, y, bw, bh, sb.lambda),
                ..sb
            };
            // Chroma reference? (walk `blk_has_uv`, pipeline.rs). With the
            // min-8x8 luma policy every leaf is a reference; kept for safety.
            let bw_mi = bw / 4;
            let bh_mi = bh / 4;
            let has_uv = ((y / 4) % 2 == 1 || bh_mi.is_multiple_of(2))
                && ((x / 4) % 2 == 1 || bw_mi.is_multiple_of(2));
            if !has_uv {
                if let Some(saved) = saved_chroma {
                    saved.push(SavedChroma::NonOwner);
                }
                return Ok(());
            }
            if let Some(saved) = saved_chroma {
                saved.push(SavedChroma::Owner(d.chroma_dec.take()));
            }
            // Chroma origin/dims — EXACTLY the walk's derivation.
            let cw = bw.max(8) / 2;
            let ch = bh.max(8) / 2;
            let cx = ((x >> 3) << 3) / 2 + if bw >= 8 { (x % 8) / 2 } else { 0 };
            let cy = ((y >> 3) << 3) / 2 + if bh >= 8 { (y % 8) / 2 } else { 0 };
            // UV_CFL_PRED: C's chroma tx_type is forced to DCT_DCT
            // (`cfl_prediction` :3796, `transform_type_uv = DCT_DCT`), and the
            // prediction comes from the 10-bit LUMA recon rather than the
            // chroma neighbours. `uv_tx_type` already maps mode 13 -> DCT_DCT,
            // so only the prediction changes.
            // Inter-classified leaves take the same arm the syntax writer
            // uses (`encode_block_syntax`, pipeline.rs): the decoder derives
            // the chroma tx_type from `tx_type_map` at the luma block origin
            // (`av1_get_tx_type` UV arm, blockd.h:1296-1309) — the coded luma
            // type, gated by the inter ext-tx set for the chroma tx size.
            // Using the intra `uv_tx_type` arm here applied a coded V_DCT DC
            // as a flat DCT_DCT DC, which is exactly the column-structured
            // recon divergence seen against dav1d on inter chroma.
            let uv_tt = if d.is_inter || d.use_intrabc {
                // The decoder derives the chroma type from tx_type_map,
                // which holds the covering luma txb's CODED type: DCT_DCT
                // when that txb coded no coefficients (read_coeffs_txb's
                // all-zero arm, decodetxb.c:148-154) or on lossless
                // (blockd.h:1288). The decision's tx_type can hold a
                // non-DCT search winner on an all-zero luma txb —
                // `inter_uv_tx_type` applies the map semantics.
                let (cover_eob, cover_tt) = if d.tx_depth == 0 {
                    (d.eob, d.tx_type)
                } else {
                    (
                        d.txb_eobs.first().copied().unwrap_or(0),
                        d.txb_tx_types.first().copied().unwrap_or(0),
                    )
                };
                crate::leaf_funnel::inter_uv_tx_type(cover_eob, cover_tt, lossless, cw, ch)
            } else {
                crate::leaf_funnel::uv_tx_type(d.uv_mode, cw, ch)
            };
            let cfl_ac: Option<alloc::vec::Vec<i16>> = if d.uv_mode == 13 {
                let mut ac =
                    svtav1_types::try_vec![0i16; svtav1_dsp::intra_pred::CFL_BUF_LINE * ch.max(1)]?;
                crate::leaf_funnel::cfl_ac_from_frame_recon_hbd(
                    y_recon10, y_stride, x, y, bw, bh, cw, ch, 1, &mut ac,
                );
                Some(ac)
            } else {
                None
            };
            let cfl_u = cfl_ac.as_ref().map(|ac| {
                (
                    &ac[..],
                    crate::leaf_funnel::cfl_idx_to_alpha(d.cfl_alpha_idx, d.cfl_alpha_signs, 0),
                )
            });
            let cfl_v = cfl_ac.as_ref().map(|ac| {
                (
                    &ac[..],
                    crate::leaf_funnel::cfl_idx_to_alpha(d.cfl_alpha_idx, d.cfl_alpha_signs, 1),
                )
            });
            // `UnitGeom` is a LUMA-domain contract: luma mi position, luma
            // block dims, `ss` the plane subsampling, LUMA frame px and a
            // luma-mi tile (predict.rs:14-35), mirroring the MD funnel's
            // `uv_geom` (leaf_funnel/mod.rs) — ROUND_UV-pair-aligned mi and
            // `w.max(8)` pair dims so a sub-8 leaf's chroma unit is the pair.
            // The previous chroma-domain `ss: 0` shim left xr/yd/right_
            // available coincidentally right (they scale linearly) but fed
            // `has_top_right`/`has_bottom_left` the chroma mi coords and a
            // hardcoded `None` partition where the decoder indexes by LUMA
            // mi, the scaled chroma bsize, and the coded partition — so
            // `have_bottom_left`/`have_top_right` were wrong and directional
            // chroma pred fabricated the extended edge the decoder read as
            // real recon. MEASURED: vidyo1 p10 q20, f0 chroma ramp drift
            // growing toward block bottom-left.
            let geom = crate::leaf_funnel::UnitGeom {
                partition: parent_partition,
                mi_row: ((y >> 3) << 3) >> 2,
                mi_col: ((x >> 3) << 3) >> 2,
                bw_px: bw.max(8),
                bh_px: bh.max(8),
                sb_mi_size,
                ss: 1,
                frame_w: cframe_w * 2,
                frame_h: cframe_h * 2,
                tile: tile_mi,
            };
            // THE INTER ARM, chroma half. Built once for both planes because
            // C's chroma prediction is one call with a halved origin over the
            // LUMA block's subpel result — predicting each plane separately
            // would be different arithmetic (see `predict_inter_yuv_hbd`).
            let (inter_u, inter_v) = match d.inter.as_deref() {
                Some(ic) => {
                    let (bw, bh) = (d.width as usize, d.height as usize);
                    // A scratch luma destination: the driver predicts luma and
                    // chroma together, and only the chroma halves are read here
                    // (the luma pass already wrote its own).
                    let mut y_scratch = alloc::vec![0u16; bw * bh];
                    let mut u = alloc::vec![0u16; cw * ch];
                    let mut v = alloc::vec![0u16; cw * ch];
                    // A sub-8 luma block's chroma covers the parent 8x8 and C
                    // stitches it from the covered cells' own MVs
                    // (`inter_chroma_4xn_pred`), exactly like the MD funnel's
                    // `predict_inter_chroma_sub8` — the luma-shaped leaf arm
                    // would predict `bw/2 x bh/2` at this block's own origin,
                    // which is neither the right area nor the right motion.
                    let sub8 = bw < 8 || bh < 8;
                    predict_inter_leaf_hbd_any(
                        inter_refs.expect(
                            "an inter leaf reached the bd10 chroma re-encode on a frame with no DPB",
                        ),
                        ic,
                        x,
                        y,
                        bw,
                        bh,
                        sb_mi_size * 4,
                        cframe_w * 2,
                        cframe_h * 2,
                        bd,
                        !sub8,
                        &mut y_scratch,
                        bw,
                        &mut u,
                        &mut v,
                        cw,
                    );
                    if sub8 {
                        // `inter_chroma_4xn_pred` is uni-prediction only —
                        // C asserts `!is_compound` on the sub-8 arm and the
                        // funnel's `allow_bipred` rejects 4-wide/4-tall
                        // blocks, so a compound sub-8 leaf cannot be
                        // committed.
                        debug_assert!(
                            ic.ref_frame[1] <= 0,
                            "a compound sub-8 inter leaf reached the bd10 chroma re-encode"
                        );
                        crate::inter_md_arm::predict_inter_chroma_sub8_hbd(
                            inter_refs.expect(
                                "an inter leaf reached the bd10 chroma re-encode on a frame \
                                 with no DPB",
                            ),
                            mi_grid,
                            mi_stride as i32,
                            x,
                            y,
                            bw,
                            bh,
                            ic.ref_frame[0],
                            ic.mv[0],
                            ic.interp_filters,
                            sb_mi_size * 4,
                            cframe_w * 2,
                            cframe_h * 2,
                            bd,
                            &mut u,
                            &mut v,
                            cw,
                        );
                    } else {
                        // OBMC's chroma blend, matching the luma walk's.
                        // `motion_mode` is only signaled for >=8x8 blocks, so
                        // the sub-8 arm above can never be an OBMC leaf.
                        apply_obmc_hbd_postpass(
                            inter_refs.expect(
                                "an inter leaf reached the bd10 chroma re-encode on a frame \
                                 with no DPB",
                            ),
                            mi_grid,
                            mi_stride,
                            ic,
                            x,
                            y,
                            bw,
                            bh,
                            sb_mi_size * 4,
                            cframe_w * 2,
                            cframe_h * 2,
                            bd,
                            &mut [],
                            0,
                            &mut u,
                            &mut v,
                            cw,
                        );
                    }
                    (Some(u), Some(v))
                }
                None => (None, None),
            };
            // `skip_mode` OR C's `md_skip_blk`: the funnel committed the
            // inter leaf all-zero, so the encode pass zeroes the chroma TUs
            // without quantizing (coding_loop.c:464).
            let forced_zero = d.inter.is_some()
                && (d.inter.as_deref().is_some_and(|ic| ic.skip_mode)
                    || committed_skip.contains(&(x as u32, y as u32)));
            // C derives the chroma TU's `(txb_skip_ctx, dc_sign_ctx)` from
            // the plane's own coeff NA right before its quantize
            // (full_loop.c:2286-2296, and the Cr twin below); a
            // `forced_zero` leaf writes cul=0 like the luma skip arm.
            let u_ctx = if real_coeff_ctx && !forced_zero {
                coeff_neighbors_u.contexts(cx, cy, cw, ch, cw, ch, 1)
            } else {
                (0, 0)
            };
            let (u_q, u_eob, u_rec, u_cul) = if forced_zero {
                bd10_chroma_skip_plane(
                    recon10_u,
                    cstride,
                    cx,
                    cy,
                    cw,
                    ch,
                    inter_u.as_deref().expect("a skip_mode leaf is inter"),
                    bd,
                )
            } else {
                bd10_reencode_chroma_plane(
                    cfg,
                    sb,
                    recon10_u,
                    u_src10,
                    cx,
                    cy,
                    cw,
                    ch,
                    uv_tt,
                    &geom,
                    mode_neighbors.filt_type_uv(x, y),
                    qt_u,
                    qm_uv[0],
                    u_ctx,
                    1,
                    if let Some(p) = inter_u.as_deref() {
                        ChromaPred::Inter(p)
                    } else if let Some((ac, alpha_q3)) = cfl_u {
                        ChromaPred::Cfl {
                            ac_luma_q3: ac,
                            alpha_q3,
                        }
                    } else {
                        ChromaPred::Intra {
                            uv_mode: d.uv_mode,
                            uv_angle_delta: d.uv_angle_delta,
                        }
                    },
                )?
            };
            if real_coeff_ctx {
                coeff_neighbors_u.record(cx, cy, cw, ch, u_cul);
            }
            let v_ctx = if real_coeff_ctx && !forced_zero {
                coeff_neighbors_v.contexts(cx, cy, cw, ch, cw, ch, 1)
            } else {
                (0, 0)
            };
            let (v_q, v_eob, v_rec, v_cul) = if forced_zero {
                bd10_chroma_skip_plane(
                    recon10_v,
                    cstride,
                    cx,
                    cy,
                    cw,
                    ch,
                    inter_v.as_deref().expect("a skip_mode leaf is inter"),
                    bd,
                )
            } else {
                bd10_reencode_chroma_plane(
                    cfg,
                    sb,
                    recon10_v,
                    v_src10,
                    cx,
                    cy,
                    cw,
                    ch,
                    uv_tt,
                    &geom,
                    mode_neighbors.filt_type_uv(x, y),
                    qt_v,
                    qm_uv[1],
                    v_ctx,
                    2,
                    if let Some(p) = inter_v.as_deref() {
                        ChromaPred::Inter(p)
                    } else if let Some((ac, alpha_q3)) = cfl_v {
                        ChromaPred::Cfl {
                            ac_luma_q3: ac,
                            alpha_q3,
                        }
                    } else {
                        ChromaPred::Intra {
                            uv_mode: d.uv_mode,
                            uv_angle_delta: d.uv_angle_delta,
                        }
                    },
                )?
            };
            if real_coeff_ctx {
                coeff_neighbors_v.record(cx, cy, cw, ch, v_cul);
            }
            d.chroma_dec = Some((u_q, v_q, u_eob, v_eob, u_rec, v_rec));
            mode_neighbors.record(
                x,
                y,
                bw,
                bh,
                if d.inter.is_some() { 0 } else { d.intra_mode },
                if d.inter.is_some() { 0 } else { d.uv_mode },
            );
        }
        Tr::Split {
            partition_type,
            width,
            height,
            children,
        } => {
            let nw = *width as usize;
            let nh = *height as usize;
            let hw = nw / 2;
            let hh = nh / 2;
            let qw = nw / 4;
            let qh = nh / 4;
            // Identical child-origin derivation to the luma twin — see the long
            // note in `bd10_reencode_node`. `x`/`y` here are LUMA coordinates
            // (the chroma origin is derived per leaf), so the in-frame test uses
            // the LUMA frame extent, which is `cframe_* * 2`.
            let (lframe_w, lframe_h) = (cframe_w * 2, cframe_h * 2);
            let mut recurse = |child: &mut crate::partition::PartitionTree, cx, cy| {
                bd10_reencode_chroma_node(
                    cfg,
                    // Children share the superblock — same lambda/rdoq/tile
                    // scope (issue #18).
                    sb,
                    child,
                    cx,
                    cy,
                    recon10_u,
                    recon10_v,
                    coeff_neighbors_u,
                    coeff_neighbors_v,
                    mode_neighbors,
                    match partition_type {
                        PT::VertA => svtav1_types::partition::PartitionType::VertA,
                        PT::VertB => svtav1_types::partition::PartitionType::VertB,
                        _ => svtav1_types::partition::PartitionType::None,
                    },
                    saved_chroma.as_deref_mut(),
                )
            };
            match *partition_type {
                PT::Split => {
                    let mut ci = 0usize;
                    for i in 0..4usize {
                        let cx = x + (i & 1) * hw;
                        let cy = y + (i >> 1) * hh;
                        if cx >= lframe_w || cy >= lframe_h {
                            continue;
                        }
                        recurse(&mut children[ci], cx, cy)?;
                        ci += 1;
                    }
                    debug_assert_eq!(
                        ci,
                        children.len(),
                        "bd10 chroma reencode: in-frame quadrant count must equal the packed \
                         child count"
                    );
                }
                PT::Horz => {
                    let (first, rest) = children.split_at_mut(1);
                    recurse(&mut first[0], x, y)?;
                    if let Some(bot) = rest.first_mut() {
                        recurse(bot, x, y + hh)?;
                    }
                }
                PT::Vert => {
                    let (first, rest) = children.split_at_mut(1);
                    recurse(&mut first[0], x, y)?;
                    if let Some(right) = rest.first_mut() {
                        recurse(right, x + hw, y)?;
                    }
                }
                ext => {
                    let offs: &[(usize, usize)] = match ext {
                        PT::HorzA => &[(0, 0), (hw, 0), (0, hh)],
                        PT::HorzB => &[(0, 0), (0, hh), (hw, hh)],
                        PT::VertA => &[(0, 0), (0, hh), (hw, 0)],
                        PT::VertB => &[(0, 0), (hw, 0), (hw, hh)],
                        PT::Horz4 => &[(0, 0), (0, qh), (0, 2 * qh), (0, 3 * qh)],
                        PT::Vert4 => &[(0, 0), (qw, 0), (2 * qw, 0), (3 * qw, 0)],
                        other => panic!("bd10 chroma reencode: unsupported partition {other:?}"),
                    };
                    for (child, &(dx, dy)) in children.iter_mut().zip(offs) {
                        recurse(child, x + dx, y + dy)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// The `tx_depth > 0` arm of the luma re-encode — C `perform_tx_partitioning`
/// (product_coding_loop.c:5282-5420) at a committed depth, levels only.
///
/// It used to be an `assert_eq!(d.tx_depth, 0)`, and that assert is what kept a
/// 10-bit VIDEO frame out of the post-pass: the transform-size search is on at
/// preset 6, so a single depth-1 leaf in one superblock dropped the whole frame.
///
/// Two things it does that the depth-0 arm does not:
///
/// * **INTRA feeds back.** Each TXB predicts from the recon of the TXBs before
///   it inside this block (`predict_unit_overlay_hbd` over a running
///   `dep_recon`), which is why the loop is sequential and why the block's
///   recon is written out only at the end.
/// * **INTER does not.** C predicts the whole block once and every TXB
///   residuals against the same buffer; there is no per-TXB re-prediction.
///
/// The per-TXB tx TYPES are the committed ones (`d.txb_tx_types`) — this pass
/// re-quantizes, it does not re-decide.
#[allow(clippy::too_many_arguments)]
fn bd10_reencode_leaf_txs(
    cfg: &Bd10LumaFrame<'_>,
    sb: Bd10Sb,
    d: &mut crate::partition::BlockDecision,
    x: usize,
    y: usize,
    recon10: &mut [u16],
    coeff_neighbors: &mut Bd10CoeffNeighbors,
    mode_neighbors: &Bd10ModeNeighbors,
    // OUT — see `bd10_reencode_luma`'s `committed_skip`.
    committed_skip: &mut alloc::collections::BTreeSet<(u32, u32)>,
    parent_partition: svtav1_types::partition::PartitionType,
) {
    let Bd10LumaFrame {
        sb_mi_size,
        src10,
        src_stride,
        qt,
        sharpness,
        allintra_rd_mult,
        sharp_tx_active,
        hdr_fork,
        noise_norm_strength,
        rates,
        real_coeff_ctx,
        edge_filter,
        frame_w,
        frame_h,
        bd,
        qm_level,
        inter_refs,
        mi_grid,
        mi_stride,
        ssim_rdmult,
        coded_lossless: _,
    } = *cfg;
    let Bd10Sb {
        rdoq_level,
        lambda,
        tile_mi,
    } = sb;
    // The recon canvas is frame-width — the caller's `stride` was `frame_w`.
    let stride = frame_w;
    let bw = d.width as usize;
    let bh = d.height as usize;
    let lambda = bd10_block_lambda10(ssim_rdmult, x, y, bw, bh, lambda);
    let (txw, txh) = crate::leaf_funnel::txb_dims_at_depth(bw, bh, d.tx_depth);
    let cols = bw / txw;
    let txbs = cols * (bh / txh);
    let geom = crate::leaf_funnel::UnitGeom {
        partition: parent_partition,
        mi_row: y >> 2,
        mi_col: x >> 2,
        bw_px: bw,
        bh_px: bh,
        sb_mi_size,
        ss: 0,
        frame_w,
        frame_h,
        tile: tile_mi,
    };
    let filt_type = mode_neighbors.filt_type_y(x, y);
    // The INTER whole-block prediction, built once (C does the same).
    let inter_pred: Option<alloc::vec::Vec<u16>> = d.inter.as_deref().map(|ic| {
        let mut p = alloc::vec![0u16; bw * bh];
        let refs = inter_refs
            .expect("an inter leaf reached the bd10 TXS re-encode on a frame with no DPB");
        predict_inter_leaf_hbd_any(
            refs,
            ic,
            x,
            y,
            bw,
            bh,
            sb_mi_size * 4,
            frame_w,
            frame_h,
            bd,
            false,
            &mut p,
            bw,
            &mut [],
            &mut [],
            0,
        );
        // OBMC blend on the whole-block prediction, in place — the same
        // neighbour state the depth-0 arm reads (the reconstructed mi grid).
        apply_obmc_hbd_postpass(
            refs,
            mi_grid,
            mi_stride,
            ic,
            x,
            y,
            bw,
            bh,
            sb_mi_size * 4,
            frame_w,
            frame_h,
            bd,
            &mut p,
            bw,
            &mut [],
            &mut [],
            0,
        );
        p
    });
    let mut dep_recon = alloc::vec![0u16; bw * bh];
    // `ed_ctx->md_skip_blk` (coding_loop.c:387): C's encode pass forces every
    // TU's eob to 0 WITHOUT quantizing when MD committed the block as skip —
    // i.e. the funnel's decision carried no coefficients at all. Capture the
    // commitment before clearing the fields.
    let committed_no_coeffs = d.eob == 0
        && d.txb_eobs.iter().all(|&e| e == 0)
        && d.qcoeffs.iter().all(|&v| v == 0)
        && d.chroma_dec
            .as_ref()
            .is_none_or(|(_, _, u_eob, v_eob, _, _)| *u_eob == 0 && *v_eob == 0);
    d.eob = 0;
    d.qcoeffs.clear();
    d.txb_qcoeffs.clear();
    d.txb_eobs.clear();
    let committed_types = core::mem::take(&mut d.txb_tx_types);
    d.txb_tx_types = committed_types.clone();
    // The `skip_mode`/`md_skip_blk` contract of the depth-0 arm, one level
    // down: the decoder reads no txbs for the leaf, so no per-txb levels may
    // be re-quantized into existence. Reconstruct the block as its (inter)
    // prediction and leave the per-txb vectors empty — the writer reads them
    // only for a non-skip block.
    let forced_zero = d.inter.is_some()
        && (d.inter.as_deref().is_some_and(|ic| ic.skip_mode) || committed_no_coeffs);
    if forced_zero {
        committed_skip.insert((x as u32, y as u32));
        dep_recon
            .copy_from_slice(&inter_pred.as_deref().expect("a skip_mode leaf is inter")[..bw * bh]);
        coeff_neighbors.record(x, y, bw, bh, 0);
    } else {
        for txb in 0..txbs {
            let (tx_x, tx_y) = ((txb % cols) * txw, (txb / cols) * txh);
            let mut pred = alloc::vec![0u16; txw * txh];
            match inter_pred.as_ref() {
                Some(p) => {
                    for r in 0..txh {
                        let src0 = (tx_y + r) * bw + tx_x;
                        pred[r * txw..(r + 1) * txw].copy_from_slice(&p[src0..src0 + txw]);
                    }
                }
                None => crate::leaf_funnel::predict_unit_overlay_hbd(
                    recon10,
                    stride,
                    x,
                    y,
                    &dep_recon,
                    bw,
                    bh,
                    tx_x,
                    tx_y,
                    txw,
                    txh,
                    d.intra_mode,
                    d.angle_delta,
                    d.filter_intra_mode,
                    &geom,
                    edge_filter,
                    filt_type,
                    &mut pred,
                    bd,
                ),
            }
            let (tsc, dsc) = if real_coeff_ctx {
                coeff_neighbors.contexts(x + tx_x, y + tx_y, txw, txh, bw, bh, 0)
            } else {
                (0, 0)
            };
            let tt = committed_types.get(txb).copied().unwrap_or(0) as usize;
            let out = crate::leaf_funnel::try_tx_unit_hbd_gated(
                false,
                src10,
                src_stride,
                (y + tx_y) * src_stride + x + tx_x,
                &pred,
                txw,
                0,
                txw,
                txh,
                tt,
                0,
                tsc,
                dsc,
                qt,
                rdoq_level,
                lambda,
                sharpness,
                sharp_tx_active,
                allintra_rd_mult,
                d.inter.as_deref().is_some_and(|ic| ic.mode as usize >= 13),
                rates,
                rdoq_level != 0,
                bd,
                qm_level,
                None,
                crate::leaf_funnel::TxGate {
                    enc_pass: hdr_fork,
                    hdr_fork,
                    noise_norm_strength,
                    ..crate::leaf_funnel::TxGate::default()
                },
            )
            .expect("high-bit-depth transform allocation");
            // SVTAV1_QLEV_XY="x,y" (pixel org): post-pass per-txb dump
            // joining C's QLEV `co=` — the pre-quant coefficients recomputed
            // from the same (src10, pred, tt) triple tx_unit_hbd consumed.
            #[cfg(feature = "std")]
            {
                static XY: std::sync::OnceLock<Option<Option<(usize, usize)>>> =
                    std::sync::OnceLock::new();
                let pin = *XY.get_or_init(|| {
                    let s = crate::dbgenv::raw_var("SVTAV1_QLEV_XY").ok()?;
                    if s.trim() == "all" {
                        return Some(None);
                    }
                    let (a, b) = s.split_once(',')?;
                    Some(Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))
                });
                let fire = match pin {
                    Some(None) => true,
                    Some(Some(p)) => p == (x, y),
                    None => false,
                };
                if fire {
                    let n = txw * txh;
                    let mut res = alloc::vec::Vec::with_capacity(n);
                    for r in 0..txh {
                        let srow = (y + tx_y + r) * src_stride + x + tx_x;
                        for c in 0..txw {
                            res.push((src10[srow + c] as i32 - pred[r * txw + c] as i32) as i16);
                        }
                    }
                    let mut cf = alloc::vec![0i32; n];
                    let c_tx = crate::entropy::coeff_c::tx_size_from_dims(txw, txh);
                    let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch(
                        &res,
                        &mut cf,
                        txw,
                        crate::leaf_funnel::TX_SIZE_FROM_C[c_tx],
                        crate::leaf_funnel::TX_TYPE_FROM_C[tt],
                    );
                    debug_assert!(ok, "fwd txfm {txw}x{txh} type {tt}");
                    let (pw, ph) = (txw.min(32), txh.min(32));
                    let mut co = alloc::vec::Vec::new();
                    for r in 0..ph {
                        for (i, &val) in cf[r * txw..r * txw + pw].iter().enumerate() {
                            if val != 0 {
                                co.push(alloc::format!("{}:{val}", r * pw + i));
                            }
                        }
                    }
                    let nz: alloc::vec::Vec<_> = out
                        .qcoeff
                        .iter()
                        .enumerate()
                        .filter(|&(_, &v)| v != 0)
                        .map(|(i, v)| alloc::format!("{i}:{v}"))
                        .collect();
                    let rdm = out.rdoq_rdmult;
                    std::eprintln!(
                        "PQLEV10 org=({x},{y}) tx=({tx_x},{tx_y}) {txw}x{txh} tt={tt} tsc={tsc} dsc={dsc} lam={lambda} rdm={rdm} sharp={sharpness} pre_eob={} light={} rdoq={rdoq_level} qm={qm_level} eob={} nz=[{}] co=[{}]",
                        out.pre_trellis_eob,
                        out.light_rdoq,
                        out.eob,
                        nz.join(","),
                        co.join(",")
                    );
                }
            }
            coeff_neighbors.record(x + tx_x, y + tx_y, txw, txh, out.cul);
            d.eob += out.eob;
            d.txb_eobs.push(out.eob);
            d.txb_qcoeffs.push(out.qcoeff);
            for r in 0..txh {
                let dst = (tx_y + r) * bw + tx_x;
                dep_recon[dst..dst + txw].copy_from_slice(&out.recon[r * txw..r * txw + txw]);
            }
        }
    }
    // Straddle clip, exactly as the depth-0 arm does.
    let bwr = bw.min(stride.saturating_sub(x));
    for r in 0..bh {
        let drow = (y + r) * stride + x;
        if drow + bwr <= recon10.len() {
            recon10[drow..drow + bwr].copy_from_slice(&dep_recon[r * bw..r * bw + bwr]);
        }
    }
}

#[cfg(test)]
mod tests;
