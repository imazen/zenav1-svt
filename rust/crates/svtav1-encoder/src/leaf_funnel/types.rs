//! The funnel's data model: the per-candidate working state, the caller-facing
//! context, and the evaluated-leaf result.
//!
//! [`Cand`] is one candidate's evolving state as it walks MDS0 -> MDS1 -> MDS3;
//! [`FunnelCtx`] is everything a leaf evaluation reads and mutates outside
//! itself; [`LeafEval`] is the decided winner plus the reconstruction the
//! commit step stamps back.
//!
//! Split out of `leaf_funnel/mod.rs` on 2026-08-25. PURE CODE MOVEMENT: every
//! item keeps its name, order and effective visibility (file-private became
//! `pub(super)`, the same scope).

use super::*;

/// One funnel candidate's evolving state.
///
/// `Default` is TEST-ONLY on purpose: production always fills every field at
/// injection, and a derived default in the shipping build would let a new
/// field be forgotten there silently. Under `cfg(test)` it is what lets the
/// NIC staging pins state a candidate as the two costs and the lane that
/// decide its fate, instead of forty fields of noise.
#[cfg_attr(test, derive(Default))]
#[derive(Clone)]
pub(super) struct Cand {
    pub(super) mode: u8,
    /// Luma angle delta (directional modes only; C ANGLE_STEP units).
    pub(super) delta: i8,
    pub(super) fi: u8,
    pub(super) uv: u8,
    /// Chroma angle delta (= luma delta at injection; rewritten by the
    /// ind-uv MDS3 update at chroma_level 4).
    pub(super) uv_delta: i8,
    /// Whole-block depth-0 luma prediction (w x h).
    pub(super) pred: crate::vecpool::PoolVec<u8>,
    /// The SAME prediction at TRUE 10 bits, from the bd10 recon canvas
    /// (task #94). MDS0 already computes this to score the fast cost and
    /// used to throw it away; MDS1/MDS3 need it as their depth-0 predictor.
    /// Empty unless the bd10 full-RD funnel is active.
    pub(super) pred10: crate::vecpool::PoolVec<u16>,
    pub(super) flr: u64,
    pub(super) fcr: u64,
    pub(super) fast_cost: u64,
    // MDS1:
    pub(super) full_cost: u64,
    /// [SVT_HDR_MODE] parallel SSIM full cost (only when frame.tune_ssim).
    pub(super) mds3_cost_ssim: u64,
    pub(super) mds1_has_coeff: bool,
    /// C `cand_bf->luma_fast_dist` (product_coding_loop.c:1040+): the raw,
    /// PRE-`<<4` MDS0 luma distortion (variance / hadamard / ssd by
    /// `mds0_dist_type`). Written once at MDS0; read by the tx-shortcut
    /// predicates at MDS3 (`use_tx_shortcuts_mds3` and `bypass_tx`).
    pub(super) luma_fast_dist: u64,
    /// C `cand_bf->cnt_nz_coeff` as MDS1 leaves it
    /// (product_coding_loop.c:6067 — the MDS1 eob, 0 when a skip arm
    /// cleared it). The MDS3 tx-shortcut `apply_pf_on_coeffs` arm reads
    /// THIS value — the :7005 writeback happens only after the whole
    /// luma sweep, so the MDS3 value is not what the predicate sees.
    pub(super) mds1_cnt_nz: u32,
    // MDS3 winner data:
    pub(super) tx_depth: u8,
    // MEASURED NOT worth a SmallVec: inline 16 covers only a 4x4 TXB, and the
    // 8x8/16x16 majority spill to the heap AND pay a copy. Converting it moved
    // the allocation count the wrong way, 6,353,616 -> 6,492,430 on the
    // canonical cell. Pooling is what these want instead — the buffer is
    // MOVED here out of the tx pipeline and dropped with the candidate, so a
    // free list recycles it with no copy at all (see [`crate::vecpool`]).
    pub(super) txb_q: alloc::vec::Vec<crate::vecpool::PoolVec<i32>>,
    // Per-TXB, so at most 16 entries (depth 2 of a 64x64). heaptrack on the
    // canonical cell showed these three among the 16 B / 32 B allocation
    // classes that together make up ~2.1 M of the port's 6.85 M allocations;
    // inline storage removes the allocation for every real block size.
    pub(super) txb_eob: smallvec::SmallVec<[u16; 16]>,
    pub(super) txb_cul: smallvec::SmallVec<[u8; 16]>,
    pub(super) txb_type: smallvec::SmallVec<[u8; 16]>,
    pub(super) y_recon: crate::vecpool::PoolVec<u8>,
    /// The winner's TRUE 10-bit LUMA recon (w*h), from the winning tx depth
    /// of the bd10 MDS3 loop. Empty unless the bd10 full-RD funnel is active.
    pub(super) y_recon10: Vec<u16>,
    /// The winner's TRUE 10-bit chroma recon (cw*chh each), produced by the
    /// bd10 chroma full loop. `commit_leaf` writes them into the bd10 chroma
    /// canvases so the NEXT block predicts chroma from 10-bit neighbours —
    /// the same sequential coupling `y_recon10` closes for luma. Empty
    /// unless the bd10 full-RD funnel is active.
    pub(super) u_recon10: Vec<u16>,
    pub(super) v_recon10: Vec<u16>,
    /// The tx_depth-0 luma recon (C's shared `cand_bf->recon` state after the
    /// TX loop — deeper depths reconstruct in aux buffers and are never
    /// copied back, so the quad-dist gates measure THIS, not `y_recon`).
    pub(super) y_recon_d0: crate::vecpool::PoolVec<u8>,
    /// The 10-bit twin of `y_recon_d0` — the depth-0 luma recon from the
    /// bd10 MDS3 loop (`dep_recon10` at `depth == 0`). At `hbd_md` C's
    /// `cand_bf->recon` is a u16 buffer, so the quad-dist gates
    /// (`calc_scr_to_recon_dist_per_quadrant` through
    /// `svt_full_distortion_kernel16_bits`) measure ~16x the u8 SSE the u8
    /// twin holds — feeding it the u8 recon under-scales
    /// `rec_dist_per_quadrant` and over-fires `skip_sub_depth` cond1's
    /// `quad_deviation_th` at bd10. Empty on the u8 path.
    pub(super) y_recon10_d0: Vec<u16>,
    pub(super) y_bits: u64,
    pub(super) y_dist: u64,
    pub(super) u_q: crate::vecpool::PoolVec<i32>,
    pub(super) v_q: crate::vecpool::PoolVec<i32>,
    pub(super) u_eob: u16,
    pub(super) v_eob: u16,
    pub(super) u_cul: u8,
    pub(super) v_cul: u8,
    /// Per-TXB chroma neighbor bytes in raster order for a multi-TXB 4:4:4
    /// block; index 0 mirrors the scalar cul otherwise. The commit stamps
    /// each TXB's byte over its own span — C's per-`txb_itr`
    /// `*_coeff_na_update` writes.
    pub(super) u_txb_culs: [u8; 4],
    pub(super) v_txb_culs: [u8; 4],
    pub(super) u_recon: crate::vecpool::PoolVec<u8>,
    pub(super) v_recon: crate::vecpool::PoolVec<u8>,
    /// CfL alpha idx/signs when the MDS3 chroma decision picked
    /// UV_CFL_PRED (uv == 13); both 0 otherwise (C block_mi.cfl_alpha_*).
    pub(super) cfl_alpha_idx: u8,
    pub(super) cfl_alpha_signs: u8,
    /// Luma palette candidate payload (colors, full-size idx map) — Some
    /// only for candidates injected by `inject_palette_candidates`
    /// (mode == DC, fi == NONE). The prediction is map->colors
    /// SUBSTITUTION (position-only, no neighbor edges) at every stage.
    pub(super) palette: Option<(Vec<u16>, Vec<u8>)>,
    /// IntraBC candidate payload `(dv, pred_dv)` (IBC chunk 7/8) — Some
    /// only for candidates injected by the IBC lane
    /// (`inject_intra_bc_candidates`): the winning eighth-pel DV +
    /// `ref_mv_stack[INTRA_FRAME][0].this_mv` (the dv_ref the writer's
    /// `svt_av1_encode_dv` diffs against). The candidate's other fields
    /// follow `build_intra_bc_candidate`: mode DC (0), uv DC (0), fi
    /// NONE, deltas 0 — an IBC cand is `is_inter`-classified everywhere
    /// (tx set, tx_size vartx coding, no CfL / no ind-uv rewrite).
    pub(super) ibc: Option<(svtav1_types::motion::Mv, svtav1_types::motion::Mv)>,
    /// INTER candidate payload (`docs/INTER-ENCODE-PLAN.md` §1s item 1b) —
    /// `Some` only for candidates injected by
    /// [`super::inject::inject_inter_candidates`]. Like `ibc`, an inter cand
    /// is `is_inter`-classified everywhere ([`Cand::is_inter`]): the inter
    /// ext-tx set, the var-tx `tx_size` coding, no CfL and no ind-uv rewrite.
    /// Its `mode` / `uv` fields stay 0 because an inter block codes NEITHER
    /// an intra y_mode nor a uv_mode (`docs/INTER-ENCODE-PLAN.md` §1x defect
    /// 2), and the neighbour grid reads `InterCand::mode` instead (defect 6).
    pub(super) inter: Option<alloc::boxed::Box<InterCand>>,
    pub(super) mds3_cost: u64,
    pub(super) block_has_coeff: bool,
    /// C `blk_ptr->total_rate` / `full_dist` (svt_aom_full_cost writeback)
    /// — read by the NSQ component-multiple / recon-dist gates.
    pub(super) total_rate: u64,
    pub(super) full_dist: u64,
}

