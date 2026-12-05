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
pub(super) fn predict_inter_leaf_hbd_any(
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
pub(super) use chroma::bd10_reencode_chroma;
use chroma::{Bd10ChromaFrame, bd10_reencode_chroma_node};
pub(super) use luma::{Bd10LumaFrame, bd10_reencode_luma, bd10_reencode_node};

mod chroma;
mod luma;

#[cfg(test)]
mod tests;

/// Per-superblock scope for the bd10 re-encode walks — the three values
/// `mode_decision_configure_sb` re-resolves from `sb_idx`. Kept `Copy` so a
/// leaf helper can take it by value.
#[derive(Clone, Copy)]
pub(super) struct Bd10Sb {
    /// C `ctx->full_lambda_md[EB_10_BIT_MD]`, resolved per SB (`sb_lambda10`
    /// map on inter frames, the frame lambda on key frames).
    pub(super) lambda: u64,
    /// Per-SB `rdoq_ctrls->enabled` arm: the light-PD1 row zeroes the level
    /// where the frame `rdoq_level` kept it.
    pub(super) rdoq_level: u8,
    /// ISSUE #18: the tile CONTAINING this superblock, from
    /// `TileGrid::tile_mi_for_sb`. Was `TileMi::whole_frame`.
    pub(super) tile_mi: crate::intra_edge::TileMi,
}

/// C `aom_av1_set_ssim_rdmult` on the active EncDec path
/// (`coding_loop.c:377-390`): when TPL block-lambda tuning is absent, the
/// SSIM/IQ/MS-SSIM geometric mean scales the PICTURE lambda, replacing the
/// per-SB `av1_lambda_assign_md` value. Every TU in one block uses that
/// block lambda; the caller passes the leaf's LUMA geometry even on chroma.
pub(super) fn bd10_block_lambda10(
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
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()> {
        #[cfg(all(test, feature = "std", feature = "fallible-alloc"))]
        luma::LIVE_PREDICTION_FAILURE.with(|state| {
            if state.get() == luma::LivePredictionProbe::Armed {
                state.set(luma::LivePredictionProbe::InLiveWalk);
            }
        });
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
            stop,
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
        )
    }
}

/// Incoming coefficient rates for 4×4, 4×8, 8×4, 8×8 and 16×16 UV transforms.
pub(super) struct Bd10UvTrellisRates {
    pub(super) txb: [crate::quant::TxbCosts; 3],
    pub(super) eob: [crate::quant::EobCosts; 4],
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

    pub(super) fn for_dimensions(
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

/// Stamps the post-pass's own mode-info grid, read by
/// `inter_md_arm::predict_inter_chroma_sub8_hbd`: C's `inter_chroma_4xn_pred`
/// takes the covered 4x4 cells' motion out of `mi_grid` — which on this pass
/// is the COMMITTED tree, walked once into the same `MvpMiEntry` layout
/// `commit_leaf` maintains during MD. Intra leaves keep the default entry
/// (`ref_frame = {INTRA_FRAME, NONE_FRAME}` -> `!is_inter` -> the stitcher's
/// whole-area fallback, matching C's covered-cell check). The child-origin
/// derivation is `bd10_reencode_chroma_node`'s exactly.
pub(super) fn stamp_inter_mi_grid(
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
pub(super) fn apply_obmc_hbd_postpass(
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
