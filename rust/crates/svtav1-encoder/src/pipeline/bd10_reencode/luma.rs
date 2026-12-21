//! Luma 10-bit level re-encode pass, split from `bd10_reencode.rs`.

use super::*;

#[allow(clippy::too_many_arguments)]
/// Frame-level invariants for the bd10 LUMA re-encode walk. Every field is
/// resolved once per frame — the per-superblock overrides live in
/// [`Bd10Sb`]. Grouped so `bd10_reencode_node`'s recursion and the leaf
/// helper carry one reference instead of ~19 scattered arguments.
pub(in super::super) struct Bd10LumaFrame<'a> {
    pub(in super::super) coded_lossless: bool,
    /// C `seq_header.sb_mi_size` (16 SB64 / 32 SB128) — the intra
    /// availability tables index by `mi & (sb_mi_size - 1)` (task #91).
    pub(in super::super) sb_mi_size: usize,
    /// The 10-bit SOURCE, padded to the SB extent at `src_stride` (the u16
    /// twin of `sb_input` / `in_stride`): a straddling leaf's residual
    /// gather reads the full block width, so an ALIGNED-sized source would
    /// wrap into the next row (right edge) or run past the plane.
    pub(in super::super) src10: &'a [u16],
    pub(in super::super) src_stride: usize,
    pub(in super::super) qt: &'a crate::quant::QuantTable,
    /// Resolved loop-filter sharpness used both to build `qt` and as
    /// `svt_av1_optimize_b`'s trellis shift input.
    pub(in super::super) sharpness: i8,
    /// C `scs->allintra || scs->static_config.rtc` — the RDOQ plane rate
    /// weight arm (`crate::quant::PLANE_RD_MULT`). FALSE on a video frame.
    pub(in super::super) allintra_rd_mult: bool,
    /// C `svt_av1_optimize_b`'s sharp-tx arm in the ENCODE pass
    /// (full_loop.c:1275): `(use_sharpness || sharp_tx == 1) &&
    /// delta_q_present && plane == 0` zeroes the RDOQ rate weight, so the
    /// trellis stops retracting the coefficients mode decision produced.
    /// The frame-level resolution is the caller's; plane 0 is the only
    /// plane it can fire on. FALSE on mainline.
    pub(in super::super) sharp_tx_active: bool,
    /// Ratchet-fork frame: arms the encode-pass chroma light-RDOQ in the
    /// tx unit (`light_rdoq` does not exist in mainline svt-av1).
    pub(in super::super) hdr_fork: bool,
    /// C `static_config.noise_norm_strength` — encode-pass luma noise
    /// normalization (full_loop.c:2206). 0 on mainline.
    pub(in super::super) noise_norm_strength: u8,
    pub(in super::super) rates: &'a crate::leaf_funnel::MdRates,
    /// C `rate_est_ctrls.update_skip_ctx_dc_sign_ctx` — a real
    /// `(txb_skip_ctx, dc_sign_ctx)` per TU via the neighbour arrays, vs the
    /// hardcoded `0,0` the pass used before (full_loop.c:2286-2296).
    pub(in super::super) real_coeff_ctx: bool,
    pub(in super::super) edge_filter: bool,
    pub(in super::super) frame_w: usize,
    pub(in super::super) frame_h: usize,
    pub(in super::super) bd: u8,
    pub(in super::super) qm_level: u8,
    /// C's active-EncDec SSIM/IQ/MS-SSIM rdmult input. When present (and
    /// TPL block-lambda tuning is absent), each leaf reprices from the
    /// picture lambda by the geometric mean of the 16x16 factors it covers.
    pub(in super::super) ssim_rdmult: Option<&'a crate::tune::SsimRdmult>,
    /// The DPB's 10-bit reference pictures the INTER arm predicts from.
    /// `None` on a key frame, where no leaf can be inter.
    pub(in super::super) inter_refs: Option<&'a [Option<&'a crate::picture::PaddedRef>; 8]>,
    /// The committed mode-info grid the OBMC blend's neighbour walk reads
    /// (`stamp_inter_mi_grid`); `mi_stride` is `frame_w / 4`.
    pub(in super::super) mi_grid: &'a [crate::intrabc_mvp::MvpMiEntry],
    pub(in super::super) mi_stride: usize,
    pub(in super::super) stop: &'a dyn enough::Stop,
}