impl Cand {
    /// C `is_inter_block(mbmi)` = `use_intrabc || ref_frame[0] > INTRA_FRAME`
    /// (block_structures.h:119).
    ///
    /// `docs/INTER-ENCODE-PLAN.md` §1u and §1x record what happens when a
    /// site tests `use_intrabc` instead: while IntraBC was the only
    /// inter-CLASSIFIED candidate the funnel could build, the two predicates
    /// were the same, and four separate pack defects came from the moment
    /// they stopped being.
    pub(super) fn is_inter(&self) -> bool {
        self.ibc.is_some() || self.inter.is_some()
    }
}

/// One INTER candidate's mode-decision payload.
///
/// It carries exactly what MODE DECISION chooses; the three context fields C
/// caches on `BlkStruct` (`pred_mv`, `inter_mode_ctx`, `drl_ctx`) are derived
/// in the pack from the committed mode-info grid instead — see §1u for why
/// that split is structural rather than cosmetic. `pred_mv` is the one
/// exception: the MV RATE needs it at injection time, before any pack runs.
#[derive(Clone, Debug)]
pub struct InterCand {
    pub mode: svtav1_types::prediction::PredictionMode,
    /// C `ref_frame[2]`; `[LAST_FRAME, NONE_FRAME]` = `[1, -1]` for the
    /// single-reference low-delay shape this port injects.
    pub ref_frame: [i8; 2],
    /// Eighth-pel MVs, one per reference.
    pub mv: [svtav1_types::motion::Mv; 2],
    /// The MVP stack's chosen predictor — what the writer differences the
    /// coded MV against, and what the MV rate is measured from.
    pub pred_mv: [svtav1_types::motion::Mv; 2],
    pub drl_index: u8,
    /// C's packed `(y) | (x << 16)` interpolation filter pair.
    pub interp_filters: u32,
    pub motion_mode: crate::port_entropy_inter::modes::MotionMode,
    pub num_proj_ref: u8,
    pub overlappable_neighbors: u8,
    /// The MOTION-COMPENSATED chroma prediction (`cw * chh` each), produced
    /// with the luma one in a single `av1_inter_prediction_light_pd1` call at
    /// injection (§1s item 6). It is carried rather than recomputed because
    /// C's chroma arm reuses the LUMA block's `compute_subpel_params` result
    /// at a halved origin — predicting chroma separately would be different
    /// arithmetic, not a refactor.
    pub u_pred: alloc::vec::Vec<u8>,
    pub v_pred: alloc::vec::Vec<u8>,
    /// The SAME chroma prediction at TRUE 10 bits, from the same single
    /// `av1_inter_prediction_light_pd1_hbd` call that produced the luma
    /// `Cand::pred10`. EMPTY unless the DPB carried a 10-bit reference.
    pub u_pred10: alloc::vec::Vec<u16>,
    pub v_pred10: alloc::vec::Vec<u16>,
    /// C `cand->wm_params_l0` — the local-warp affine model. For a GLOBALMV /
    /// GLOBAL_GLOBALMV candidate it is reference 0's GLOBAL model (the
    /// injector stamps `global_motion[ref_frame[0]]` there), and it is
    /// carried because the MDS1 refinement and the IFS rebuild re-predict
    /// with it.
    pub wm_params: svtav1_types::motion::WarpedMotionParams,
    /// C `cand->wm_params_l1` — reference 1's model for a compound
    /// candidate. `av1_inter_prediction` warps EACH reference by its own
    /// model, so the IFS rebuild cannot reconstruct a GLOBAL_GLOBALMV block
    /// from `wm_params` alone.
    pub wm_params_l1: svtav1_types::motion::WarpedMotionParams,
    /// C `cand->cand_class` — the CAND_CLASS the candidate was assigned at
    /// injection (mode_decision.c:3646-3672): 2 for `NEWMV`/`NEW_NEWMV` and
    /// for EVERY inter candidate when `merge_inter_cands` fired on the
    /// block, 1 for the remaining "MVP Prediction" modes. Stamped by
    /// `inter_md_arm::build_inter_candidates`; `nic::lane_of` reads it.
    pub cand_class: u8,
    /// C `cand->block_mi.comp_group_idx` / `compound_idx` /
    /// `interinter_comp.type` — the CODED compound symbols
    /// `determine_compound_mode` stamped at injection. They have to reach
    /// `InterDecision` and the pack unchanged: a compound winner coded as
    /// group A average regardless of what MD picked is a stream the decoder
    /// reads differently.
    pub comp_group_idx: u8,
    pub compound_idx: u8,
    pub interinter_comp_type: u8,
    /// C `block_mi.interinter_comp.mask_type` / `wedge_index` /
    /// `wedge_sign` — `search_compound_diff_wedge`'s pick for a masked
    /// (`COMPOUND_DIFFWTD` / `COMPOUND_WEDGE`) candidate. The MDS3/committed
    /// rebuild re-derives the DIFFWTD mask from fresh convolution buffers
    /// but needs `mask_type`; the WEDGE pair is the coded syntax itself.
    pub interinter_mask_type: u8,
    pub interinter_wedge_index: i8,
    pub interinter_wedge_sign: bool,
    /// C `block_mi.is_interintra_used` / `interintra_mode` /
    /// `use_wedge_interintra` / `interintra_wedge_index` — the
    /// `inter_intra_search` result for an inter-intra candidate
    /// (`ref_frame[1] == INTRA_FRAME`). The rebuild re-runs the intra
    /// predictor against the current recon neighbours and blends it with
    /// the inter prediction using these fields.
    pub is_interintra_used: bool,
    pub interintra_mode: u8,
    pub use_wedge_interintra: bool,
    pub interintra_wedge_index: i8,
    /// C `cand->skip_mode_allowed` — the injector's NEAREST_NEARESTMV arm
    /// sets it when the candidate's ref pair IS the frame's skip-mode pair.
    /// `svt_aom_full_cost` arbitrates the skip-mode symbol against the full
    /// mode cost at every stage (rd_cost.c:1423-1452).
    pub skip_mode_allowed: bool,
    /// C `ctx->skip_mode_ctx` — `av1_get_skip_mode_context(xd)`, per-BLOCK,
    /// carried from the inject-time neighbour pair.
    pub skip_mode_ctx: u8,
    /// C `block_mi.skip_mode` — the DECISION the full-cost skip-mode arm
    /// makes (reset-then-set inside `skip_mode_allowed`, matching
    /// rd_cost.c:1438-1445). Read by the writer and the mi-map stamp.
    pub skip_mode: bool,
}

