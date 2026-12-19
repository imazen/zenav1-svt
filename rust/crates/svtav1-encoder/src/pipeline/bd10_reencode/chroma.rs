//! Chroma 10-bit level re-encode pass, split from `bd10_reencode.rs`.

use super::*;

/// Frame-level invariants for the bd10 CHROMA re-encode walk — the luma
/// twin of [`Bd10LumaFrame`]. Plane-indexed fields (`qt`, `qm`, recon and
/// source canvases) are passed per-plane to the leaf helper, which is the
/// only place the two planes diverge.
pub(super) struct Bd10ChromaFrame<'a> {
    pub(super) stop: &'a dyn enough::Stop,
    pub(super) trellis_rates: Option<&'a Bd10UvTrellisRates>,
    /// C `seq_header.sb_mi_size` (16 SB64 / 32 SB128), task #91.
    pub(super) sb_mi_size: usize,
    pub(super) u_src10: &'a [u16],
    pub(super) v_src10: &'a [u16],
    /// Chroma-plane stride of the SB-EXTENT-padded source and recon
    /// canvases (the right edge is replicated so a straddle TU reads edge
    /// samples, not the next row — see `bd10_reencode_chroma`'s `u_src10`).
    pub(super) cstride: usize,
    /// The frame's 10-bit LUMA recon — the CfL AC source for UV_CFL_PRED
    /// leaves (`cfl_ac_from_frame_recon_hbd` reads `max(bh, 8)` rows past
    /// the block origin, which straddles on a partial SB).
    pub(super) y_recon10: &'a [u16],
    pub(super) y_stride: usize,
    /// Per-plane chroma quant tables (base + FH u_ac / v_ac delta). Equal
    /// in mainline (deltas 0) -> byte-inert.
    pub(super) qt_u: &'a crate::quant::QuantTable,
    pub(super) qt_v: &'a crate::quant::QuantTable,
    /// Resolved loop-filter sharpness used both to build the per-plane
    /// tables and as `svt_av1_optimize_b`'s trellis shift input.
    pub(super) sharpness: i8,
    /// C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    /// weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    pub(super) allintra_rd_mult: bool,
    /// Ratchet-fork frame: arms the encode-pass chroma light-RDOQ in the
    /// tx unit (`light_rdoq` does not exist in mainline svt-av1).
    pub(super) hdr_fork: bool,
    /// C `static_config.noise_norm_strength` — 0 on mainline. Chroma never
    /// normalizes (C gates on `COMPONENT_LUMA`); carried so the shared gate
    /// construction matches the luma twin.
    pub(super) noise_norm_strength: u8,
    pub(super) rates: &'a crate::leaf_funnel::MdRates,
    /// C `rate_est_ctrls.update_skip_ctx_dc_sign_ctx` + the two per-plane NA
    /// grids (`cb_`/`cr_dc_sign_level_coeff_na`) it gates
    /// (full_loop.c:2286-2296).
    pub(super) real_coeff_ctx: bool,
    pub(super) edge_filter: bool,
    pub(super) cframe_w: usize,
    pub(super) cframe_h: usize,
    pub(super) bd: u8,
    /// [SVT_HDR_MODE] per-plane QM levels [U, V] (15 = off) — C derives
    /// them separately from `base_qindex + delta_q_ac[plane]`, so they can
    /// differ between Cb and Cr (md_config_process.c:271-279).
    pub(super) qm_uv: [u8; 2],
    /// C's active-EncDec SSIM/IQ/MS-SSIM rdmult input — the same leaf
    /// lambda the luma walk resolves, applied to both chroma planes.
    pub(super) ssim_rdmult: Option<&'a crate::tune::SsimRdmult>,
    /// Frame lossless (chroma_qindex == 0): `av1_get_tx_type`'s early return
    /// forces DCT_DCT for the inter chroma-follows-luma read too.
    pub(super) lossless: bool,
    /// The DPB's reference pictures, for the INTER arm. `None` on a key
    /// frame.
    pub(super) inter_refs: Option<&'a [Option<&'a crate::picture::PaddedRef>; 8]>,
    /// The committed mode-info grid (`stamp_inter_mi_grid`) a sub-8 inter
    /// leaf's chroma stitch reads its covered cells' motion from.
    pub(super) mi_grid: &'a [crate::intrabc_mvp::MvpMiEntry],
    pub(super) mi_stride: usize,
    /// IN — see `bd10_reencode_luma`'s `committed_skip` (luma pass output).
    pub(super) committed_skip: &'a alloc::collections::BTreeSet<(u32, u32)>,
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
/// `chroma_dec` with the bd10 levels/eob. It runs on the same frame
/// eligibility as the luma pass; flat-chroma content (gradient/uniform)
/// re-encodes to the
/// SAME zero-coefficient result, so bd8 and the existing bd10 gate cells stay
/// byte-unchanged. The stored u8 recon in `chroma_dec` is inert (the walk only
/// copies it into the u8 chroma plane, which no `chroma_dec` block reads).
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn bd10_reencode_chroma(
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
        let rdoq_level = if sb_enc_rdoq.is_none_or(|m| m[sb_idx]) {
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
/// How a chroma leaf's prediction is produced — the arms are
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
    /// Current-frame copy. Its prediction is supplied like inter, but
    /// coefficient RDO uses the intra class because the coded mode is DC.
    IntraBc(&'a [u16]),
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
        ChromaPred::Inter(p) | ChromaPred::IntraBc(p) => {
            // The caller already predicted this plane from a 10-bit reference.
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
                ChromaPred::Inter(_) | ChromaPred::IntraBc(_) => unreachable!(),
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
    // At coded-lossless the decoder inverse-transforms the 4x4 residuals as
    // WHT. Passing false here emitted DCT coefficients that the encoder's own
    // inverse path reconstructed exactly while independent decoders did not.
    let out = crate::leaf_funnel::try_tx_unit_hbd_gated(
        cfg.lossless,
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
pub(super) fn bd10_reencode_chroma_node(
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
            // IntraBC is inter-class for chroma too: C resolves its reference
            // picture to the CURRENT reconstruction (`coding_loop.c:1159-1168`).
            // 4:2:0 scales the luma DV and half-pel components bilinear-
            // interpolate the u16 chroma planes; whole-pel degenerates to copy.
            let (ibc_u, ibc_v) = if d.use_intrabc {
                let mut u = svtav1_types::try_vec![0u16; cw * ch]?;
                let mut v = svtav1_types::try_vec![0u16; cw * ch]?;
                crate::intrabc_pred::predict_intrabc_chroma(
                    recon10_u, cstride, cx, cy, cw, ch, cframe_w, cframe_h, d.dv, &mut u,
                );
                crate::intrabc_pred::predict_intrabc_chroma(
                    recon10_v, cstride, cx, cy, cw, ch, cframe_w, cframe_h, d.dv, &mut v,
                );
                (Some(u), Some(v))
            } else {
                (None, None)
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
                    } else if let Some(p) = ibc_u.as_deref() {
                        ChromaPred::IntraBc(p)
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
                    } else if let Some(p) = ibc_v.as_deref() {
                        ChromaPred::IntraBc(p)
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
                if d.inter.is_some() || d.use_intrabc {
                    0
                } else {
                    d.intra_mode
                },
                if d.inter.is_some() || d.use_intrabc {
                    0
                } else {
                    d.uv_mode
                },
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