pub(in super::super) fn bd10_reencode_luma(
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
    stop: &dyn enough::Stop,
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
            stop,
        };
        // C's encode-pass lambda is per-SB (mode_decision_configure_sb
        // recomputes `full_lambda_md` for every superblock) — resolve it
        // here, where `sb_idx` is known, so every leaf of this SB
        // quantizes against its own lambda.
        let lambda = sb_lambda10.map_or(lambda_bd10, |m| m[sb_idx].full_10bit);
        // `rdoq_ctrls->enabled` is per-SB too — a light-PD1 arm zeroes the
        // level, which fp-quantizes instead of running the trellis.
        let rdoq_level = if sb_enc_rdoq.is_none_or(|m| m[sb_idx]) {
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
        )?;
    }
    Ok(recon10)
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn bd10_reencode_node(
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
) -> crate::EncodeResult<()> {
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
        stop,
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
            crate::stop_check(stop)?;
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
                let mut local = [0u16; 64];
                // Inter-class and palette predictors are block-wide: unlike
                // ordinary intra, neither reads the reconstructed low-numbered
                // txbs inside this leaf. Build the whole 8x8 predictor once,
                // then slice each 4x4 WHT unit out of it. IntraBC is the
                // current-reconstruction copy; palette is the committed color
                // substitution map. Ordinary intra keeps the decoder's per-TXB
                // feedback through `local` below.
                let block_pred: Option<[u16; 64]> = if d.use_intrabc {
                    let mut pred = [0u16; 64];
                    crate::intrabc_pred::predict_intrabc_luma(
                        recon10, stride, x, y, bw, bh, d.dv, &mut pred,
                    );
                    Some(pred)
                } else if let Some((colors, indices)) = d.palette.as_ref() {
                    let mut pred = [0u16; 64];
                    palette_prediction(&mut pred, bw, bw, 0, colors, indices);
                    Some(pred)
                } else {
                    None
                };
                d.eob = 0;
                d.qcoeffs.clear();
                d.txb_qcoeffs.clear();
                d.txb_eobs.clear();
                crate::vecpool::try_reserve_vec(&mut d.txb_qcoeffs, 4)?;
                crate::vecpool::try_reserve_vec(&mut d.txb_eobs, 4)?;
                d.txb_tx_types.clear();
                crate::vecpool::try_grow_vec(&mut d.txb_tx_types, 4)?;
                for tx in 0..4 {
                    crate::stop_check(stop)?;
                    let (dx, dy) = ((tx & 1) * 4, (tx >> 1) * 4);
                    let mut pred = [0u16; 16];
                    if let Some(block_pred) = block_pred.as_ref() {
                        for r in 0..4 {
                            pred[r * 4..(r + 1) * 4].copy_from_slice(
                                &block_pred[(dy + r) * 8 + dx..(dy + r) * 8 + dx + 4],
                            );
                        }
                    } else {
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
                    }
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
                    )?;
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
                // IntraBC is inter-class in the decoder's neighbor inference.
                // As in the lossy arm below, stamp non-smooth DC rather than
                // the search-time intra mode carried by the selected block.
                mode_neighbors.record(
                    x,
                    y,
                    bw,
                    bh,
                    if d.use_intrabc { 0 } else { d.intra_mode },
                    if d.use_intrabc { 0 } else { d.uv_mode },
                );
                return Ok(());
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
                )?;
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
                return Ok(());
            }
            // Predict luma at 10-bit from the running 10-bit recon plane.
            let mut pred = prediction_buffer(bw * bh)?;
            // Luma geometry for directional prediction. At depth zero the
            // transform covers the block and uses its tile boundaries.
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
            if d.use_intrabc {
                // C's inter prediction resolves an IntraBC reference to the
                // CURRENT reconstruction picture (coding_loop.c:1159-1168).
                // At luma this is the whole-pel copy; the u16 generic copy is
                // bit-depth-independent by construction.
                crate::intrabc_pred::predict_intrabc_luma(
                    recon10, stride, x, y, bw, bh, d.dv, &mut pred,
                );
            } else {
                match (d.inter.as_deref(), d.palette.as_ref()) {
                    (Some(ic), _) => {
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
                    (None, Some((colors, indices))) => {
                        palette_prediction(&mut pred, bw, bw, 0, colors, indices);
                    }
                    (None, None) => crate::leaf_funnel::predict_unit_hbd(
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
                d.qcoeffs = svtav1_types::try_vec![0i32; bw * bh]?;
                d.eob = 0;
                coeff_neighbors.record(x, y, bw, bh, 0);
                let wr = bw.min(stride.saturating_sub(x));
                for r in 0..bh {
                    let drow = (y + r) * stride + x;
                    recon10[drow..drow + wr].copy_from_slice(&pred[r * bw..r * bw + wr]);
                }
                return Ok(());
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
            )?;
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
                        let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch_bd(
                            &res,
                            &mut cf,
                            bw,
                            crate::leaf_funnel::TX_SIZE_FROM_C[c_tx],
                            crate::leaf_funnel::TX_TYPE_FROM_C[d.tx_type as usize],
                            bd,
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
            let mut full = svtav1_types::try_vec![0i32; bw * bh]?;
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
                )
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
                        recurse(&mut children[ci], cx, cy)?;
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
                        other => panic!("bd10 reencode: unsupported partition {other:?}"),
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
) -> crate::EncodeResult<()> {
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
        stop,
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
    let inter_pred = if let Some(ic) = d.inter.as_deref() {
        let mut p = svtav1_types::try_vec![0u16; bw * bh]?;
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
        Some(p)
    } else if d.use_intrabc {
        // Same current-reconstruction reference as the depth-0 arm. C
        // predicts the whole block once for inter-class TX partitioning;
        // there is no intra-style per-TXB feedback inside the block.
        let mut p = svtav1_types::try_vec![0u16; bw * bh]?;
        crate::intrabc_pred::predict_intrabc_luma(recon10, stride, x, y, bw, bh, d.dv, &mut p);
        Some(p)
    } else {
        None
    };
    let mut dep_recon = svtav1_types::try_vec![0u16; bw * bh]?;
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
        crate::vecpool::try_reserve_vec(&mut d.txb_qcoeffs, txbs)?;
        crate::vecpool::try_reserve_vec(&mut d.txb_eobs, txbs)?;
        for txb in 0..txbs {
            crate::stop_check(stop)?;
            let (tx_x, tx_y) = if d.use_intrabc {
                crate::leaf_funnel::txb_org_inter(bw, bh, d.tx_depth, txb)
            } else {
                ((txb % cols) * txw, (txb / cols) * txh)
            };
            let mut pred = prediction_buffer(txw * txh)?;
            match (inter_pred.as_ref(), d.palette.as_ref()) {
                (Some(p), _) => {
                    for r in 0..txh {
                        let src0 = (tx_y + r) * bw + tx_x;
                        pred[r * txw..(r + 1) * txw].copy_from_slice(&p[src0..src0 + txw]);
                    }
                }
                (None, Some((colors, indices))) => {
                    palette_prediction(&mut pred, txw, bw, tx_y * bw + tx_x, colors, indices);
                }
                (None, None) => crate::leaf_funnel::predict_unit_overlay_hbd(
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
            let tt = d.txb_tx_types.get(txb).copied().unwrap_or(0) as usize;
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
            )?;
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
                    let ok = svtav1_dsp::txfm_dispatch::fwd_txfm2d_dispatch_bd(
                        &res,
                        &mut cf,
                        txw,
                        crate::leaf_funnel::TX_SIZE_FROM_C[c_tx],
                        crate::leaf_funnel::TX_TYPE_FROM_C[tt],
                        bd,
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
    Ok(())
}

#[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LivePredictionProbe {
    Idle,
    Armed,
    InLiveWalk,
}

#[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
std::thread_local! {
    pub(super) static LIVE_PREDICTION_FAILURE: core::cell::Cell<LivePredictionProbe> =
        const { core::cell::Cell::new(LivePredictionProbe::Idle) };
}

fn prediction_buffer(len: usize) -> Result<Vec<u16>, crate::EncodeError> {
    #[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
    if LIVE_PREDICTION_FAILURE.with(|state| {
        if state.get() == LivePredictionProbe::InLiveWalk {
            state.set(LivePredictionProbe::Idle);
            true
        } else {
            false
        }
    }) {
        return Err(crate::EncodeError::AllocFailed {
            requested_bytes: (len * core::mem::size_of::<u16>()) as u64,
            context: "live bd10 luma prediction",
        });
    }
    svtav1_types::try_vec![0u16; len]
}

/// Build the luma predictor for a transform from the block-wide palette map.
fn palette_prediction(
    pred: &mut [u16],
    tx_width: usize,
    block_width: usize,
    offset: usize,
    colors: &[u16],
    indices: &[u8],
) {
    for (y, row) in pred.chunks_exact_mut(tx_width).enumerate() {
        let start = offset + y * block_width;
        for (sample, &index) in row.iter_mut().zip(&indices[start..start + tx_width]) {
            *sample = colors[usize::from(index)];
        }
    }
}