/// The chosen leaf coding, consumed by the fixed-tree walk + the entropy
/// pass.
pub struct LeafChoice {
    pub mode: u8,
    /// Luma angle delta (0 for non-directional modes).
    pub angle_delta: i8,
    pub fi_mode: u8,
    pub uv_mode: u8,
    /// Chroma angle delta (0 unless the ind-uv search picked one).
    pub uv_angle_delta: i8,
    pub tx_depth: u8,
    /// Per-txb packed quantized levels (1 txb at depth 0, 4 at depth 1),
    /// in raster txb order.
    pub txb_qcoeffs: Vec<Vec<i32>>,
    pub txb_eobs: Vec<u16>,
    /// Per-txb C TxType indices (winner of the per-txb TXT search).
    pub txb_tx_types: Vec<u8>,
    pub u_qcoeffs: Vec<i32>,
    pub v_qcoeffs: Vec<i32>,
    pub u_eob: u16,
    pub v_eob: u16,
    /// The winner's reconstructed chroma blocks (cw x ch rasters) — the
    /// entropy walk copies these into its chroma planes so the walk's
    /// recon evolution is byte-identical to the decision phase's.
    pub u_recon: Vec<u8>,
    pub v_recon: Vec<u8>,
    /// CfL alpha idx/signs for a UV_CFL_PRED (uv_mode == 13) leaf; the
    /// entropy writer emits `write_cfl_alphas` from these. 0/0 otherwise.
    pub cfl_alpha_idx: u8,
    pub cfl_alpha_signs: u8,
    /// Winning palette payload (colors, full-size idx map) — Some iff the
    /// palette candidate won this leaf; flows into BlockDecision.palette.
    pub palette: Option<(Vec<u16>, Vec<u8>)>,
    /// IBC chunk 8: `(dv, dv_ref)` — Some iff the IntraBC candidate won
    /// this leaf; flows into BlockDecision (chunk 9) for the pack's
    /// `write_intrabc_info` + var-tx tx_size writer.
    pub ibc: Option<(svtav1_types::motion::Mv, svtav1_types::motion::Mv)>,
    /// The winning INTER candidate's payload — `Some` iff an inter candidate
    /// won this leaf. Flows into `BlockDecision::inter`, which
    /// `encode_block_syntax`'s inter arm requires (it REFUSES rather than
    /// falling back; §1u).
    pub inter: Option<alloc::boxed::Box<InterCand>>,
}

/// Per-frame/SB mutable funnel context threaded through the fixed tree.
/// Native 10-bit (u16) SOURCE planes for the bd10 funnel — task #6 chunk 1.
///
/// `Some` on [`FunnelCtx::src10`] exactly when the caller entered through
/// [`crate::pipeline::EncodePipeline::try_encode_frame_420_hbd`]: the planes
/// carry the REAL 10-bit samples instead of the `u8 << 2` widening every bd10
/// stage used before. Frame-strided over the ALIGNED frame (the bd10 envelope
/// is 64-aligned-gated, so `y_stride` equals the funnel's `y_src`/`y_recon`
/// stride and a block at `(abs_x, abs_y)` indexes identically in both).
#[derive(Clone, Copy)]
pub(crate) struct FunnelSrc10<'a> {
    pub y: &'a [u16],
    pub y_stride: usize,
    /// Chroma planes at `c_stride` (== the u8 `u_src`/`v_src` layout). Empty
    /// on a monochrome frame (which never builds a funnel today).
    pub u: &'a [u16],
    pub v: &'a [u16],
    pub c_stride: usize,
}

pub(crate) struct FunnelCtx<'a> {
    pub u_src: &'a [u8],
    pub v_src: &'a [u8],
    /// Native 10-bit source planes (task #6 chunk 1). `None` on every u8
    /// entry point AND on a bd10 encode of an 8-bit source, where the bd10
    /// stages keep widening `u8 << 2` exactly as before — so every existing
    /// gate cell is byte-unchanged.
    pub src10: Option<FunnelSrc10<'a>>,
    pub u_recon: &'a mut [u8],
    pub v_recon: &'a mut [u8],
    pub c_stride: usize,
    pub ectx: &'a mut crate::pipeline::EntropyCtx,
    pub rates: &'a MdRates,
    pub frame: &'a FunnelFrame,
    /// bd10 LUMA mode-decision recon canvas (task #94, the u16 mode funnel):
    /// the TRUE 10-bit reconstruction of every committed block, frame-strided
    /// (== the u8 `y_recon` canvas dims/stride). `Some` ONLY for complete-SB
    /// eff-M9 (preset ≥ 9) bd10 frames; `None` (bd8, and every other bd10
    /// preset/partial-SB) leaves the funnel byte-IDENTICAL. When present,
    /// `evaluate_leaf`'s MDS0 fast loop predicts each candidate at 10-bit from
    /// this canvas and scores the 10-bit SATD (so the mode survivor is C's
    /// bd10 winner, not the u8 winner — the DC↔SMOOTH flips on diagonal-edge
    /// content), and `commit_leaf` writes the winner's 10-bit recon back for
    /// the next block's neighbours. The coded LEVELS come from the post-pass
    /// `bd10_reencode_luma`, which reads these bd10-decided modes.
    pub y_recon10: Option<&'a mut [u16]>,
    /// bd10 CHROMA mode-decision recon canvases — the chroma twins of
    /// `y_recon10`, chroma-strided (`c_stride`). `Some` exactly when
    /// `full_rd10` is set: the MDS3 chroma full loop predicts from them so
    /// the joint (luma + chroma) block RD is entirely 10-bit.
    pub u_recon10: Option<&'a mut [u16]>,
    pub v_recon10: Option<&'a mut [u16]>,
    /// Run the FULL-RD stages (MDS1 + MDS3, luma AND chroma) at bd10.
    ///
    /// `y_recon10` alone only fixes MDS0, which is sufficient at eff-M9
    /// (`nic_counts == (1,1,1)` -> the fast survivor IS the coded mode) but
    /// NOT below it: at M6 `nic_counts == (6,6,6)`, several candidates reach
    /// MDS1/MDS3 and the full-RD compare picks the winner. Widening only the
    /// MDS0 funnel to M6..M8 was measured to close ZERO cells
    /// (docs/bd10-port-map.md "MEASURED NEGATIVE"), which is what this flag
    /// exists to fix. Requires `y_recon10`/`u_recon10`/`v_recon10` to be set.
    pub full_rd10: bool,
    /// IBC chunk 8: frame-level IntraBC search state (hash table, site
    /// config, search cost tables, ctrls, tile/mi geometry). `None`
    /// unless `cfg.allow_intrabc` — every IBC path is unreachable then.
    pub ibc: Option<&'a IbcFrameState>,
    /// The MD mode-info grid the INTRA_FRAME MVP scans read (C
    /// `pcs->mi_grid_base` as MD stamps it): one entry per 4x4 mi cell,
    /// frame-wide, stamped by [`commit_leaf`] per mid-walk commit exactly
    /// like C's `svt_aom_update_mi_map` (product_coding_loop.c:670) — and
    /// NOT restored by the NSQ walk's node snapshots (C never restores the
    /// mi map between shapes; losing shapes' stamps linger until
    /// overwritten, so this lives OUTSIDE `EntropyCtx`). `None` unless
    /// `cfg.allow_intrabc`.
    pub ibc_mvp: Option<&'a mut alloc::vec::Vec<crate::intrabc_mvp::MvpMiEntry>>,
    /// Per-leaf IBC gate input, set by the partition/NSQ walk before each
    /// `evaluate_leaf` call (the C `ctx->shape` + `pc_tree` state the
    /// `do_intra_bc` gate reads, mode_decision.c:3597-3616).
    pub ibc_gate: IbcGateInput,
    /// INTER frame state (`docs/INTER-ENCODE-PLAN.md` §1s items 1b/2/3/6):
    /// the padded DPB reference, the frame's open-loop motion search, the
    /// inter rate tables and the MVP environment. `None` on a KEY frame,
    /// where every inter path is unreachable — which is what keeps the whole
    /// still envelope byte-identical by construction.
    ///
    /// It shares [`Self::ibc_mvp`] as its mode-info grid: the grid IS C's
    /// `mi_grid_base` as MD stamps it, and IntraBC (an intra-frame-only tool
    /// — the spec gates `allow_intrabc` on an intra frame) and inter
    /// prediction can never both be live on one frame, so there is exactly
    /// one grid and one stamping site.
    pub inter: Option<&'a crate::inter_md_arm::InterMdFrame<'a>>,
    /// C `ctx->sq_sb_me_mv` + `pc_tree->tested_blk[PART_N][0]`
    /// ([`crate::inter_search_arm::SqMeState`]) — ONE slot, written by every
    /// square block's MD motion search and read by the NSQ shapes that follow
    /// it. It is mutable and lives on the funnel context for the same reason
    /// `ibc_mvp` does: it is state that crosses blocks, and C keeps it on the
    /// mode-decision context for exactly that reason.
    pub inter_sq_me: Option<&'a mut crate::inter_search_arm::SqMeState>,
    /// C `ctx->lpd1_ctrls.pd1_level > REGULAR_PD1` for this superblock —
    /// the Light-PD1 mode-decision lane (`md_encode_block_light_pd1`,
    /// product_coding_loop.c:9111). `Some` routes `evaluate_leaf` to the
    /// light candidate set + light MDS0 + light full loop instead of the
    /// regular NIC/MDS1/MDS3 funnel. `None` (and every still picture) keeps
    /// the pre-existing path byte-identical.
    pub lpd1: Option<crate::leaf_funnel::light::Lpd1Leaf>,
    /// C `ctx->intrapred_buf` — the inter-intra intra predictions
    /// `precompute_intra_pred_for_inter_intra` fills per block before
    /// `generate_md_stage_0_cand`. Written by `inject::inject_candidates`
    /// (`None` when the block is not inter-intra eligible), read by the
    /// inject-time prediction and the IFS/MDS3 rebuild — the same
    /// context lifetime C's own `intrapred_buf` has.
    pub ii_preds: Option<crate::inter_md_arm::IiPreds>,
    /// The leaf's frame parameters WITH C's `aom_av1_set_ssim_rdmult`
    /// applied — `full_lambda_md`/`fast_lambda_md` at both depths replaced
    /// by THIS block's geometric-mean scale of the picture lambdas
    /// (coding_loop.c:373-382). `evaluate_leaf` installs it once per leaf
    /// when the tune runs SSIM/IQ/MS_SSIM; every `frame.lambda` reader
    /// downstream (the u8 tx pipeline's RDOQ rdmult included) then sees
    /// the per-block value without a signature change. `None` on every
    /// other tune — [`FunnelCtx::frame`] then returns `frame` unchanged.
    pub frame_ssim: Option<alloc::sync::Arc<FunnelFrame>>,
    /// Cooperative cancellation — the same token `with_stop` installs on
    /// the pipeline. The default `Unstoppable`'s `may_stop()` is `false`,
    /// so every `stop_hit` guard below is a byte-inert false branch on a
    /// normal encode.
    pub stop: &'a dyn enough::Stop,
    /// Set by [`FunnelCtx::stop_hit`] once the token fires. Walks check it
    /// at every node/leaf boundary and bail out with a discarded partial
    /// result; the per-SB caller converts it to `EncodeError::Cancelled`
    /// before the result is committed. Read it only after the walk —
    /// mid-walk it is just a fast-exit latch.
    pub cancelled: bool,
}

impl FunnelCtx<'_> {
    /// One guarded stop check; returns `true` once cancelled (idempotent —
    /// the flag latches so later calls never re-poll the token). A
    /// `may_stop() == false` token makes this a single branch: nothing on
    /// the encoder's output path can observe it.
    #[inline]
    pub(crate) fn stop_hit(&mut self) -> bool {
        if !self.cancelled && self.stop.may_stop() && self.stop.check().is_err() {
            self.cancelled = true;
        }
        self.cancelled
    }

    /// The frame parameters this leaf evaluates with: [`FunnelCtx::frame_ssim`]
    /// when the SSIM/IQ/MS_SSIM per-block lambda override is installed, the
    /// shared `frame` otherwise.
    pub fn frame(&self) -> &FunnelFrame {
        self.frame_ssim.as_deref().unwrap_or(self.frame)
    }

    /// C's bypass-encdec `hbd_md = 2` bump (product_coding_loop.c:9649): on a
    /// 10-bit video frame with `bypass_encdec`, `md_stage_3` AND the winner
    /// selection (`svt_aom_product_full_mode_decision` + `blk_skip_decision`)
    /// run at true 10 bits while MDS0/MDS1 stay in the 8-bit domain (the bump
    /// fires inside the MDS3 preamble, after every earlier stage). The funnel
    /// models it by keeping the 10-bit canvases live (`y_recon10` allocated by
    /// the caller exactly when this is true) but engaging `Bd10Rd` for MDS3
    /// only. `None`/`false` terms in order: no 10-bit canvas (bd8 or no plumb),
    /// `full_rd10` (stills already run every stage at 10 bits), no bypass, a
    /// key frame on Mainline431 (no inter arm — the pre-`9ff70375f` predicate)
    /// while Ratchet deliberately allows the still arm, and coded-lossless
    /// (C clears bypass_encdec).
    /// `svt_aom_do_md_recon`'s `perform_md_recon` term is always true here —
    /// the funnel always runs the intra search (`need_md_rec_for_intra_pred`,
    /// full_loop.c:2763). An `lpd1` leaf is out: C bumps `hbd_md` in the
    /// light-pd1 driver too (product_coding_loop.c:9150), but the port's
    /// light funnel (`leaf_funnel::light`) has no 10-bit lane — its
    /// `win_recon10` is empty by construction — so arming the bump there
    /// would leave the u16 canvas without a producer.
    pub(crate) fn mds3_hbd(&self) -> bool {
        self.y_recon10.is_some()
            && !self.full_rd10
            && self.frame().pic_hbd_md == 0
            && self.frame().cfg.bypass_encdec
            && (self.frame().reference == crate::reference::SvtReference::Ratchet
                || self.inter.is_some())
            && !self.frame().coded_lossless
            && self.lpd1.is_none()
    }
}

/// C `BlockSize` enum index from pixel dims (definitions.h block order) —
/// the MVP block-ctx derivation consumes the C index.
pub(crate) fn c_bsize_index(w: usize, h: usize) -> usize {
    match (w, h) {
        (4, 4) => 0,
        (4, 8) => 1,
        (8, 4) => 2,
        (8, 8) => 3,
        (8, 16) => 4,
        (16, 8) => 5,
        (16, 16) => 6,
        (16, 32) => 7,
        (32, 16) => 8,
        (32, 32) => 9,
        (32, 64) => 10,
        (64, 32) => 11,
        (64, 64) => 12,
        (64, 128) => 13,
        (128, 64) => 14,
        (128, 128) => 15,
        (4, 16) => 16,
        (16, 4) => 17,
        (8, 32) => 18,
        (32, 8) => 19,
        (16, 64) => 20,
        (64, 16) => 21,
        _ => panic!("no C BlockSize for {w}x{h}"),
    }
}

/// The per-leaf inputs of the IBC injection gate + the current block's
/// live partition (C `pc_tree->partition` on the current mbmi — read by
/// `has_top_right`'s VERT_A case via the CURRENT mi cell).
#[derive(Clone, Copy, Debug)]
pub(crate) struct IbcGateInput {
    /// C PartitionType of the shape under evaluation (NONE=0, HORZ=1,
    /// VERT=2, SPLIT=3, HORZ_A=4, HORZ_B=5, VERT_A=6, VERT_B=7,
    /// HORZ_4=8, VERT_4=9).
    pub partition: u8,
    /// `ctx->shape == PART_N`.
    pub is_part_n: bool,
    /// The node's PART_N (square) winner: `(tested, used_intrabc)` — C
    /// `pc_tree->tested_blk[PART_N][0]` +
    /// `block_data[PART_N][0]->block_mi.use_intrabc`.
    pub sibling_n0: (bool, bool),
}

impl Default for IbcGateInput {
    /// The fixed-tree default: PART_N (square leaves; the gate always
    /// allows — b4 gating is off at every allintra IBC level).
    fn default() -> Self {
        Self {
            partition: 0,
            is_part_n: true,
            sibling_n0: (false, false),
        }
    }
}

/// Frame-constant IntraBC search state (IBC chunk 8) — everything
/// `intra_bc_search` + the MVP build need beyond the funnel context.
/// Built once per frame in the pipeline when `allow_intrabc`.
pub struct IbcFrameState {
    /// Per-level controls with the one-shot QP mesh rescale applied
    /// (md_config_process.c:956-969).
    pub ctrls: crate::intrabc::IbcCtrls,
    /// The frame source hash table (`generate_ibc_data`).
    pub hash: crate::intrabc_hash::HashTable,
    /// Diamond site config (per-frame, source stride baked).
    pub sites: crate::intrabc::SearchSiteConfig,
    /// SEARCH-time mv cost tables: C `md_rate_est_ctx->nmv_vec_cost` /
    /// `nmvcoststack` — built from `fc->nmvc` at precision
    /// `allow_high_precision_mv` (= 0 = LOW on a KEY frame, i.e. WITH
    /// fractional-bit costs; svt_aom_estimate_mv_rate). Frame-constant
    /// (update_mv forced 0 on I-slices). Distinct from the RD-time
    /// `FunnelFrame::dv_tables` (ndvc at MV_SUBPEL_NONE).
    pub search_tables: crate::intrabc::MvCostTables,
    /// `svt_aom_get_sad_per_bit(base_q_idx, 0)` (mode_decision.c:3010).
    pub sad_per_bit: i32,
    /// `full_lambda >> RD_EPB_SHIFT`, min 1 (mode_decision.c:3011-3012).
    pub error_per_bit: i32,
    pub mi_rows: i32,
    pub mi_cols: i32,
    pub tile: crate::intrabc::TileMiBounds,
    pub sb_mi_size: i32,
    pub sb_size_log2_mi: u32,
    pub sb_size_px: i32,
    /// `pcs->pic_disallow_4x4` — gates the 4x4 hash size out of the table.
    pub disallow_4x4: bool,
}

/// One evaluated (not yet committed) PART_N funnel decision — the C
/// `md_encode_block` output before `md_update_all_neighbour_arrays`
/// commits it. The PD1 depth walk evaluates parent and child depths and
/// only commits the depth that wins the inter-depth compare.
#[derive(Clone)]
pub(crate) struct LeafEval {
    pub abs_x: usize,
    pub abs_y: usize,
    pub w: usize,
    pub h: usize,
    /// C `ctx->has_uv` (is_chroma_reference) + the chroma PAIR geometry
    /// (bsize_uv dims at the ROUND_UV origin) — sub-8 NSQ children only
    /// deviate from (x/2, y/2, w/2, h/2).
    pub(super) has_uv: bool,
    pub(super) ccx: usize,
    pub(super) ccy: usize,
    pub(super) cw: usize,
    pub(super) chh: usize,
    pub(super) win: Cand,
    /// The shared `cand_bf->recon` state the quad-dist gates measure
    /// (skip-sub-depth cond1 + the NSQ recon-dist gates): bypass_encdec=0
    /// -> the winner rebuild (== winner final recon+chroma); bypass=1 ->
    /// the LAST MDS3 candidate's depth-0 luma recon + its chroma (the
    /// rebuild is redirected away and never reaches the shared buffer).
    pub(super) gate_y: crate::vecpool::PoolVec<u8>,
    pub(super) gate_u: crate::vecpool::PoolVec<u8>,
    pub(super) gate_v: crate::vecpool::PoolVec<u8>,
    /// The 10-bit twins of `gate_y`/`gate_u`/`gate_v` at bypass_encdec=1:
    /// the LAST MDS3 candidate's depth-0 luma recon (`y_recon10_d0`) and
    /// its chroma recon (`u_recon10`/`v_recon10`) — what C's u16
    /// `cand_bf->recon` holds when `hbd_md` runs the quad-dist gates through
    /// `svt_full_distortion_kernel16_bits`. Empty at bypass=0 (the gate
    /// reads `win_recon10` there — the winner rebuild twin) and on u8.
    pub(super) gate_y10: Vec<u16>,
    pub(super) gate_u10: Vec<u16>,
    pub(super) gate_v10: Vec<u16>,
    /// C `cand_bf->residual` content at `non_normative_txs` time: ALL
    /// MDS3 candidates share ONE residual workspace (verified by buffer-
    /// pointer instrumentation — docs/captures/nsq_m2m3), so the buffer
    /// holds the LAST MDS3-processed candidate's whole-block DEPTH-0
    /// residual (the depth-1/2 trials write the per-depth scratch
    /// buffers, init_tx_cand_bf copies OUT of this one).
    pub(super) psq_resid: Vec<i16>,
    /// bd10 twin of `psq_resid` (task #94, root #2): the LAST MDS3 candidate's
    /// whole-block depth-0 residual at TRUE 10 bits (`src10 - last.pred10`).
    /// C's `non_normative_txs` (product_coding_loop.c:9180) transforms +
    /// quantizes this at `EB_TEN_BIT` (Q10 tables, `svt_aom_highbd_quantize_b`)
    /// to derive `min_nz_h`/`min_nz_v` — the counts the `skip_by_sq_txs` NSQ
    /// gate reads. Deciding that gate on the bd8 residual + Q8 quant flips
    /// which NSQ shapes are pruned (H-vs-V), so the port over/under-splits at
    /// bd10. Empty on the u8 path (bd8 keeps `psq_resid`, byte-unchanged).
    pub(super) psq_resid10: Vec<i32>,
    /// bd10 mode funnel (task #94): the winner's TRUE 10-bit recon (w×h
    /// raster), reconstructed by `evaluate_leaf` from the bd10 canvas when
    /// `FunnelCtx::y_recon10` is `Some`. `commit_leaf` writes it back into the
    /// canvas for the next block's neighbour prediction. Empty on the u8 path.
    pub(super) win_recon10: Vec<u16>,
    /// The winner's TRUE 10-bit CHROMA recon (cw*chh each) — the chroma twins
    /// of `win_recon10`, written into the bd10 chroma canvases by
    /// `commit_leaf`. Empty unless the bd10 full-RD funnel is active.
    pub(super) win_u_recon10: Vec<u16>,
    pub(super) win_v_recon10: Vec<u16>,
}

impl LeafEval {
    /// C `blk_ptr->cost` (mode_decision.c:3880-3883): the winner's cost
    /// REPRICED under the SB lambda (`full_sb_lambda_md`), NOT the tuned
    /// block lambda that priced the MDS3 candidate race — block-lambda
    /// tuning affects per-block candidate selection, but every
    /// inter-depth/partition decision compares on the SB lambda.
    /// `total_rate`/`full_dist` carry every arm's writeback (skip mode
    /// included), so this is the same RDCOST recompute C runs after
    /// winner select. The partition-rate term the depth walk adds is
    /// still on top.
    pub(crate) fn block_cost(&self, sb_lambda: u64) -> u64 {
        rdcost(sb_lambda, self.win.total_rate, self.win.full_dist)
    }

    /// IBC chunk 8: whether the winner is an IntraBC candidate — the C
    /// `block_data[PART_N][0]->block_mi.use_intrabc` the NSQ parent gate
    /// reads (mode_decision.c:3608-3612).
    pub(crate) fn used_ibc(&self) -> bool {
        self.win.ibc.is_some()
    }

    /// C `cnt_nz_coeff` (sum of the winner's luma txb eobs,
    /// product_coding_loop.c:7166-7168).
    pub(crate) fn cnt_nz_coeff(&self) -> u32 {
        self.win.txb_eob.iter().map(|&e| e as u32).sum()
    }

    /// C `blk_ptr->total_rate` (the winner's full rate) and `full_dist`
    /// — inputs to the NSQ component-multiple gate.
    pub(crate) fn total_rate(&self) -> u64 {
        self.win.total_rate
    }

    pub(crate) fn full_dist(&self) -> u64 {
        self.win.full_dist
    }

    /// Winner INTRA luma mode (`Cand::mode`). **This is NOT C's
    /// `block_mi.mode` on an inter winner** — an inter candidate is injected
    /// with `mode: 0` because an inter block codes no intra y_mode, and its
    /// real mode lives in [`InterCand::mode`]. Use [`Self::block_mi_mode`]
    /// wherever C reads `blk_ptr->block_mi.mode`.
    pub(crate) fn mode(&self) -> u8 {
        self.win.mode
    }

    /// C `blk_ptr->block_mi.mode` — the UNIFIED mode field, which holds the
    /// inter mode (`NEARESTMV`=13 .. `NEW_NEWMV`=24) on an inter block and the
    /// intra mode on an intra one.
    ///
    /// The port splits that one C field in two: `Cand::mode` carries the intra
    /// y_mode (0 on an inter candidate, because an inter block codes none) and
    /// `Cand::inter.mode` carries the inter mode. Anything transcribing a C
    /// `switch (blk->block_mi.mode)` must read THIS, or it silently sees
    /// `DC_PRED` for every inter block. That is exactly the defect
    /// `docs/INTER-ENCODE-PLAN.md` §1z³⁵ measured in `depth_refine`'s NSQ
    /// recon-distortion gate.
    pub(crate) fn block_mi_mode(&self) -> u8 {
        match self.win.inter.as_ref() {
            Some(ic) => ic.mode as u8,
            None => self.win.mode,
        }
    }

    /// NSQDBG only: the inter winner's `mode rf mv0 mv1` joined against C's
    /// CINTER/INJC fields; "-" on a non-inter winner.
    #[cfg(feature = "std")]
    pub(crate) fn dbg_inter(&self) -> String {
        match self.win.inter.as_ref() {
            Some(ic) => alloc::format!(
                "imode={} irf={},{} imv0={},{} imv1={},{}",
                ic.mode as u8,
                ic.ref_frame[0],
                ic.ref_frame[1],
                ic.mv[0].y,
                ic.mv[0].x,
                ic.mv[1].y,
                ic.mv[1].x
            ),
            None => "-".to_string(),
        }
    }

    /// Winner tx_depth (diagnostic; only read by the std-gated NSQDBG dumps).
    #[cfg(feature = "std")]
    pub(crate) fn tx_depth(&self) -> u8 {
        self.win.tx_depth
    }

    /// Winner uv_mode (diagnostic — 13 == UV_CFL_PRED; std-gated NSQDBG only).
    #[cfg(feature = "std")]
    pub(crate) fn uv_mode(&self) -> u8 {
        self.win.uv
    }

    pub(crate) fn block_has_coeff(&self) -> bool {
        self.win.block_has_coeff
    }

    /// NSQDBG only: winner per-txb tx types / luma eobs as "a,b,c" strings,
    /// plus chroma eobs — joined against C's CLEAF dump to catch coeff-level
    /// (tx_type/RDOQ) divergence that mode/uv/txd comparison misses.
    /// std-only (returns `String`; only consumed by the std-gated NSQDBG dumps).
    #[cfg(feature = "std")]
    pub(crate) fn dbg_txb_types(&self) -> String {
        let v: Vec<String> = self.win.txb_type.iter().map(|t| t.to_string()).collect();
        v.join(",")
    }

    #[cfg(feature = "std")]
    pub(crate) fn dbg_txb_eobs(&self) -> String {
        let v: Vec<String> = self.win.txb_eob.iter().map(|e| e.to_string()).collect();
        v.join(",")
    }

    #[cfg(feature = "std")]
    pub(crate) fn dbg_uv_eobs(&self) -> (u16, u16) {
        (self.win.u_eob, self.win.v_eob)
    }

    /// NSQDBG only: the winner's filter-intra mode (0 == FI off/none for
    /// non-DC winners; distinguishes FILTER_* candidates from plain DC).
    #[cfg(feature = "std")]
    pub(crate) fn dbg_fi(&self) -> u8 {
        self.win.fi
    }

    /// NSQDBG only: the winner's luma + chroma angle deltas.
    #[cfg(feature = "std")]
    pub(crate) fn dbg_deltas(&self) -> (i8, i8) {
        (self.win.delta, self.win.uv_delta)
    }

    /// NSQDBG only: the winner's per-txb quantized DC levels.
    #[cfg(feature = "std")]
    pub(crate) fn dbg_qdcs(&self) -> String {
        let v: Vec<String> = self.win.txb_q.iter().map(|q| q[0].to_string()).collect();
        v.join(",")
    }

    /// NSQDBG only: the winner's whole-block depth-0 luma prediction.
    #[cfg(feature = "std")]
    pub(crate) fn dbg_pred(&self) -> &[u8] {
        &self.win.pred
    }

    /// NSQDBG only: the winner's 10-bit depth-0 luma prediction.
    #[cfg(feature = "std")]
    pub(crate) fn dbg_pred10(&self) -> &[u16] {
        &self.win.pred10
    }

    /// The quad-dist gate recon planes (see the `gate_y` field doc).
    pub(crate) fn gate_y(&self) -> &[u8] {
        &self.gate_y
    }

    pub(crate) fn gate_uv(&self) -> (&[u8], &[u8]) {
        (&self.gate_u, &self.gate_v)
    }

    /// The 10-bit quad-dist gate planes (see the `gate_y10` field doc) —
    /// populated only at bypass_encdec=1; empty elsewhere, where the gate
    /// reads [`win_recon10`](Self::win_recon10) instead.
    pub(crate) fn gate_y10(&self) -> &[u16] {
        &self.gate_y10
    }

    pub(crate) fn gate_uv10(&self) -> (&[u16], &[u16]) {
        (&self.gate_u10, &self.gate_v10)
    }

    /// bd10 (task #94, root #2): the 10-bit twin of [`gate_y`](Self::gate_y) for
    /// the NSQ recon-dist gate. C's `calc_scr_to_recon_dist_per_quadrant`
    /// (product_coding_loop.c:8065) reads `cand_bf->recon` through
    /// `svt_full_distortion_kernel16_bits` at `hbd_md`, i.e. the 10-bit recon —
    /// while `gate_y` is the MSB-truncated u8 proxy. At bypass_encdec=0
    /// (preset <= 3) `cand_bf->recon` is the winner's final (winning-depth)
    /// recon, whose bd10 twin is exactly `win_recon10`. Empty on the u8 path.
    pub(crate) fn win_recon10(&self) -> &[u16] {
        &self.win_recon10
    }

    /// bd10 twin of [`gate_uv`](Self::gate_uv) — the winner's 10-bit chroma
    /// recon (chroma has no tx-depth split, so the winner recon is unambiguous).
    /// Empty unless the bd10 chroma full loop ran.
    pub(crate) fn win_uv_recon10(&self) -> (&[u16], &[u16]) {
        (&self.win_u_recon10, &self.win_v_recon10)
    }

    /// The shared MDS3 residual-workspace state (C `cand_bf->residual`,
    /// consumed by the psq gate): the LAST MDS3 candidate's depth-0
    /// residual.
    pub(crate) fn psq_resid(&self) -> &[i16] {
        &self.psq_resid
    }

    /// The bd10 twin of [`psq_resid`](Self::psq_resid): the last MDS3
    /// candidate's depth-0 residual at TRUE 10 bits. Empty on the u8 path.
    pub(crate) fn psq_resid10(&self) -> &[i32] {
        &self.psq_resid10
    }

    /// The walk/entropy-pass view of the winner.
    ///
    /// Takes `self` and MOVES the winner's seven owned buffers into the
    /// `LeafChoice` rather than cloning them. They were cloned only because
    /// this used to run BEFORE `commit_leaf`, which borrows the `LeafEval`;
    /// `commit_leaf` reads none of `to_choice`'s output and `to_choice` reads
    /// none of `commit_leaf`'s side effects, so both callers simply commit
    /// first and convert second. Same bytes, seven fewer allocate+memcpy+free
    /// round trips per coded block.
    pub(crate) fn into_choice(self) -> LeafChoice {
        let cand = self.win;
        // C `svt_aom_product_full_mode_decision{,_light_pd1}` commit OR —
        // `blk_ptr->block_mi.skip_mode |= !blk_ptr->block_has_coeff` whenever
        // the winner's `cand->skip_mode_allowed` (mode_decision.c:3737-3745 /
        // :3957-3965). The committed skip_mode flag is therefore the
        // full-cost arm's decision OR "eligible winner produced no
        // coefficients"; C sets it even on candidates whose stage evals
        // never won the skip-mode cost comparison.
        let mut inter = cand.inter;
        if let Some(i) = inter.as_deref_mut() {
            if i.skip_mode_allowed {
                i.skip_mode |= !cand.block_has_coeff;
            }
        }
        LeafChoice {
            mode: cand.mode,
            angle_delta: cand.delta,
            fi_mode: cand.fi,
            uv_mode: cand.uv,
            uv_angle_delta: cand.uv_delta,
            tx_depth: cand.tx_depth,
            txb_qcoeffs: cand
                .txb_q
                .into_iter()
                .map(crate::vecpool::PoolVec::into_vec)
                .collect(),
            txb_eobs: cand.txb_eob.into_vec(),
            txb_tx_types: cand.txb_type.into_vec(),
            u_qcoeffs: cand.u_q.into_vec(),
            v_qcoeffs: cand.v_q.into_vec(),
            u_eob: cand.u_eob,
            v_eob: cand.v_eob,
            u_recon: cand.u_recon.into_vec(),
            v_recon: cand.v_recon.into_vec(),
            cfl_alpha_idx: cand.cfl_alpha_idx,
            cfl_alpha_signs: cand.cfl_alpha_signs,
            palette: cand.palette,
            ibc: cand.ibc,
            inter,
        }
    }
}

/// Where this leaf is, what shape it is, and the neighbour-derived contexts
/// that go with it -- C `blk_geom` plus
/// `svt_aom_coding_loop_context_generation`.
///
/// Derived once at the top of a leaf evaluation and unchanged for its
/// lifetime, which is why it is a named value rather than two dozen locals
/// sharing one enormous scope.
///
/// Fields are added when a reader exists, never before -- `skip_ctx`,
/// `blk_crop` and `aligned_dims` each arrived with the stage that reads them.
#[derive(Clone, Copy)]
pub(super) struct LeafGeom {
    /// Luma block dims.
    pub(super) w: usize,
    pub(super) h: usize,
    /// Luma origin in the (aligned) frame.
    pub(super) abs_x: usize,
    pub(super) abs_y: usize,
    /// C `is_chroma_reference` (common_utils.h:315): sub-8 blocks carry chroma
    /// only at odd mi in the sub-8 dimension.
    pub(super) has_uv: bool,
    /// Prediction geometry for the luma unit: availability tables and the
    /// frame-edge clamps, taken against the ALIGNED extent (C
    /// `mb_to_right_edge`/`mb_to_bottom_edge`, NOT the recon buffer's shape --
    /// see the issue #15 defect 2 note in CLAUDE.md).
    pub(super) y_geom: UnitGeom,
    /// C `get_filt_type` for luma: the above/left coded modes' smoothness.
    pub(super) filt_type_y: i32,
    /// C `BLOCK_SIZE` index for this block's dims.
    pub(super) bsize_idx: usize,
    /// C `is_cfl_allowed` (both dims <= 32), as the 0/1 index the rate tables
    /// want.
    pub(super) cfl_allowed: usize,
    /// Angle deltas are only signalled at >= 8x8 (C `av1_use_angle_delta`).
    pub(super) use_angle: bool,
    /// C `svt_aom_filter_intra_allowed_bsize` (both dims <= 32).
    pub(super) fi_allowed_bsize: bool,
    /// Neighbour-derived intra-mode contexts.
    pub(super) above_ctx: usize,
    pub(super) left_ctx: usize,
    /// C `ctx->is_inter_ctx` — `svt_av1_get_intra_inter_context` over the
    /// neighbours' `is_inter_block`. Read only on a NON-I-slice, where an
    /// intra candidate pays the `is_inter = 0` flag; 0 (C's own initial
    /// value) on a key frame, where no such symbol exists.
    pub(super) is_inter_ctx: usize,
    /// Real skip-coeff context, or 0 when the config does not price it.
    pub(super) skip_ctx: usize,
    /// Spatial-distortion crop for the whole-block luma txb (C
    /// `cropped_tx_width`/`_height`). The identity off a straddling block.
    pub(super) blk_crop: (usize, usize),
    /// The ALIGNED frame extent, as the spatial-distortion crops are taken
    /// against it. NOT the recon buffer's shape -- that mistake was issue #15
    /// defect 2.
    pub(super) aligned_dims: crate::frame_geom::FrameDims,
}

/// The 10-bit state a leaf evaluation carries, or the inert shape of it.
///
/// `active` is C's bd10 mode funnel: when the bd10 recon canvas is present the
/// MDS0 mode decision is made at TRUE 10 bits rather than on the MSB-truncated
/// u8 recon. When it is false NONE of the bd10 branches run and every path is
/// byte-identical to the 8-bit encoder.
///
/// A borrowing VIEW: the buffers live in the leaf evaluation itself (later
/// stages read them directly), so this names the set without owning it.
#[derive(Clone, Copy)]
pub(super) struct LeafBd10<'a> {
    /// The bd10 LUMA mode funnel is on for this leaf.
    pub(super) active: bool,
    /// Block-local 10-bit luma source (real u16 samples when the caller
    /// supplied a native HBD source, else the same `u8 << shift` widening).
    /// Empty when `active` is false.
    pub(super) blk_y_src10: &'a [u16],
    /// C `fast_lambda_md[1]` -- the MDS0 fast-cost lambda.
    pub(super) lambda_fast: u64,
    /// The MDS1/MDS3 inputs at true depth. `None` on every u8 path AND on a
    /// bd10 leaf where only the MDS0 funnel is enabled.
    pub(super) rd: &'a Option<Bd10Rd>,
    /// The bypass-encdec MDS3 `hbd_md = 2` bump ([`FunnelCtx::mds3_hbd`]):
    /// `active` (plumbing — canvases, `pred10` buffers) is on, but MDS0's
    /// fast-cost metrics and MDS1 stay in the 8-bit domain; only MDS3 sees
    /// `rd`. Inject sites that DECIDE at `active` must consult this and stay
    /// u8 when it is set.
    pub(super) mds3_hbd: bool,
}

/// The palette-flag rates for this leaf.
///
/// Per-leaf constants (they depend on the block size and the neighbour palette
/// grid, not on any candidate), read by both candidate injection and MDS3.
#[derive(Clone, Copy)]
pub(super) struct PalFlagRates {
    /// C `svt_aom_allow_palette` on the LUMA bsize.
    pub(super) allow: bool,
    /// C `svt_aom_get_palette_mode_ctx` (rd_cost.c:583): the above+left count
    /// of palette-coded neighbours, 0..=2. Zero until a palette candidate wins
    /// a neighbour, so non-screen content is byte-identical.
    pub(super) mode_ctx: usize,
    /// Cost of the "no luma palette" flag.
    pub(super) y_no: u64,
    /// Cost of the "no chroma palette" flag, `use_palette_y = 0` row.
    pub(super) uv_no: u64,
    /// The same flag on the `use_palette_y = 1` row -- what a luma-palette
    /// candidate pays (rd_cost.c:518-520).
    pub(super) uv_no_y1: u64,
}

/// How the caller consumes [`TxUnitOut::bits`] — C's coefficient-rate tier for
/// this call site.
///
/// C's rate tiers are an `if / else if / else` and the real estimator is NEVER
/// called when a closed form applies (`product_coding_loop.c:4914-4934`, and
/// identically `:5540-5564`, `:5883-5890`). This enum carries that structure to
/// the one place that can act on it. It is NOT a "this value is dead" hint: on
/// [`RateMode::Lvl0Closed`] `bits` is still exactly the number the consumer
/// uses, it is just produced by the closed form directly instead of by
/// [`cost_coeffs_txb`] and then overwritten.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RateMode {
    /// The real per-coefficient entropy cost (C `svt_aom_txb_estimate_coeff_bits`).
    Exact,
    /// C `coeff_rate_est_lvl == 0` on the `perform_tx_partitioning` path:
    /// `th = (txw*txh) >> 6; eob < th ? 6000 + eob*1000 : 3000 + eob*100`
    /// (`product_coding_loop.c:5540-5564`). The port used to compute the exact
    /// rate inside `tx_unit` and then discard it in the depth loop; computing
    /// the closed form here instead is the SAME ARITHMETIC, so no deadness
    /// argument is involved.
    Lvl0Closed,
    /// C `perform_dct_dct_tx_light_pd1`'s luma coefficient-rate tier
    /// (product_coding_loop.c:5539-5564), parameterized by the LIGHT signal's
    /// `coeff_rate_est_lvl` (NOT `frame.cfg.coeff_rate_est_lvl`):
    ///   `th = (txbwidth*txbheight) >> 6` (the 32-capped TX dims);
    ///   `eob < th && (lvl >= 2 || lvl == 0)` -> `6000 + eob*1000`;
    ///   `eob >= th && lvl == 0`              -> `6000 + eob*400`;
    ///   otherwise (lvl 1, or lvl >= 2 with `eob >= th`) -> the exact
    ///   `cost_coeffs_txb`. The `eob == 0` early exit (dists 0, bits 6000) is
    ///   the caller's, not this tier's.
    LightPd1(u8),
}

/// C's two tx-shortcut behaviours inside the TX unit
/// (`tx_shortcut_ctrls`, enc_mode_config.c:6722).
///
/// `#[derive(Default)]` gives the all-false struct — C's level-0
/// (`tx_shortcut_level = 0`, always on a still).
#[derive(Clone, Copy, Default)]
pub(crate) struct TxGate<'a> {
    pub hbd_rdoq_rates: Option<(&'a crate::quant::TxbCosts, &'a crate::quant::EobCosts)>,
    /// `tx_search_skip_flag` (product_coding_loop.c:5413/6990): the MDS3
    /// `bypass_tx_th` shortcut — C skips residual + forward transform +
    /// quantize and writes `eob = 0` (recon = pred copy, dist = spatial
    /// SSE of the prediction).
    pub skip_tx: bool,
    /// `pf_shape == N4_SHAPE` — keep only the top-left
    /// `(w>>2) x (h>>2)` transform quadrant; everything else is zeroed
    /// (transforms.c `av1_fwd_txfm2d_N4` kernels + `handle64x*_N2_N4`).
    /// Applied AFTER the forward transform, BEFORE quantize. Not applied
    /// to the lossless WHT path (C's `svt_av1_estimate_transform` selects
    /// `fwht4x4` unconditionally on a lossless 4x4).
    pub n4: bool,
    /// C `is_encode_pass` (full_loop.c's `svt_aom_quantize_inv_quantize`
    /// param): set ONLY from the post-decision encode pass
    /// ([`super::enc_pass`]) — it arms the encode-only quantization arms
    /// (Ghost Robot's luma noise normalization; the chroma light-RDOQ
    /// caller sites). Mode-decision callsites all leave it false, which
    /// is what keeps evaluation coefficients unnormalized — the phase
    /// C's winner selection actually saw.
    pub enc_pass: bool,
    /// C `svt_aom_quantize_inv_quantize`'s encode-pass chroma light-RDOQ
    /// (full_loop.c:2153-2168) exists only in the Ratchet fork — mainline
    /// svt-av1 has no `light_rdoq` at all. FALSE on mainline and on every
    /// mode-decision call.
    pub hdr_fork: bool,
    /// C `static_config.noise_norm_strength` — fork-only (mainline svt-av1
    /// has no noise normalization at all), 0 outside the fork. Arms the
    /// encode-pass luma noise normalization in the bd10 tx unit.
    pub noise_norm_strength: u8,
    /// C `svt_use_qmpsnr`'s `tx_search` input. Only `tx_type_search` sets it;
    /// full-loop MD and the encode pass rely on `scs->allintra` instead.
    pub tx_search: bool,
    /// Video `tx_type_search` restriction (`only_dct_dct`): when spatial mode
    /// decision is active (`!allintra`), `DCT_DCT`-only searches retain spatial
    /// costs instead of switching to QM-PSNR weights.
    pub qmpsnr_only_dct: bool,
    /// Test-only hook under `fallible-alloc` to trigger a deterministic OOM inside
    /// `tx_unit_inner` / `tx_unit_hbd_screened`.
    #[cfg(all(test, feature = "fallible-alloc"))]
    pub(crate) fail_alloc: bool,
}
