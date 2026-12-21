//! Rate tables — `md_rate_estimation` over a given frame context.
//!
//! Split out of `leaf_funnel.rs` on 2026-08-16 (11,247 lines).
//! PURE CODE MOVEMENT: every item keeps its name, order and effective
//! visibility (file-private became `pub(super)`, the same scope).

use super::*;

// ---------------------------------------------------------------------------
// Rate tables (md_rate_estimation over a given frame context)
// ---------------------------------------------------------------------------

/// Mode-syntax + coefficient rate tables for one SB's frame context —
/// C `MdRateEstimationContext` slices the funnel consumes, built by
/// `svt_aom_estimate_syntax_rate` + `svt_aom_estimate_coefficients_rate`
/// from `pcs->ec_ctx_array[sb]` (enc_dec_process.c:3024-3043). Single-SB
/// frames always use the default contexts (`md_frame_context`).
pub struct MdRates {
    /// kf y mode: [above_ctx][left_ctx][mode] (y_mode_fac_bits).
    pub kf_y: [[[i32; 13]; 5]; 5],
    /// C `mb_mode_fac_bits[BlockSize_GROUPS][INTRA_MODES]`, from
    /// `fc.y_mode_cdf` — the table an intra candidate on a NON-I-slice is
    /// priced with (`svt_aom_intra_fast_cost`, rd_cost.c:558-560), where
    /// [`Self::kf_y`] contributes ZERO instead (`:568-570`). The two are
    /// exclusive, not additive.
    pub mb_mode: [[i32; 13]; 4],
    /// C `intra_inter_fac_bits[INTRA_INTER_CONTEXTS][2]`. An intra candidate
    /// on a NON-I-slice pays `[ctx][0]` for the `is_inter = 0` flag
    /// (rd_cost.c:624-626); an I-slice codes no such symbol.
    pub intra_inter: [[i32; 2]; crate::entropy::context::INTRA_INTER_CONTEXTS],
    /// uv mode: [cfl_allowed][y_mode][uv_mode] (intra_uv_mode_fac_bits).
    pub uv: [[[i32; 14]; 13]; 2],
    /// angle_delta: [dir_mode - V][3 + delta] (angle_delta_fac_bits).
    pub angle: [[i32; 7]; 8],
    /// filter_intra flag: [block_size_index][used] (filter_intra_fac_bits).
    pub fi_flag: [[i32; 2]; 22],
    /// filter_intra_mode: [fi_mode] (filter_intra_mode_fac_bits).
    pub fi_mode: [i32; 5],
    /// skip flag: [skip_ctx][skip] (skip_fac_bits).
    pub skip: [[i32; 2]; 3],
    /// tx size: [tx_size_cat][tx_size_ctx][depth] (tx_size_fac_bits).
    pub tx_size: [[[i32; 3]; 3]; 4],
    /// intra tx-type signalling: costs derived on demand from this
    /// context's `intra_ext_tx_cdf` (av1_transform_type_rate_estimation).
    pub intra_ext_tx: [[i32; 17]; 13 * 4 * 3],
    /// CfL alpha rate: [joint_sign][plane][alpha_idx] (cfl_alpha_fac_bits,
    /// md_rate_estimation.c:192-213). Plane U already carries the joint-sign
    /// rate added in; plane V is the magnitude cost alone.
    pub cfl_alpha_fac_bits: [[[i32; 16]; 2]; 8],
    /// No-palette y flag cost `palette_ymode_fac_bits[bctx][mode_ctx][0]`
    /// (rd_cost.c:582-584). Indexed by the palette bsize ctx AND the
    /// neighbor palette-mode ctx (C `svt_aom_get_palette_mode_ctx`, 0..=2 —
    /// count of above/left neighbours whose luma palette_size>0). Priced into
    /// DC candidates' luma rate when allow_palette. Row `[_][0]` is the
    /// pre-#71 no-neighbour value (bit-identical for non-screen content).
    pub palette_y_no: [[i32; 3]; 7],
    /// No-palette uv flag cost `palette_uv_mode_fac_bits[use_palette_y][0]`
    /// (rd_cost.c:514-520, inside svt_aom_get_intra_uv_fast_rate) — part of
    /// EVERY UV_DC chroma fast rate when allow_palette. Indexed by
    /// `use_palette_y` (C `cand->palette_size[0] > 0`): `[0]` for a regular
    /// candidate (y-palette off), `[1]` for a palette candidate (y-palette
    /// on). The rows DIFFER — `[1][0]` is dearer (icdf 11280 vs 307) — so a
    /// palette candidate that priced the `[0]` row under-costs its own chroma
    /// flag, biasing the palette-vs-regular RD tie toward palette (a #71
    /// over-picking lever). `use_palette_uv` is hard-0 (chroma palette dead).
    pub palette_uv_no: [i32; 2],
    /// palette_y_mode YES flag cost `palette_ymode_fac_bits[bctx][mode_ctx][1]`
    /// (rd_cost.c:582-584) — the n>0 arm palette candidates price. Same
    /// `[bctx][mode_ctx]` indexing as [`Self::palette_y_no`].
    pub palette_y_yes: [[i32; 3]; 7],
    /// palette_y_size fac bits [bsize ctx][n-2] (md_rate_estimation.c:167).
    pub palette_ysize: [[i32; 7]; 7],
    /// palette_y_color_index fac bits [n-2][color ctx][idx<n]
    /// (md_rate_estimation.c:~180; row width = n symbols).
    pub palette_ycolor: [[[i32; 8]; 5]; 7],
    /// `use_intrabc` flag cost `intrabc_fac_bits[use_intrabc]`
    /// (md_rate_estimation.c:253-255, from `fc->intrabc_cdf`; default CDF
    /// AOM_CDF2(30531) gives `[51, 1982]`). C fills it only when
    /// `allow_intrabc` (leaving stale memory otherwise); the port fills
    /// unconditionally — the sole consumers are gated on the same
    /// frame-level flag (rd_cost.c:629-631 / :531-545), so the value is
    /// unread on non-IBC frames. Per-SB cadence: rebuilt with the rest of
    /// this struct from the avg'd snapshot (`update_se` is 1 at the
    /// funnel's CDF levels — enc_dec_process.c:2901-2909).
    pub intrabc_fac_bits: [i32; 2],
    /// INTER tx-type signalling costs from `inter_ext_tx_cdf` (IBC chunk 7:
    /// `inter_tx_type_fac_bits[eset][square_tx_size][tx_type]`,
    /// md_rate_estimation.c:~215 — the `is_inter` arm of
    /// `av1_txt_rate_est`). Only IntraBC candidates read these here.
    pub inter_ext_tx: [[i32; 17]; 4 * 4],
    /// `txfm_partition` split costs (`txfm_partition_fac_bits[ctx][split]`,
    /// md_rate_estimation.c:222, from `fc->txfm_partition_cdf`) — the
    /// inter var-tx tx_size rate rows (`cost_tx_size_vartx`, rd_cost.c
    /// :1591-1650). IntraBC-only consumers.
    pub txfm_partition_fac_bits: [[i32; 2]; crate::entropy::context::TXFM_PARTITION_CONTEXTS],
    /// Coefficient cost tables (svt_aom_estimate_coefficients_rate).
    pub coeff: alloc::boxed::Box<CoeffCostTables>,
}

/// C `av1_ext_tx_used[set][tx_type]` accessor for the pack's IntraBC
/// chroma follows-luma tx-type rule (tx_type_search,
/// product_coding_loop.c:5091-5096).
pub(crate) fn ext_tx_used(set_type: usize, tx_type: usize) -> bool {
    AV1_EXT_TX_USED[set_type][tx_type] != 0
}

/// C `sort_fast_cost_based_candidates` / `sort_full_cost_based_candidates`
/// (product_coding_loop.c:1415 / :1438): the swap-on-`<` exchange sort
/// `for i { for j>i { if cost[j] < cost[i] swap(i,j) } }`.
///
/// NOT stable: a swap displaces the element at `i` down to `j`, so when a
/// strictly-smaller element appears AFTER a group of equal-cost elements,
/// the group's first member is moved to the smaller element's position —
/// behind the rest of its tie group. On all-distinct keys the result equals
/// a stable ascending sort, so substituting this for `sort_by_key` is
/// byte-inert except on exact cost ties — where THIS order is the one C's
/// stage counts truncate (which candidates survive into MDS3).
pub(super) fn c_exchange_sort_by(idx: &mut [usize], cost: impl Fn(usize) -> u64) {
    let n = idx.len();
    for i in 0..n.saturating_sub(1) {
        for j in (i + 1)..n {
            if cost(idx[j]) < cost(idx[i]) {
                idx.swap(i, j);
            }
        }
    }
}

/// C `av1_ext_tx_used[EXT_TX_SET_TYPES][TX_TYPES]` (definitions.h) —
/// which tx types each ext set admits. Shared by `txt_search`'s set gate
/// and the IntraBC chroma follows-luma tx-type rule.
pub(super) const AV1_EXT_TX_USED: [[u8; 16]; 6] = [
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], // DCTONLY
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0], // DCT_IDTX
    [1, 1, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0], // DTT4_IDTX
    [1, 1, 1, 1, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 0, 0], // DTT4_IDTX_1DDCT
    [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0], // DTT9_IDTX_1DDCT
    [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1], // ALL16
];

/// Sentinel `intra_dir` marking a real INTER txb (`pred_mode >= NEARESTMV`)
/// through the shared `tx_unit`/`cost_coeffs_txb`/`txt_search` plumbing:
/// real intra dirs are 0..=12, so 13 is unambiguous. `MdRates::txt_rate`
/// maps it to the inter tx-type rate rows; `txt_search` maps it to the
/// inter ext-tx set.
pub(crate) const INTER_TXT_DIR: usize = 13;

/// Sentinel `intra_dir` marking an IntraBC txb. C has TWO inter predicates
/// and they disagree exactly here:
///   * `is_inter_mode(mode) || use_intrabc` — ext-tx set, tx-type rate rows,
///     `tx_org` shape — counts IBC;
///   * `pred_mode >= NEARESTMV` — `optimize_b`'s `is_inter` (the
///     `plane_rd_mult[..][is_inter]` axis) and the `cost_coeffs_txb`
///     tx-type rate (`rd_cost.c:393`) — does NOT (IBC mode is DC_PRED).
///
/// `IBC_TXT_DIR` carries the second distinction; [`inter_txt_dir`] is the
/// first.
pub(crate) const IBC_TXT_DIR: usize = 14;

/// C `is_inter_mode(mode) || use_intrabc` on the `intra_dir` encoding: true
/// for both real inter and IntraBC txbs.
#[inline]
pub(crate) fn inter_txt_dir(intra_dir: usize) -> bool {
    intra_dir == INTER_TXT_DIR || intra_dir == IBC_TXT_DIR
}

pub(super) fn costs_from_cdf<const N: usize>(cdf: &[u16]) -> [i32; N] {
    let mut out = [0i32; N];
    crate::quant::syntax_rate_from_cdf(&mut out, cdf);
    out
}

/// Build the funnel's rate tables from a (possibly chained) frame context
/// pair. `fc` carries the mode CDFs, `cfc` the coefficient CDFs.
pub fn build_md_rates(fc: &FrameContext, cfc: &cc::CoeffFc) -> alloc::boxed::Box<MdRates> {
    // Every field is written by the fills below, so build them by value:
    // the all-zeros `Box::new` literal used to pay a ~25KB store pass per
    // call that nothing ever read.
    let mut palette_y_no = [[0i32; 3]; 7];
    let mut palette_y_yes = [[0i32; 3]; 7];
    let mut palette_ysize = [[0i32; 7]; 7];
    for b in 0..7 {
        // palette_ymode_fac_bits[bsize_ctx][mode_ctx][yes/no] — all 3
        // neighbor mode-ctx rows (C default_palette_y_mode_cdf, 7x3x2).
        for m in 0..3 {
            let c2 = costs_from_cdf::<2>(&fc.palette_y_mode_cdf[b][m]);
            palette_y_no[b][m] = c2[0];
            palette_y_yes[b][m] = c2[1];
        }
        palette_ysize[b] = costs_from_cdf::<7>(&fc.palette_y_size_cdf[b]);
    }
    let palette_ycolor = core::array::from_fn(|n| {
        core::array::from_fn(|c| {
            // Row width = n+2 symbols; syntax_rate_from_cdf reads to the
            // terminator, so slice per-row like the uv 13/14 handling.
            let nsym = n + 2;
            let mut full = [0i32; 8];
            let mut tmp = [0i32; 8];
            // #71: the palette color-index MAP cost uses the FRAME-INIT
            // (default) CDF, NOT the per-SB-chained `fc`. C's MD-side
            // `update_palette_cdf` (md_rate_estimation.c:733-759) advances
            // ONLY palette_y_mode / palette_y_size — it NEVER touches
            // palette_y_color_index_cdf — so `palette_ycolor_fac_bitss` stays
            // at its frame-init value for every SB (measured: constant across
            // the whole frame). Building it from the chained `fc` (which the
            // port's full-walk chain sim adapts via write_palette_map_tokens)
            // drifted the map rate on 2nd+ palette blocks (graph p6 q5
            // mi(14,46): port 18875 vs C 17858) and flipped the palette-vs-
            // regular near-tie. The DEFAULT const == the frame-init fc, so
            // this is a no-op on the (default-fc) non-chain call sites and on
            // non-screen frames (palette_ycolor unused).
            crate::quant::syntax_rate_from_cdf(
                &mut tmp[..nsym],
                &crate::entropy::default_cdfs::PALETTE_Y_COLOR_INDEX_CDF[n][c],
            );
            full[..nsym].copy_from_slice(&tmp[..nsym]);
            full
        })
    });
    let uv = core::array::from_fn(|cfl| {
        core::array::from_fn(|y| {
            let mut c = [0i32; 14];
            // CFL-disallowed rows have 13 symbols; cost fn reads the CDF
            // up to the terminator, so slice per-row width.
            if cfl == 0 {
                let mut c13 = [0i32; 13];
                crate::quant::syntax_rate_from_cdf(&mut c13, &fc.uv_mode_cdf[cfl][y]);
                c[..13].copy_from_slice(&c13);
            } else {
                crate::quant::syntax_rate_from_cdf(&mut c, &fc.uv_mode_cdf[cfl][y]);
            }
            c
        })
    });
    // CfL alpha rate table (md_rate_estimation.c:192-213). sign_fac_bits
    // over cfl_sign_cdf; per joint_sign, each plane's magnitude costs from
    // cfl_alpha_cdf[CFL_CONTEXT_{U,V}] (zero-sign plane -> all-0); then the
    // joint-sign rate is folded into plane U only (matching the syntax:
    // sign coded once, U/V magnitudes follow).
    let cfl_alpha_fac_bits = {
        use crate::entropy::context as ctx;
        let mut bits = [[[0i32; 16]; 2]; 8];
        let mut sign_fac_bits = [0i32; ctx::CFL_JOINT_SIGNS];
        crate::quant::syntax_rate_from_cdf(&mut sign_fac_bits, &fc.cfl_sign_cdf);
        for js in 0..ctx::CFL_JOINT_SIGNS {
            if ctx::cfl_sign_u(js) != 0 {
                crate::quant::syntax_rate_from_cdf(
                    &mut bits[js][0],
                    &fc.cfl_alpha_cdf[ctx::cfl_context_u(js)],
                );
            }
            if ctx::cfl_sign_v(js) != 0 {
                crate::quant::syntax_rate_from_cdf(
                    &mut bits[js][1],
                    &fc.cfl_alpha_cdf[ctx::cfl_context_v(js)],
                );
            }
            for u in 0..16 {
                bits[js][0][u] += sign_fac_bits[js];
            }
        }
        bits
    };
    alloc::boxed::Box::new(MdRates {
        kf_y: core::array::from_fn(|a| {
            core::array::from_fn(|l| costs_from_cdf(&fc.kf_y_mode_cdf[a][l]))
        }),
        // The NON-I-slice intra luma table (C `mb_mode_fac_bits`), and the
        // `is_inter = 0` flag an intra block pays only on a non-I-slice.
        mb_mode: core::array::from_fn(|g| costs_from_cdf(&fc.y_mode_cdf[g])),
        intra_inter: core::array::from_fn(|c| costs_from_cdf(&fc.intra_inter_cdf[c])),
        uv,
        angle: core::array::from_fn(|m| costs_from_cdf(&fc.angle_delta_cdf[m])),
        fi_flag: core::array::from_fn(|b| costs_from_cdf(&fc.filter_intra_cdfs[b])),
        fi_mode: costs_from_cdf(&fc.filter_intra_mode_cdf),
        skip: core::array::from_fn(|c| costs_from_cdf(&fc.skip_cdf[c])),
        tx_size: core::array::from_fn(|cat| {
            core::array::from_fn(|c| costs_from_cdf(&fc.tx_size_cdf[cat][c]))
        }),
        intra_ext_tx: core::array::from_fn(|row| costs_from_cdf(&cfc.intra_ext_tx_cdf[row])),
        cfl_alpha_fac_bits,
        palette_y_no,
        palette_uv_no: [
            costs_from_cdf::<2>(&fc.palette_uv_mode_cdf[0])[0],
            costs_from_cdf::<2>(&fc.palette_uv_mode_cdf[1])[0],
        ],
        palette_y_yes,
        palette_ysize,
        palette_ycolor,
        intrabc_fac_bits: costs_from_cdf::<2>(&fc.intrabc_cdf),
        inter_ext_tx: core::array::from_fn(|row| costs_from_cdf(&cfc.inter_ext_tx_cdf[row])),
        txfm_partition_fac_bits: core::array::from_fn(|row| {
            costs_from_cdf::<2>(&fc.txfm_partition_cdf[row])
        }),
        coeff: crate::quant::build_coeff_cost_tables_from_fc(cfc),
    })
}

impl MdRates {
    /// C `av1_transform_type_rate_estimation` (rd_cost.c:107) /
    /// `av1_txt_rate_est` (product_coding_loop.c:4318): nonzero only when
    /// the tx size's ext set has > 1 type. `intra_dir` follows
    /// `fimode_to_intradir` for filter-intra blocks; the [`INTER_TXT_DIR`]
    /// sentinel selects the `is_inter` arm (IntraBC blocks — the inter
    /// ext-tx set + `inter_tx_type_fac_bits`, no intra-dir dimension).
    #[inline]
    pub(super) fn txt_rate(&self, c_tx_size: usize, intra_dir: usize, tx_type: usize) -> i32 {
        let is_inter = inter_txt_dir(intra_dir);
        if cc::ext_tx_types(c_tx_size, is_inter, false) <= 1 {
            return 0;
        }
        let set_type = cc::ext_tx_set_type(c_tx_size, is_inter, false);
        let eset = cc::EXT_TX_SET_INDEX[usize::from(is_inter)][set_type];
        if eset == 0 {
            return 0;
        }
        let sq_tx = cc::TXSIZE_SQR_MAP[c_tx_size];
        // SHIPPED-C QUIRK, second half (md_rate_estimation.c:225-243): C's
        // `{intra,inter}_tx_type_fac_bits` are indexed by the RAW `TxType`,
        // and `svt_aom_get_syntax_rate_from_cdf(..., av1_ext_tx_inv[set])`
        // SCATTERS the per-symbol costs into only the tx types that belong to
        // `set`. Every other entry keeps its zero-init value, so a query for a
        // tx type OUTSIDE the row's set reads a literal 0 — it is not a symbol
        // lookup at all.
        //
        // This port keeps the tables SYMBOL-indexed, so it has to reproduce
        // that "unpopulated entry" explicitly. Without the guard,
        // `AV1_EXT_TX_IND[set][out_of_set_type]` is 0 (that table's own
        // filler) and the out-of-set query silently returns SYMBOL 0's cost,
        // which is a real, large rate.
        //
        // The only caller that can query out-of-set is the IntraBC coeff cost
        // via the `cost_dir` remap in `cost_coeffs_txb` (the tx type comes
        // from the INTER search set while the row read is the INTRA set).
        // MEASURED on gb82-sc graph.png 512x512 q63 preset 2, block mi(8,80)
        // (a 32x32 IntraBC leaf), luma txb (16,0) 16x16 with V_DCT: C prices
        // the tx type at 0 (V_DCT is in the INTER 16x16 set DTT9_IDTX_1DDCT
        // but not the INTRA one, DTT4_IDTX) for a txb cost of 2808; the port
        // charged symbol 0 (= IDTX, 2489) for 5297, which flipped the per-txb
        // TXT winner to DCT_DCT/eob=0 where C codes V_DCT/eob=1.
        if AV1_EXT_TX_USED[set_type][tx_type] == 0 {
            return 0;
        }
        let sym = cc::AV1_EXT_TX_IND[set_type][tx_type];
        if is_inter {
            self.inter_ext_tx[eset as usize * 4 + sq_tx][sym]
        } else {
            let row = (eset as usize * 4 + sq_tx) * 13 + intra_dir;
            self.intra_ext_tx[row][sym]
        }
    }
}

// ---------------------------------------------------------------------------
// Frame-level funnel configuration
// ---------------------------------------------------------------------------

/// Frame-constant funnel parameters.
///
/// `Clone` exists for `evaluate_leaf`'s per-leaf lambda override — one clone
/// per leaf under TPL `blk_lambda_tuning` or the SSIM/IQ/MS_SSIM tunes only.
/// Every large member (`ssim_rdmult`, `tpl_rdmult`, `dv_tables`) is `Arc`'d,
/// so the clone copies scalars and refcounts, not tables.
#[derive(Clone)]
pub struct FunnelFrame {
    /// Source-specific chroma presort: pristine variance versus hybrid SAD.
    pub reference: crate::reference::SvtReference,
    /// Signed native preset, including research -1, for bit-depth-specific
    /// lambda derivation. Research omits the normal frame weight at both depths.
    pub native_preset: i8,
    /// Superblock size in MI (4px) units — C `seq_header.sb_mi_size`, 16 at
    /// SB64 and 32 at SB128 (task #91). Feeds the intra availability tables
    /// (`intra_edge::has_top_right` / `has_bottom_left`), whose
    /// `blk_row_in_sb` / `blk_col_in_sb` are `mi & (sb_mi_size - 1)` — so a
    /// block at mi_col 16 is the SB's LEFT column at SB64 but its RIGHT
    /// half at SB128, with completely different top-right / bottom-left
    /// availability. 16 for every SB64 encode, i.e. byte-neutral there.
    pub sb_mi_size: usize,
    /// `full_lambda_md[EB_8_BIT_MD]` — the kf chain at the frame qindex on a
    /// key frame, and this SUPERBLOCK's inter MD lambda on a video frame
    /// (C `svt_aom_mode_decision_configure_sb`, md_process.c:796).
    pub lambda: u64,
    /// `full_lambda_md[EB_10_BIT_MD]` — this superblock's 10-bit MD lambda,
    /// read by the bypass-encdec MDS3 `hbd_md = 2` bump
    /// (product_coding_loop.c:9649) on bd10 video frames. Zero on a key
    /// frame / still (`sb_inter_lambda` is `None` there) and on every bd8
    /// frame. Ratchet `9ff70375f` also publishes the still key-frame
    /// `EB_10_BIT_MD` lambda here when the still MDS3 bump is armed; only
    /// read when [`FunnelCtx::mds3_hbd`] is true.
    pub lambda10: u64,
    /// C `fast_lambda_md[EB_8_BIT_MD]` for this superblock — the MD motion
    /// searches' SAD-domain lambda (`svt_init_mv_cost_params`,
    /// md_subpel.c:1920-1922). ZERO on a key frame, where no inter search
    /// runs; the inter arm is the only reader.
    pub inter_fast_lambda: u32,
    /// C `ppcs->pa_me_data->ssim_rdmult_scaling_factors` + the
    /// `ed_ctx->pic_*_lambda` bases `aom_av1_set_ssim_rdmult` scales
    /// (mode_decision.c:4060-4110). `Some` exactly when the tune runs the
    /// per-block SSIM rdmult (SSIM/IQ/MS_SSIM): `evaluate_leaf` then
    /// derives THIS leaf's geometric-mean scale and replaces
    /// `full_lambda_md`/`fast_lambda_md` at both depths — C's
    /// `md_encode_block` behaviour, per BLOCK (a sub-SB leaf covers
    /// fewer 16x16 cells), not per SB. `Arc` so the per-leaf override
    /// clone is a refcount bump.
    pub ssim_rdmult: Option<alloc::sync::Arc<crate::tune::SsimRdmult>>,
    /// C's `blk_lambda_tuning` carrier — the POST-`sb_setup_lambda`
    /// `tpl_rdmult_scaling_factors` grid plus the geometry
    /// `svt_aom_set_tuned_blk_lambda` walks (`coding_loop.c:368`,
    /// `product_coding_loop.c:9041`). `Some` exactly when C's
    /// `blk_lambda_tuning` flag is live (`r0_delta_qp_md` on a TPL-valid
    /// picture); `evaluate_leaf` then derives THIS leaf's log-domain
    /// geometric-mean scale and replaces the four lambdas, taking
    /// precedence over `ssim_rdmult` (C applies the SSIM rdmult on TOP of
    /// the tuned lambdas — `aom_av1_set_ssim_rdmult`'s
    /// `blk_lambda_tuning` arm scales the context's current values — and
    /// this port's TPL path does not run the SSIM tunes).
    pub tpl_rdmult: Option<alloc::sync::Arc<crate::port_md_lambda::TplRdmult>>,
    /// C `pcs->slice_type != I_SLICE`. It selects which luma-mode rate table
    /// an INTRA candidate is priced with — `mb_mode_fac_bits[size_group]`
    /// versus the key-frame `y_mode_fac_bits[top][left]`, which are
    /// EXCLUSIVE in `svt_aom_intra_fast_cost` (rd_cost.c:558-570) — and
    /// whether it pays the `is_inter = 0` flag at all (`:624-626`).
    ///
    /// False on every still/AVIF encode, which is why this is byte-neutral
    /// there by construction.
    pub non_i_slice: bool,
    /// C `pcs->ppcs->is_highest_layer`
    /// ([`crate::port_picstruct::is_highest_layer`], `pd_process.c:5560`).
    /// With `non_i_slice` it selects the `MD_STAGE_NICS` row
    /// (`set_md_stage_counts`, product_coding_loop.c:1398: `I_SLICE ? 0 :
    /// !is_highest_layer ? 1 : 2`) and the per-stage minimum count
    /// (`:1367-1369`, 2 below picture type 2, else 1). FALSE on every
    /// picture of a flat GOP, key frames included, so the campaign's
    /// low-delay grid runs picture type 1 on every inter frame.
    pub is_highest_layer: bool,
    /// CLI qp 0..63 (qp-based threshold scaling input), after any
    /// variance-boost recentering applied to the picture-QP lane.
    pub cli_qp: u32,
    /// C `scs->static_config.qp` — the immutable configured CLI qp. C's
    /// qp-based threshold scaling reads this value even when variance boost
    /// recenters the picture qindex lane (`product_coding_loop.c:4833-4837`).
    pub static_config_qp: u32,
    /// Frame rdoq level (0 = quantize_b at MDS3 too).
    pub rdoq_level: u8,
    /// `ctx->rdoq_ctrls` for the REGULAR lane — `set_rdoq_controls(rdoq_level)`
    /// (enc_mode_config.c:3781) with `md_stage_3`'s enc-dec-bypass clear
    /// already applied (product_coding_loop.c:7163-7167: `bypass_encdec &&
    /// pd_pass == PD_PASS_1` — the funnel's regular lane is the PD1 path).
    /// The light-PD1 lane uses its own per-SB row (`LightPd1Signals::rdoq`).
    pub rdoq: crate::port_enc_mode_config::encdec::RdoqCtrls,
    /// C `scs->allintra || scs->static_config.rtc` — the first index of
    /// [`crate::quant::PLANE_RD_MULT`], the RDOQ rate weight per plane.
    /// FALSE on a video-mode frame, where CHROMA weights rate at 20 instead
    /// of the allintra arm's 13. Luma (17) is the same on both arms.
    pub rdoq_allintra_rd_mult: bool,
    /// `ctx->qp_index` analog (`blk_ptr->qindex`, md_process.c:800-803) —
    /// `delta_q_present || r0_delta_qp_md ? sb_qp : base_q_idx`, so on a
    /// TPL-QPM picture this is the per-SB modulated value even when the
    /// header signals no delta-q. The QUANTIZER does NOT key on this
    /// directly — see [`FunnelFrame::quant_qindex`].
    pub base_qindex: u8,
    /// C `frm_hdr.delta_q_params.delta_q_present` — the SIGNALLED flag.
    /// False whenever the frame header carries no per-SB delta-q (incl.
    /// `r0_delta_qp_md` without `r0_delta_qp_quant`, aq_mode==2's usual
    /// non-TL0 case).
    pub delta_q_present: bool,
    /// C `frm_hdr.quantization_params`' per-plane qindexes at the FRAME
    /// base — [base_q_idx, base+delta_q_dc[U], base+delta_q_dc[V]] —
    /// the quantizer side `quantize_inv_quantize` selects when
    /// `delta_q_present` is 0.
    pub fh_qindex: [u8; 3],
    /// Encode bit depth (8 or 10). At bd10 C forces `pd0_ctrls.pd0_level =
    /// PD0_LVL_0` (`set_pd0_ctrls`, enc_mode_config.c:5416) regardless of
    /// preset, so the eff-M9 per-SB TXS coupling
    /// (`svt_aom_sig_deriv_enc_dec_allintra`, enc_mode_config.c:8114-8118:
    /// `pcs->txs_level == 0 && pd0_level == PD0_LVL_6`) NEVER fires — TXS
    /// stays off (tx_depth 0 everywhere), where bd8 bumps it to level 5 for
    /// undemoted PD0_LVL_6 SBs. The funnel's `sb_is_lvl6` gate (partition.rs)
    /// forces false at bd10 to mirror this. bd8 unaffected.
    pub bit_depth: u8,
    /// Resolved C `pcs->hbd_md` (`0` = 8-bit MD, `1` = 10-bit MD, `2` = dual
    /// 8/10-bit MD). Used by [`FunnelCtx::mds3_hbd`] so the bypass-EncDec MDS3
    /// bump only fires when picture MD precision actually resolved to `0`.
    pub pic_hbd_md: u8,
    /// Per-plane chroma quantization qindexes: clamp(base + FH delta_q_ac
    /// [plane]). == base_qindex in mainline mode (all FH chroma deltas 0);
    /// the fork's chroma-q path sets U/V independently (chroma_q.rs).
    pub qindex_u: u8,
    pub qindex_v: u8,
    /// Per-plane chroma DC quantization qindexes: clamp(base + FH
    /// delta_q_dc[plane]). Ratchet's allintra 4:4:4 TUNE_IQ arm splits DC
    /// from AC (`eb4354d81`); everywhere else these equal `qindex_u/v`.
    pub qindex_u_dc: u8,
    pub qindex_v_dc: u8,
    /// Frame-base twin of [`FunnelFrame::fh_qindex`] for the DC lanes,
    /// selected by [`FunnelFrame::quant_qindex_dc`] under the same
    /// `delta_q_present` rule.
    pub fh_qindex_dc: [u8; 3],
    /// Effective AC bias for MD spatial distortion (mainline v4.2 feature,
    /// fork default 1.0): `get_effective_ac_bias(ac_bias, is_islice,
    /// layer)` — stills are I-slices, so ac_bias * 0.3. 0.0 = off = the
    /// prior spatial SSE bit-exactly. The C sites add
    /// `get_svt_psy_full_dist` to the spatial dist BEFORE the <<4
    /// (full_loop.c svt_aom_full_loop_uv + the luma MDS3 path).
    pub ac_bias_eff: f64,
    /// Config sharpness for the RDOQ rshift formula (0 mainline; fork
    /// default 1 — departs from mainline only at >= 3).
    pub sharpness: i8,
    /// [SVT_HDR_MODE] sharp-tx RDOQ active (fork sharp_tx=1 + delta-q).
    pub sharp_tx_active: bool,
    /// [SVT_HDR_MODE] fork `--noise-norm-strength` (0 = off). C runs it in
    /// the encode pass on the winner (full_loop.c:1989, `is_encode_pass &&
    /// eob!=0 && tx_type!=IDTX && LUMA`), which exists only without
    /// `bypass_encdec`; `tx_unit` fires it only under `TxGate::enc_pass` —
    /// set from the post-decision `enc_pass::encode_pass_luma_sb` walk, not
    /// the MD evaluations. Ghost Robot stills are ratcheted by
    /// `tools/still_grid_gate.sh ratchet`.
    pub noise_norm_strength: u8,
    /// [SVT_HDR_MODE] per-plane frame QM levels [Y, U, V] (15 = off);
    /// stamped onto the per-plane `QuantTable`s so every quantize site
    /// resolves the right matrices without extra threading.
    pub qm_levels: [u8; 3],
    /// Ratchet `aee5bd370`: resolved `static_config.enable_qmpsnr` — explicit
    /// 1, or auto (-1) at TUNE_IQ. Per-plane/lossless/2D-transform gates are
    /// applied at the tx-unit site, mirroring `svt_use_qmpsnr`.
    pub qmpsnr: bool,
    /// C `scs->allintra`; QM-PSNR full-loop distortion is allowed on allintra
    /// frames even outside TX search (`svt_use_qmpsnr`).
    pub allintra: bool,
    /// [SVT_HDR_MODE] fork `--complex-hvs` (0 = off, the fork default):
    /// mds0_level 3 (fork enc_mode_config set_mds0_controls case 3) —
    /// the MDS0 fast-loop luma distortion switches from Hadamard SATD
    /// (`<< 4`) to whole-block spatial SSD (UNshifted; fast_loop_core
    /// `mds0_dist_type == SSD` arm takes precedence over hadamard,
    /// product_coding_loop.c:1351). pruning_method_th stays 0, same as
    /// the allintra I-slice level-0 the funnel already models.
    pub mds0_ssd: bool,
    /// [SVT_HDR_MODE] fork `--alt-ssim-tuning`: SSIM_LVL_1 at PD_PASS_1,
    /// I-slices INCLUDED (product_coding_loop.c:10316) — every MDS3
    /// candidate gets a parallel `full_cost_ssim` (same lambda/rate, the
    /// block-SSIM distortion of ssim_md.rs) and the winner is re-picked
    /// two-pass (lowest SSD cost, then lowest SSIM cost among candidates
    /// within `tune_ssim_threshold` x best SSD cost;
    /// mode_decision.c:3880-3915).
    pub tune_ssim: bool,
    /// `derive_ssim_threshold_factor_for_full_md`: 1.03 sub-1080p, 1.02 at
    /// >= 1080p (by luma sample count). Only read when `tune_ssim`.
    pub tune_ssim_threshold: f64,
    /// [SVT_HDR_MODE] fork `--tx-bias` (0 = off, the fork default). When
    /// set, the mds0/full-loop spatial SSE runs through the fork's
    /// distortion facade bias layer (tx_bias.rs; C
    /// svt_spatial_full_distortion_kernel_facade, pic_operators.c:252).
    pub tx_bias: u8,
    /// IBC chunk 7: the DV RD-cost tables (`md_rate_est_ctx->dv_cost` /
    /// `dv_joint_cost`, `svt_aom_estimate_mv_rate`'s dv arm) — FRAME-
    /// CONSTANT on the allintra path (`update_mv` forced 0 on I-slices;
    /// `build_dv_cost_tables`'s doc), built from the default `ndvc` at
    /// `MV_SUBPEL_NONE`. `None` unless `cfg.allow_intrabc`. `Arc` because
    /// the two component tables are ~256 KB and the per-leaf lambda override
    /// clones this struct.
    pub dv_tables: Option<alloc::sync::Arc<crate::intrabc::MvCostTables>>,
    /// Frame height in pixels (`mi_rows * 4`, the ALIGNED height) — the
    /// C `mb_to_bottom_edge` bottom clip the inter var-tx walk applies
    /// (entropy_coding.c:4444-4452). Read by IBC candidates AND, with
    /// `frame_w_px`, by the cropped-TX RD distortion bound below.
    pub frame_h_px: usize,
    /// Frame width in pixels — the ALIGNED width, C `pcs->ppcs->aligned_width`
    /// (pcs.h:1031). Paired with `frame_h_px` it is the `FrameDims` the
    /// cropped-TX distortion bound needs (`frame_geom::cropped_tx_dims` /
    /// `_uv`, C product_coding_loop.c:4664 + full_loop.c:2228): on a PARTIAL
    /// superblock a coded TX block may straddle the aligned extent, and C
    /// prices only the part that is inside the frame. Equal to the aligned
    /// dims on every 64-aligned frame, where the crop is the identity.
    pub frame_w_px: usize,
    /// Equal chroma subsampling shift of the frame format (1 at 4:2:0, 0 at
    /// 4:4:4). This is format metadata, not something geometry may infer
    /// from the chroma stride: narrow frames can have identical luma and
    /// chroma strides at 4:2:0 after the 4-pixel chroma minimum.
    pub chroma_ss: usize,
    /// C `svt_av1_is_lossless_segment` for this frame (issue #5): `base_q_idx
    /// == 0` with zero chroma deltas and segmentation off, i.e. the frame
    /// header's CodedLossless. When set, every 4x4 luma/chroma txb takes the
    /// Walsh-Hadamard transform instead of the DCT (`svt_av1_estimate_transform`,
    /// transforms.c:3950; `svt_aom_inv_transform_recon8bit`, full_loop.c:1925),
    /// RDOQ is off (full_loop.c:1756), the tx-type search is off
    /// (product_coding_loop.c:7065/7173), intra candidates whose chroma tx type
    /// is not DCT_DCT are never injected (mode_decision.c:3245/3298/3393 and the
    /// two uv searches at product_coding_loop.c:7376/7584), every 8x8 block is
    /// coded at TX_4X4 (`mimic_only_tx_4x4`, product_coding_loop.c:6734) and no
    /// tx_size bits are priced (`svt_aom_tx_size_bits`, rd_cost.c:1755).
    pub coded_lossless: bool,
    /// `frm_hdr->tx_mode == TX_MODE_SELECT` — the outermost gate on every
    /// `svt_aom_tx_size_bits` call (rd_cost.c:1755): at `TX_MODE_LARGEST`
    /// the frame codes no tx-size symbols and MD prices ZERO bits for
    /// them. NOT `cfg.txs_on`: on the allintra arm the header is SELECT
    /// unconditionally (enc_mode_config.c:10026 — the VLPD0 per-SB
    /// promotion can turn the search on for one SB), while the VIDEO arm
    /// writes `txs_level != 0` (:9195) — `TX_MODE_LARGEST` at M10+, where
    /// the missing gate over-priced every leaf by one tx-size symbol
    /// (vidyo3 256x256 q55 p10 mi(4,0): +724 on the leaf rate, enough to
    /// keep the qp-scaled `nsq_split_cost_th` gate from skipping the
    /// VERT shape C never tested).
    pub tx_mode_select: bool,
    /// Per-preset intra-leaf config (M6 vs intra_level-7 M7/M8).
    pub cfg: FunnelCfg,
    /// Test-only allocation failure & worker cleanup trigger (`fallible-alloc` tests).
    #[cfg(all(test, feature = "fallible-alloc"))]
    pub test_fail_multi_uv_alloc: Option<alloc::sync::Arc<TestAllocFault>>,
}

/// Test-only coordination state for fault-injected `fallible-alloc` paths.
#[cfg(all(test, feature = "fallible-alloc"))]
#[derive(Debug, Default)]
pub(crate) struct TestAllocFault {
    pub mode: core::sync::atomic::AtomicU8,
    pub worker_discards: core::sync::atomic::AtomicUsize,
}

impl FunnelFrame {
    /// The qindex the QUANTIZER for `plane` (0=Y, 1=U, 2=V) must use — C
    /// `quantize_inv_quantize`'s selection (full_loop.c:1668-1683):
    ///
    /// ```c
    /// q_index = delta_q_present ? qindex_arg : base_q_idx;
    /// q_index += segmentation_qp_offset;            // 0 — no segmap port
    /// q_index += delta_q_dc[plane] on chroma;       // folded into both sides
    /// ```
    ///
    /// `base_qindex`/`qindex_u`/`qindex_v` carry C's `ctx->qp_index`
    /// (`blk_ptr->qindex`) — the TPL/variance-modulated per-SB value —
    /// which `quantize_inv_quantize` reads ONLY when the header signals
    /// delta-q. Under `r0_delta_qp_md` WITHOUT `r0_delta_qp_quant`
    /// (aq_mode==2's usual non-TL0 case: `delta_q_present=0` in the trace
    /// that found this — C `qidx=96 dqp=0 bq=131`) every plane quantizes
    /// at the FRAME qindex; the per-SB map drives MD lambdas and
    /// `ctx->qp_index`-keyed thresholds only.
    #[inline]
    pub fn quant_qindex(&self, plane: usize) -> u8 {
        if self.delta_q_present {
            [self.base_qindex, self.qindex_u, self.qindex_v][plane]
        } else {
            self.fh_qindex[plane]
        }
    }

    /// The DC-lane twin of [`FunnelFrame::quant_qindex`] — C
    /// `quantize_inv_quantize`'s `dc_index` (eb4354d81 full_loop.c:
    /// `CLIP3(0, 255, q_index + delta_q_dc[plane])`). Luma carries no delta
    /// in this port's envelope, so plane 0 is identical on both methods.
    #[inline]
    pub fn quant_qindex_dc(&self, plane: usize) -> u8 {
        if plane == 0 {
            return self.quant_qindex(0);
        }
        if self.delta_q_present {
            [self.base_qindex, self.qindex_u_dc, self.qindex_v_dc][plane]
        } else {
            self.fh_qindex_dc[plane]
        }
    }

    /// Chroma quantizer table for `plane` (1/2) with Ratchet's DC/AC lane
    /// split (`svt_aom_get_quantizer`): byte-identical to the plain builder
    /// whenever the plane's dc/ac qindexes coincide — every 4:2:0 and
    /// non-IQ-444 frame — so this is safe to use unconditionally.
    pub fn chroma_quant_table_sharp(
        &self,
        plane: usize,
        sharpness: i8,
    ) -> crate::quant::QuantTable {
        crate::quant::build_quant_table_dc_ac_sharp(
            self.quant_qindex_dc(plane),
            self.quant_qindex(plane),
            sharpness,
        )
    }

    /// bd-aware twin of [`FunnelFrame::chroma_quant_table_sharp`].
    pub fn chroma_quant_table_bd_sharp(
        &self,
        plane: usize,
        bd: u8,
        sharpness: i8,
    ) -> crate::quant::QuantTable {
        crate::quant::build_quant_table_bd_dc_ac_sharp(
            self.quant_qindex_dc(plane),
            self.quant_qindex(plane),
            bd,
            sharpness,
        )
    }
}

/// C `mds0_ctrls`'s per-class arm fields, populated only when
/// `pruning_method_th` is neither 0 nor `(uint8_t)~0` — i.e. level 1
/// (`set_mds0_controls`, enc_mode_config.c:6770-6776), assigned at
/// `M3..=M5` for a non-base picture.
#[derive(Clone, Copy, Debug)]
pub struct Mds0PerClassPrune {
    /// C `pruning_method_th` (100): the per-class arm runs when
    /// `MIN(md_me_dist, md_pme_dist) / (bwidth * bheight)` exceeds it
    /// (product_coding_loop.c:1310-1313). On a miss the GLOBAL arm
    /// (via `mds0_dist_to_cost_th`, armed-0 at level 1) decides instead.
    pub min_dist_div_area_th: u8,
    /// C `per_class_dist_to_cost_th[CAND_CLASS_TOTAL]`: level 1 writes
    /// `{50, 10, 10, 50}` for classes 0..=3 and leaves class 4 at the
    /// context's zero-init — armed, so an IntraBC candidate is dropped
    /// whenever its distortion cost exceeds the class's running best.
    pub dist_to_cost_th: [u16; 5],
}

/// Per-preset leaf-funnel configuration (allintra still, presets 6/7/8),
/// verified against the instrumented C `svt_aom_sig_deriv_enc_dec_allintra`
/// config dump (enc_mode_config.c:11294). All fields are pure functions of
/// `enc_mode`; the M6 values reproduce the original hardcoded funnel exactly.
#[derive(Clone, Copy, Debug)]
pub struct FunnelCfg {
    /// C `ctx->bypass_encdec` (`= pcs->pic_bypass_encdec`, md_process.c:789).
    /// Decides whether the MDS3 winner rebuild
    /// (av1_perform_inverse_transform_recon) lands in the shared
    /// `cand_bf->recon` (bypass=0) or is redirected away (bypass=1) — which
    /// switches WHAT the quad-dist gates measure (see `evaluate_leaf`).
    /// `for_preset` bakes the ALLINTRA ladder (`enc_mode <= ENC_M3` -> 0);
    /// `encdec_arm::apply` re-stamps it with the bit-depth-aware
    /// `get_bypass_encdec_default` on the video arm — bd10 video keeps
    /// bypass OFF through M7, where the bake reads 1 from M4.
    pub bypass_encdec: bool,
    /// filter-intra candidate + `use_filter_intra` syntax (M6: on level 2;
    /// M7/M8: `get_filter_intra_level_allintra` == 0 -> off).
    pub filter_intra: bool,
    /// `filter_intra_ctrls.max_filter_intra_mode` (set_filter_intra_ctrls,
    /// enc_mode_config.c:8045): the highest filter-intra mode injected as a
    /// candidate (all inject a DC_PRED block with filter_intra_mode = 0..N).
    /// filter_intra level 1 (M0) -> FILTER_PAETH_PRED (4 = all 5 modes);
    /// level 2 (M1..M6) -> FILTER_DC_PRED (0, the single FILTER_DC
    /// candidate). Only consulted when `filter_intra` is set.
    pub fi_max: u8,
    /// `intra_ctrls.prune_using_best_mode` (M6: 0; M7/M8 intra_level 7: 1) —
    /// the MDS0 order-dependent H/SMOOTH skip (product_coding_loop.c:1688).
    pub prune_best_mode: bool,
    /// `intra_ctrls.skip_angular_delta{1,2,3}_th` (`set_intra_ctrls`,
    /// enc_mode_config.c:6691-6710), indexed by `|angle_delta| - 1`. `-1` is
    /// C's disabled sentinel; the live rows are `dist_based_ang_intra_level`
    /// 1 -> `[25, 25, 25]` and 2 -> `[20, 10, 5]`.
    ///
    /// ALL `-1` on every still, because `pcs->cand_reduction_level` and
    /// `dist_based_ang_intra_level` are both keyed on `is_islice` and an
    /// all-intra picture is always an I-slice (enc_mode_config.c:9040, 9623).
    /// They go live on an INTER frame, where they split MDS0 into two
    /// iterations — see `inject_candidates`.
    pub skip_ang_delta_th: [i8; 3],
    /// `cand_reduction_ctrls.reduce_filter_intra` (`set_cand_reduction_ctrls`,
    /// enc_mode_config.c:4102): 0 at level 0, 1 at every other level. The
    /// SECOND thing that splits MDS0 into two iterations
    /// (product_coding_loop.c:1667).
    ///
    /// Also always false on a still, and for the same reason: C sets
    /// `cand_reduction_level = 0` unconditionally on an I-slice.
    pub reduce_filter_intra: bool,
    /// `MD_STAGE_NICS_SCAL_NUM[nic_scaling_level]` stage-1/2/3 numerators
    /// (M6 lvl6: 6/6/6; M7 lvl8: 4/4/4; M8 lvl15: 0/0/0). Base counts are
    /// the I-slice class-0 {64,32,16} scaled by these / 16 then qp-scaled.
    pub nic_num: (u64, u64, u64),
    /// `qp_based_th_scaling_ctrls.{nic_max, nic_pruning, txt}_qp_based_th_scaling`
    /// (`set_qp_based_th_scaling_ctrls_*`, enc_handle.c:3785-3892) — whether the
    /// funnel scales its stage caps (nic_max), NIC pruning thresholds
    /// (nic_pruning) and TXT SATD early-exit (txt) by
    /// `svt_aom_get_qp_based_th_scaling_factors`. The three fields are equal
    /// on every C arm row — `0` only on the VIDEO arm at `enc_mode <= ENC_MR`
    /// (`:3789-3802`), `1` everywhere else (allintra leaves all three on at
    /// every preset, `:3837-3892`; rtc always on, `:3820-3835`) — so one bit
    /// models all three. `nic_arm::apply` stamps it per arm; `for_preset`
    /// bakes the allintra `true`.
    pub nic_txt_qp_scaling: bool,
    /// `mds1_cand_base_th_intra` (M6/M7: 1200; M8: 1).
    pub mds1_cand_base_th: u64,
    /// `mds1_cand_base_th_inter` — the post-MDS0 candidate threshold C
    /// applies to the INTER classes (1 and 2), where
    /// [`FunnelCfg::mds1_cand_base_th`] is the `_intra` half applied to
    /// classes 0/3/4. C picks between them per class with `is_intra_class`
    /// (`product_coding_loop.c:7841`). Equal at nic levels 6..8; 1200 vs
    /// 500/300 at levels 2..7, so the two halves are NOT interchangeable
    /// once an inter class is live.
    pub mds1_cand_base_th_inter: u64,
    /// `nic_ctrls.pruning_ctrls.mds1_class_th` — the post-MDS0 CLASS kill.
    /// `u64::MAX` is C's `(uint64_t)~0` disabled sentinel.
    ///
    /// **Forced to the sentinel on an I_SLICE** (`post_mds0_nic_pruning`,
    /// `product_coding_loop.c:7826`), which is why the allintra funnel never
    /// needed it. On an inter frame it is live and it KILLS whole classes:
    /// measured on `diag 72x72 q55 p6` frame 1 at block (64,32) 16x32, C
    /// injects 29 intra candidates (`md_stage_0_count[0]`) and admits ZERO to
    /// MDS1 — this threshold is what removes them.
    pub mds1_class_th: u64,
    /// `nic_ctrls.pruning_ctrls.mds1_band_cnt`. Read only when
    /// [`FunnelCfg::mds1_class_th`] is live; C leaves it unassigned at the
    /// nic levels whose `mds1_class_th` is the disabled sentinel.
    pub mds1_band_cnt: u8,
    /// `nic_ctrls.pruning_ctrls.mds2_class_th` — the post-MDS1 CLASS kill,
    /// also forced to the sentinel on an I_SLICE (`:7897`).
    ///
    /// This is the threshold that drops C's NEWMV class at the block the
    /// three residual F1DIFF cells diverge on: at nic level 8 the base is 10,
    /// q-scaled to 9 at CLI qp 55, and class 2's best MDS1 cost deviates 33 %
    /// from the MDS1 global best, so C admits NOTHING from that class to
    /// MDS3 while the port carried the candidate through and coded it.
    pub mds2_class_th: u64,
    /// `nic_ctrls.pruning_ctrls.mds2_band_cnt`.
    pub mds2_band_cnt: u8,
    /// `mds1_cand_th_rank_factor` (M5..M8: 3; M4 nic case 5: 0). When 0
    /// the mds1 divisor is 1 — no per-rank tightening (C ternary,
    /// product_coding_loop.c:8095).
    pub mds1_rank_factor: u64,
    /// `mds2_cand_base_th` (M5..M7: 15; M4: 20; M8: 1).
    pub mds2_cand_base_th: u64,
    /// `mds2_cand_th_rank_factor` (M5..M8: 1; M4 nic case 5: 0). When 0
    /// the mds2 divisor is 1 and the +2 winner-coincide staging is dead
    /// (C guards the staging on the factor being nonzero,
    /// product_coding_loop.c:8158-8171).
    pub mds2_rank_factor: u64,
    /// `mds2_relative_dev_th` (M5..M8: 5; M4 nic case 5: 0 = the
    /// relative-dev exit is DISABLED — C `!mds2_relative_dev_th ||`,
    /// product_coding_loop.c:8170).
    pub mds2_rel_dev_th: u64,
    /// `mds3_cand_base_th` (M6/M7: 15; M8: 1).
    pub mds3_cand_base_th: u64,
    /// `nic_ctrls.pruning_ctrls.mds3_class_th` base (nic case: lvl1 25 /
    /// lvl3 25 / lvl5 15 / lvl6-7 5). u64::MAX == the `(uint64_t)~0` sentinel
    /// (inter-class MDS3 prune disabled). UNLIKE mds1/mds2_class_th (forced
    /// ~0 on the I-slice, product_coding_loop.c:7826/:7897) this one stays
    /// ACTIVE on I-slices: `MAX(25, scaled*i_mds3_class_th_mult)` (:7978-7979).
    /// Only reachable on the multi-class (palette) path — inert single-class.
    pub mds3_class_th: u64,
    /// `nic_ctrls.pruning_ctrls.mds3_band_cnt` (lvl1 4 / lvl3 8 / lvl5-7 16).
    pub mds3_band_cnt: u8,
    /// `nic_ctrls.pruning_ctrls.i_mds3_class_th_mult` (50 for every
    /// palette-reachable allintra level 1/3/5/6/7).
    pub i_mds3_class_th_mult: u64,
    /// `nic_ctrls.pruning_ctrls.enable_skipping_mds1` (1 at nic levels
    /// 8..=11, 0 below): with it set and ONE candidate surviving the
    /// post-MDS0 prune, C clears `perform_mds1` (product_coding_loop.c:7879)
    /// and runs no stage-1 full loop on the block — that lone candidate goes
    /// straight to MDS3 (:9617-9619). Work-only: the pick is the same either
    /// way. Baked here for the still ladder (level 11 at M8+); the video arm
    /// gets it from `nic_arm::apply`.
    pub enable_skipping_mds1: bool,
    /// `nic_ctrls.pruning_ctrls.merge_inter_cands_mult` (4 at nic levels
    /// 6..=11, `(uint8_t)~0` below — `u8::MAX` here). When set, a block whose
    /// `min(md_me_dist, md_pme_dist) / (bw * bh)` is under
    /// `(mult * (63 - qp)) >> 1` puts EVERY inter candidate in CAND_CLASS_2 —
    /// the MVP and MV lanes merge into one MDS0 pool (mode_decision.c:
    /// 3638-3669). Dead on an all-intra frame (no inter candidates), live on
    /// every inter one at the shipped presets (video p6 -> nic level 8).
    pub merge_inter_cands_mult: u8,
    /// `rate_est_ctrls.update_skip_ctx_dc_sign_ctx`/`update_skip_coeff_ctx`
    /// (M6 rate_est 1: real neighbour contexts; M7/M8 rate_est 4: 0/0).
    pub real_coeff_ctx: bool,
    /// `ctx->mds_do_spatial_sse` at MD STAGE 1 —
    /// `spatial_sse_ctrls.level <= SSSE_MDS1` (product_coding_loop.c:7025).
    ///
    /// FALSE on the all-intra arm at EVERY preset, because
    /// `svt_aom_sig_deriv_mode_decision_config_allintra` pins
    /// `spatial_sse_full_loop_level = 3` (SSSE_MDS3, enc_mode_config.c:10010)
    /// — which is why MDS1 has always been a freq-domain stage here. The
    /// VIDEO ladder is `enc_mode <= ENC_M2 ? 1 : 3` (`:9161-9165`), so at
    /// video M0..M2 MDS1's distortion is the SPATIAL SSE of the
    /// reconstruction against the source, and the inverse transform C's
    /// `full_loop_core` gate (`:4784`) skips at MDS1 elsewhere runs here.
    pub spatial_sse_mds1: bool,
    /// TX-size search on (M6/M7 txs_level 3) vs off (M8 txs_level 0 ->
    /// depth 0 only).
    pub txs_on: bool,
    /// `intra_ctrls.prune_using_edge_info` (intra_level 8 / eff-M9 only):
    /// arms the `is_dc_only_safe` variance gate (mode_decision.c:845). When
    /// it fires for a block the candidate set is forced to {DC_PRED}. Off
    /// for M6/M7/M8 (intra_level 6/7 -> the gate is dead).
    pub dc_only_gate: bool,
    /// TXT search on (M6 txt_level 8 / M7/M8 txt_level 10) vs off (eff-M9
    /// txt_level 0 -> DCT_DCT only for every tx size, incl. < 32 blocks
    /// where an ext-tx set would otherwise be searched).
    pub txt_on: bool,
    /// `intra_ctrls.intra_mode_end` (C PredictionMode index): SMOOTH (9)
    /// at intra_level 6/7/8 (M6+), PAETH (12) at intra_level 2 (M5).
    pub mode_end: u8,
    /// `intra_ctrls.angular_pred_level`: 4 = D45..D203 masked + no angle
    /// deltas (M6+); 2 = all directional modes with deltas {-3, 0, +3}
    /// (M5, `inject_intra_candidates` skips |delta| 1/2, mode_decision.c
    /// :3268-3271); 3 = directional at delta 0 only; 1 = all 7 deltas.
    pub angular_level: u8,
    /// `txt_ctrls.txt_group_of_tx_types_for_types_of_size_lt_16 / ge_16`
    /// (set_txt_controls): M6 5/4, M5 (txt_level 3) 6/6 — the M5DBG dump
    /// fields `txt_lt16=6 txt_ge16=6`. C picks this pair on
    /// `is_intra_mode(mode)` (get_tx_type_group), so it also serves an
    /// IntraBC candidate (whose `block_mi.mode` is DC_PRED).
    pub txt_group_lt16: i32,
    pub txt_group_ge16: i32,
    /// `txt_ctrls.txt_group_inter_lt_16x16 / gt_eq_16x16` — the REAL-inter
    /// twin (`is_intra_mode` is false only for `mode >= NEARESTMV`). The two
    /// pairs split at txt_level 6+ (e.g. level 9: intra 4/3, inter 3/2).
    pub txt_group_inter_lt16: i32,
    pub txt_group_inter_ge16: i32,
    /// `txt_ctrls.satd_early_exit_th_intra` (M6: 10; M5: 15), qp-scaled.
    pub txt_satd_th: u64,
    /// `txt_ctrls.satd_early_exit_th_inter` — C's `is_inter` here is
    /// `is_inter_mode(mode) || use_intrabc`, so IntraBC reads this field
    /// too. 5 at every level >= 5 (intra stays 10): a real-inter or IBC
    /// trial is dropped when `(satd - best) * 100 > best * th`.
    pub txt_satd_th_inter: u64,
    /// `txt_ctrls.txt_rate_cost_th` (M6: 100; M5: 250).
    pub txt_rate_th: u64,
    /// `txs_ctrls.intra_class_max_depth_sq` (txs_level 3 at M4..M6: 1;
    /// txs_level 2 at M0..M3: 2). Only consulted when `txs_on`.
    pub txs_max_sq: u8,
    /// `txs_ctrls.intra_class_max_depth_nsq` (M4..M6: 0; M0..M3: 2).
    pub txs_max_nsq: u8,
    /// `txs_ctrls.inter_class_max_depth_sq`: txs_level 2 at M0..M3 -> 1;
    /// txs_level 3 at M4..M7 -> 1 (set_txs_controls, enc_mode_config.c:
    /// 6185-6205). The cap of a candidate whose MODE is inter
    /// ([`end_tx_depth_inter`]); an IntraBC candidate's mode is DC_PRED and
    /// takes the intra caps above, as C's mode-keyed clamp does
    /// (fixed 2026-09-05).
    pub txs_inter_max_sq: u8,
    /// `txs_ctrls.inter_class_max_depth_nsq`: M0..M3 -> 1; M4..M7 -> 0.
    pub txs_inter_max_nsq: u8,
    /// `txs_ctrls.depth1_txt_group_offset` / `depth2_txt_group_offset`
    /// (txs_level 3: 3/3; txs_level 2: 0/0) — subtracted from the TXT
    /// group count at that tx depth (min 1, get_tx_type_group).
    pub txt_d1_off: i32,
    pub txt_d2_off: i32,
    /// `txs_ctrls.prev_depth_coeff_exit_th` (txs_level <=4: 1; txs_level 5 /
    /// eff-M9 VLPD0 bump: 100): a deeper TX depth is skipped when the best
    /// depth so far kept fewer than this many non-zero coeffs
    /// (perform_tx_partitioning, product_coding_loop.c:5356). On flat
    /// content depth-0 eob < 100 -> depth 1 never tried (why synthetic
    /// identity is unaffected); rich AC (eob >= 100) evaluates the split.
    pub txs_prev_depth_exit: u32,
    /// `txs_ctrls.quadrant_th_sf` (txs_level 5: 100; else 0): per-txb
    /// early-abort of a deeper TX depth when the accumulated cost already
    /// exceeds its proportional share of the best depth cost
    /// (product_coding_loop.c:5437). 0 disables the check.
    pub txs_quadrant_sf: u64,
    /// eff-M9 only: TXS is enabled per-SB, gated on the SB staying at
    /// PD0_LVL_6 (undemoted by `pd0_detector_allintra`). C's
    /// `svt_aom_sig_deriv_enc_dec_allintra` bumps `pcs->txs_level` from 0 to
    /// MAX_TXS_LEVEL-1 (=5) only when `ctx->pd0_ctrls.pd0_level == PD0_LVL_6`
    /// (enc_mode_config.c:11366, FTR_COUPLE_VLPD0_TXS_PER_SB). false at
    /// M0..M8 (txs is uniform across SBs, no per-SB gate).
    pub txs_lvl6_gate: bool,
    /// `rate_est_ctrls.coeff_rate_est_lvl` (set_rate_est_ctrls,
    /// enc_mode_config.c:8342): the luma coeff-RATE estimator used in the RD
    /// compare. 1 (M6) / >=2 (M7/M8) -> the real `cost_coeffs_txb` (the
    /// funnel's `tx_unit` bits); 0 (eff-M9, rate_est_level 0) -> the fast
    /// per-txb approximation in `tx_type_search` (product_coding_loop.c:4976):
    /// `th = (txw*txh)>>6; eob < th ? 6000+eob*1000 : 3000+eob*100`. The
    /// lvl-0 approximation is applied in the eff-M9 depth loop (so the TXS
    /// depth compare matches C). The lvl-2 approximation (M7/M8:
    /// `eob < th ? 6000+eob*1000 : real`) is applied per-txb in `tx_unit`
    /// (LUMA only), so it prices both the MDS1 NIC pruning and the MDS3
    /// mode/tx-type decision like C's shared `full_loop_core`. Level 1 (M6)
    /// keeps the real estimate.
    pub coeff_rate_est_lvl: u8,
    /// chroma_level 4 (M5): CHROMA_MODE_0 with `ind_uv_last_mds = 2` —
    /// `search_best_mds3_uv_mode` over the MDS3 survivors' uv modes
    /// (+ UV_DC), then `update_intra_chroma_mode` rewrites each MDS3
    /// candidate's uv mode from `best_uv_mode[luma_mode]`
    /// (product_coding_loop.c:7561/:7436; skip_ind_uv_if_only_dc = 1).
    /// false = chroma_level 5 (CHROMA_MODE_1, uv follows luma — M6+).
    pub ind_uv_mds3: bool,
    /// chroma_level 1/2 (M0/M1): `search_best_independent_uv_mode`
    /// (product_coding_loop.c:7778, `ind_uv_last_mds` 0/1). A FULL
    /// independent uv search — inject ALL uv modes, fast-loop prune by
    /// residual variance to the `uv_nic`-scaled nfl (UV_DC always forced),
    /// then pick the best uv per luma mode by RD. Differs from the mds3
    /// variant (which only tests the survivors' uv-follows-luma modes):
    /// on flat chroma UV_PAETH is injected last and pruned, so a
    /// luma-PAETH block resolves to UV_DC (C M1 codes UV_DC where M2, the
    /// mds3 variant, codes UV_PAETH) — on the ALLINTRA arm, whose nfl base
    /// is 32; a video key frame's base is 64 (`ind_uv_nfl_base`), so there
    /// UV_PAETH survives and luma PAETH keeps UV_PAETH, as C does.
    /// `Some(uv_nic_scaling_num)` = 16 at
    /// chroma_level 1 (M0), 8 at chroma_level 2 (M1); mutually exclusive
    /// with `ind_uv_mds3`. `None` = not the independent variant.
    pub ind_uv_independent: Option<u16>,
    /// C `uv_mode_nfl_count`'s base before the `uv_nic` scale
    /// (product_coding_loop.c:7693-7696): 32 on an allintra still, 64 on a
    /// VIDEO-arm key frame, 32 / 16 on a non-highest / highest-layer inter
    /// picture. Stamped per picture by the pipeline from
    /// [`crate::intra_arm::ind_uv_nfl_base`]; `for_preset` bakes the still's
    /// 32. Only read when `ind_uv_independent` is `Some`.
    pub ind_uv_nfl_base: u16,
    /// C `ind_uv_last_mds == 1` (chroma_level 2, M1): the independent uv
    /// search runs BEFORE MDS3, not before MDS0 (product_coding_loop.c:9477
    /// vs :9260) — so `ind_uv_avail` is 0 at injection time and every
    /// candidate is injected with uv-FOLLOWS-LUMA chroma
    /// (`intra_luma_to_chroma[fimode_to_intramode[..]]`, mode_decision.c
    /// :3288); the table only reaches candidates via the MDS3
    /// `update_intra_chroma_mode` rewrite (:7063, gated on
    /// `ind_uv_last_mds != 0` — so the last_mds==0 config M0 injects FROM
    /// the table and never rewrites). The table CONTENT is identical
    /// either way (the search reads only source + fixed neighbor recon and
    /// sets its own rdoq/spatial-sse/coeff-est flags), so the port builds
    /// it early for both and keys the two consumption points off this
    /// flag. false = last_mds 0 semantics (M0).
    pub ind_uv_last_mds1: bool,
    /// SH `enable_intra_edge_filter` (M5 still/420 only): directional
    /// predictions run the corner/edge filters + upsampling
    /// (enc_intra_prediction.c:181-215).
    pub edge_filter: bool,
    /// C `ctx->mds0_use_hadamard_sb` — which distortion MDS0 scores with.
    ///
    /// `true` (Hadamard SATD) is the ALLINTRA value
    /// (`svt_aom_sig_deriv_enc_dec_allintra`, enc_mode_config.c:8148) and the
    /// default here, so the still path is byte-neutral by construction; the
    /// VIDEO and RTC arms hardcode `false` (`:7916` / `:8032`), which sends
    /// `fast_loop_core` down the two-buffer VARIANCE arm
    /// (`fn_ptr->vf`, product_coding_loop.c:1296-1306) instead of
    /// `hadamard_path` (`:1283`). Stamped by [`crate::encdec_arm`].
    ///
    /// This is not a cosmetic swap: variance is DC-INVARIANT and SATD is not,
    /// so every candidate whose prediction is FLAT scores identically under
    /// variance and differently under SATD. On the campaign's reference cell
    /// that is the whole MDS1 survivor set (see `encdec_arm`).
    ///
    /// `mds0_use_hadamard_blk = mds0_use_hadamard_sb && cand_count > 1`
    /// (`:9473`) — the count term is modelled separately in `inject.rs`.
    pub mds0_use_hadamard_sb: bool,
    /// C `ctx->mds0_ctrls.dist_to_cost_th` when MDS0 pruning is armed, or
    /// `None` for C's `pruning_method_th == 0` (no MDS0 prune at all).
    ///
    /// `None` is the ALLINTRA value at every preset (`pcs->mds0_level` is a
    /// literal 0 there, enc_mode_config.c:10042), so the still path is
    /// byte-neutral by construction; the VIDEO arm assigns level 2 above M10
    /// (`:9250`), which is `pruning_method_th = (uint8_t)~0` + `dist_to_cost_th
    /// = 0` — the GLOBAL arm of `fast_loop_core`'s prune
    /// (product_coding_loop.c:1325-1333). Stamped by [`crate::mds0_arm`],
    /// which documents the rule and why level 1 cannot be reached here.
    pub mds0_dist_to_cost_th: Option<u16>,
    /// C `mds0_ctrls`'s LEVEL-1 fields — `pruning_method_th` when it is
    /// neither 0 nor `(uint8_t)~0` (the per-class arm,
    /// product_coding_loop.c:1311-1324). `None` at every other level;
    /// the per-class gate then never routes, and `mds0_dist_to_cost_th`
    /// alone decides — same as before this field existed.
    pub mds0_per_class_prune: Option<Mds0PerClassPrune>,
    /// `cfl_ctrls.enabled` (set_cfl_ctrls, enc_mode_config.c:8304). In the
    /// still/allintra path (OPT_NSC_STILL_IMAGE) cfl_level is 1 for M0, 4 for
    /// M1..M6, 0 for M7+. C `cfl_prediction` runs for EVERY MDS3 intra
    /// candidate (product_coding_loop.c:7183-7193) — both the uv-follows-luma
    /// path (M6, freq-domain decision) and the independent-uv path (M0..M5,
    /// spatial-domain `check_best_indepedant_cfl`); M7+ disable it (cfl_level 0).
    pub cfl_enabled: bool,
    /// `cfl_ctrls.itr_th`: the alpha-search early-exit threshold in
    /// md_cfl_rd_pick_alpha (cfl_level 1 -> 2 [M0]; cfl_level 4 -> 1 [M1..M6]).
    pub cfl_itr_th: u8,
    /// `cfl_ctrls.cplx_th`: chroma-complexity detector threshold. 0 (cfl_level
    /// 1/2, M0) BYPASSES the detector — CfL is always evaluated (C :7183
    /// `!cplx_th`); 10 (cfl_level 4, M1..M6) gates CfL on the detector firing.
    pub cfl_cplx_th: u32,
    /// C `pcs->palette_level` for THIS frame (sc_class5-gated preset
    /// table, enc_mode_config.c:2374-2390; 0 = palette off). Stamped by
    /// the pipeline from the sc derivation next to `allow_sct`.
    pub palette_level: u8,
    /// FH `allow_screen_content_tools` for THIS frame (not a preset knob —
    /// the pipeline stamps it from the sc detector after `for_preset`).
    /// Gates the no-palette flag rates: C prices palette_ymode_fac_bits
    /// \[bctx\]\[ctx\]\[0\] into every DC candidate's luma rate
    /// (rd_cost.c:579) and palette_uv_mode_fac_bits\[0\]\[0\] into every
    /// UV_DC chroma fast rate (inside svt_aom_get_intra_uv_fast_rate,
    /// rd_cost.c:514) when `svt_aom_allow_palette` holds.
    pub allow_sct: bool,
    /// FH `allow_intrabc` for THIS frame (`svt_aom_allow_intrabc` — always
    /// I-slice + sct here; stamped by the pipeline from the sc derivation
    /// next to `allow_sct`, IBC chunk 3). On an IBC frame EVERY non-IBC
    /// candidate's luma rate is charged `intrabc_fac_bits[0]` — the coded
    /// `use_intrabc = 0` flag (rd_cost.c:629-631; the writer codes the flag
    /// for every block, entropy_coding.c:5021-5023).
    pub allow_intrabc: bool,
    /// C `ctx->skip_sub_depth_ctrls` (`set_skip_sub_depth_ctrls`,
    /// enc_mode_config.c:6787): the post-depth gate that clears
    /// `mds->split_flag` on a <= `max_size` block whose winner has flat
    /// quadrant recon distortions and few nonzero coefficients
    /// (`eval_sub_depth_skip_cond1`, product_coding_loop.c:10871).
    ///
    /// The LEVEL ladder forks on the arm: allintra is `enc_mode <= ENC_M7
    /// -> 1 else 2` (`svt_aom_sig_deriv_enc_dec_allintra`, :8156) and video
    /// is `enc_mode <= ENC_M1 -> 1 else 2`
    /// (`svt_aom_sig_deriv_enc_dec_default`, :7923). Levels 1 and 2 differ
    /// ONLY in `coeff_perc` — 15 vs 25 — so the fork binds exactly on a
    /// flat <=16x16 block whose nonzero share lands in [15, 25): measured
    /// on `johnny_256x256` q40 p6 video frame 0, the 16x16 node at
    /// (16,32) has 39/256 = 15% nonzero and quadrant SSEs
    /// {157,610,63,83} (std ~223 < 250), so C's level-2 gate fires
    /// (15 < 25), the split is never tested, and the 16x16 survives;
    /// under the baked level-1 ctrls `15 < 15` fails and the port's split
    /// test runs and wins at 3040770 < 3441974.
    ///
    /// `for_preset` bakes the allintra value; [`crate::encdec_arm::apply`]
    /// stamps the video arm's.
    pub skip_sub_depth: crate::port_enc_mode_config::encdec::SkipSubDepthCtrls,
    /// C `ctx->depth_early_exit_ctrls` (`set_depth_early_exit_ctrls`,
    /// enc_mode_config.c:7182): the per-quadrant early-exit thresholds
    /// `test_split_partition` reads (product_coding_loop.c:10803-10819) —
    /// while a split's quadrants accumulate, `leaf_rd * th *
    /// parent_cost_bias <= acc * 1e6` aborts the split and keeps the
    /// parent, discarding the already-evaluated children. `th` is
    /// `split_cost_th` for quadrant 0 and `early_exit_th` after; a 0
    /// ctrl reads as 1000.
    ///
    /// The LEVEL forks on the `svt_aom_sig_deriv_enc_dec_*` arm —
    /// allintra and rtc hold `enc_mode <= ENC_M7 -> 1 else 2`
    /// (:8104-8108, :7993-7997) where the video default arm derives
    /// level 2 already at `enc_mode > ENC_M6` (:7876-7880) — and the
    /// levels differ only in `early_exit_th` (0 -> 1000 at level 1,
    /// 900 at level 2). That is a real partition fork, not a tie:
    /// measured on `fourpeople 128x128 q55 p7` video frame 0, the 16x16
    /// node at mi(16,16) accumulates 36272196 after three 8x8 quadrants
    /// against a leaf rd of 38697538 — C's level-2 abort bound
    /// `leaf * 900 * 995 / 1e6` = 34653645 is crossed, the fourth
    /// quadrant is never evaluated and the node codes PARTITION_NONE,
    /// where the level-1 `early_exit_th` of 1000 lets all four run and
    /// split wins at 37356367 < 38504050.
    ///
    /// `for_preset` bakes the allintra ladder; [`crate::encdec_arm::apply`]
    /// stamps the video arm's.
    pub depth_early_exit: crate::port_enc_mode_config::encdec::DepthEarlyExitCtrls,
    /// C `ctx->parent_cost_bias` — a literal 995 on every PD1
    /// `svt_aom_sig_deriv_enc_dec_*` arm (:7920, :8036, :8152), read by
    /// the same `test_split_partition` gates. The PD0 arm's 1000 (and
    /// its PD0_LVL_6 inter modulation, :7263-7307) is a different
    /// derivation, carried by `pd0`'s own parameters.
    pub parent_cost_bias: u16,
    /// C `ctx->tx_shortcut_ctrls` (`set_tx_shortcut_ctrls`,
    /// enc_mode_config.c:6722): the MDS3 transform-shortcut thresholds —
    /// `bypass_tx_th` (skip the whole TX when the MDS1 candidate had no
    /// coefficients and the MDS0 distortion is small), `apply_pf_on_coeffs`
    /// (N4-shape the chroma coeffs when the luma eob sum is small),
    /// `use_mds3_shortcuts_th` (block-level DCT-only gate from the MDS0
    /// winner's distortion), and `chroma_detector_level` (the chroma
    /// complexity detector that gates the N4 arms).
    ///
    /// Allintra always derives level 0 (`tx_shortcut_level = 0`,
    /// svt_aom_sig_deriv_enc_dec_allintra :9982), so `for_preset` bakes the
    /// zeroed default — every arm is byte-neutral on a still by
    /// construction. The video arm's ladder is stamped by
    /// [`crate::encdec_arm::apply`].
    pub tx_shortcut: crate::port_enc_mode_config::encdec::TxShortcutCtrls,
}

impl FunnelCfg {
    /// C-exact per-preset derivation for the still/420 allintra path.
    /// All presets construct one; explicit arms cover 0..=8 and the tail
    /// covers 9+. Presets >= 9 clamp to eff-M9 (enc_handle.c:4634).
    pub fn for_preset(preset: i8) -> Self {
        // M6+ common tail (intra_level 6/7/8: mode_end SMOOTH, angular
        // level 4, txt groups 5/4 satd 10 rate 100, uv follows luma, no
        // SH edge filter bit).
        let m6_tail = FunnelCfg {
            bypass_encdec: true, // overridden from `preset` below
            filter_intra: true,
            prune_best_mode: false,
            // Both of these are the STILL values and every arm below spreads
            // them; the video arm stamps them in `intra_arm::apply` and at the
            // `encode_tile_rows` funnel build, where the picture's slice type
            // is known.
            skip_ang_delta_th: [-1, -1, -1],
            reduce_filter_intra: false,
            nic_num: (6, 6, 6),
            // allintra keeps all three qp-based th scalers ON at every
            // preset (enc_handle.c:3837-3892); the video arm's MR row is
            // stamped by `nic_arm::apply`.
            nic_txt_qp_scaling: true,
            mds1_cand_base_th: 1200,
            // nic_level 6 (case 6, enc_mode_config.c:4700-4716) — the CLASS
            // thresholds, live only on a non-I slice.
            mds1_cand_base_th_inter: 300,
            mds1_class_th: 200,
            mds1_band_cnt: 16,
            mds2_class_th: 10,
            mds2_band_cnt: 10,
            mds1_rank_factor: 3,
            mds2_cand_base_th: 15,
            mds2_rank_factor: 1,
            mds2_rel_dev_th: 5,
            mds3_cand_base_th: 15,
            // nic_level 6 (M5/M6) inter-class MDS3 pruning (case 6,
            // enc_mode_config.c:4711-4713). Presets 5/6/7 inherit these
            // (lvl7 == lvl6 for the class ths); 0-4 override below.
            mds3_class_th: 5,
            mds3_band_cnt: 16,
            i_mds3_class_th_mult: 50,
            // 0 at nic level 6 (enc_mode_config.c:4714); the level-11 arms
            // below set it.
            enable_skipping_mds1: false,
            // nic levels 0..=5 (enc_mode_config.c:4545..:4695); the
            // `preset >= 6` tail below stamps C's 4.
            merge_inter_cands_mult: u8::MAX,
            real_coeff_ctx: true,
            // All-intra pins SSSE_MDS3 at every preset; `intra_arm::apply`
            // overrides this for the video arm.
            spatial_sse_mds1: false,
            txs_on: true,
            dc_only_gate: false,
            txt_on: true,
            mode_end: 9,
            angular_level: 4,
            txt_group_lt16: 5,
            txt_group_ge16: 4,
            // allintra txt_level 8's inter row (set_txt_controls case 8):
            // 4/3, satd 5.
            txt_group_inter_lt16: 4,
            txt_group_inter_ge16: 3,
            txt_satd_th: 10,
            txt_satd_th_inter: 5,
            txt_rate_th: 100,
            txs_max_sq: 1,
            txs_max_nsq: 0,
            txs_inter_max_sq: 1,
            txs_inter_max_nsq: 0,
            txt_d1_off: 3,
            txt_d2_off: 3,
            txs_prev_depth_exit: 1,
            txs_quadrant_sf: 0,
            txs_lvl6_gate: false,
            coeff_rate_est_lvl: 1,
            ind_uv_mds3: false,
            ind_uv_independent: None,
            ind_uv_nfl_base: 32,
            ind_uv_last_mds1: false,
            fi_max: 0,
            edge_filter: false,
            mds0_use_hadamard_sb: true,
            mds0_dist_to_cost_th: None,
            mds0_per_class_prune: None,
            // M6 cfl_level 4: enabled, itr_th 1, cplx_th 10 (detector-gated
            // — see chroma path). Presets that spread m6_tail but do
            // independent chroma (M0..M5) are excluded by the uv-follows-luma
            // gate; M7/M8/eff-M9 override to false (cfl_level 0).
            cfl_enabled: true,
            cfl_itr_th: 1,
            cfl_cplx_th: 10,
            palette_level: 0,
            allow_sct: false,
            allow_intrabc: false,
            // Stamped below, where the preset is in scope.
            skip_sub_depth: crate::port_enc_mode_config::encdec::SkipSubDepthCtrls::default(),
            // Same — `set_depth_early_exit_ctrls` level and the PD1-arm
            // `parent_cost_bias` literal are stamped below next to
            // `skip_sub_depth`.
            depth_early_exit: crate::port_enc_mode_config::encdec::DepthEarlyExitCtrls::default(),
            parent_cost_bias: 995,
            // allintra pins `tx_shortcut_level = 0` at every preset
            // (:9982) — the all-zero struct IS level 0, and the video arm
            // stamps its own ladder in `encdec_arm::apply`.
            tx_shortcut: crate::port_enc_mode_config::encdec::TxShortcutCtrls::default(),
        };
        let mut cfg = match preset {
            // M1 (still/420): the svt_aom_get_*_allintra rows for enc_mode=1
            // give the SAME funnel-relevant config as M2 — nic_level 3
            // (svt_aom_get_nic_level_allintra :5994 `<= ENC_M2` -> 3),
            // txt_level 2, txs_level 2, filter_intra level 2 (fi_max 0 =
            // FILTER_DC only, get_filter_intra_level_allintra :12683
            // `<= ENC_M6` -> 2), intra_level 1 (mode_end PAETH, ang 1) —
            // EXCEPT chroma_level 2 (svt_aom_get_chroma_level_allintra
            // :12233 `<= ENC_M1` -> 2: ind_uv_last_mds=1, uv_nic 8,
            // skip_ind_uv_if_only_dc=0; set_chroma_controls case 2, :5757)
            // vs M2's chroma_level 4 (ind_uv_last_mds=2). This IS binding
            // even on flat chroma: chroma_level 2 runs
            // `search_best_independent_uv_mode` (a full independent uv
            // search whose distortion-sorted prune drops UV_PAETH), so a
            // luma-PAETH block resolves to UV_DC — whereas chroma_level 4's
            // `search_best_mds3_uv_mode` tests the survivors' uv-follows-
            // luma modes and picks UV_PAETH (cheap in the luma-conditioned
            // uv CDF). Differ-verified on g128 q55: C M1 codes UV_DC where
            // C M2 codes UV_PAETH. The other M1-vs-M2 deltas live outside
            // FunnelCfg — nsq_search level 10 vs 14 (NsqCfg::for_preset_qp)
            // and PD0_LVL_0 vs LVL_1 (the PD0 pick).
            // M0 (still/420): the svt_aom_get_*_allintra rows for enc_mode=0.
            // Deltas vs M1 (each C-verified):
            // - nic_level 1 (svt_aom_get_nic_level_allintra :5988 `<= ENC_M0`
            //   with OPT_NSC_STILL_IMAGE -> 1; set_nic_controls case 1 :6060):
            //   nic_scaling_level 0 -> MD_STAGE_NICS_SCAL_NUM[0] = {20,20,20};
            //   mds1_cand_base_th_intra MAX (no mds1 cand pruning), mds1 rank
            //   0; mds2/mds3 cand base 50, rank 0, rel_dev 0. (mds2/mds3 class
            //   ths 25/25 are single-intra-class-dead like the M2 case.)
            // - chroma_level 1 (svt_aom_get_chroma_level_allintra :12231
            //   `<= ENC_M0` -> 1; set_chroma_controls case 1 :5747):
            //   ind_uv_last_mds=0, uv_nic 16, skip_ind_uv_if_only_dc=0 — the
            //   independent uv search with a WIDER prune (nfl = 32*16/16 = 32).
            // - filter_intra level 1 (get_filter_intra_level_allintra :12681
            //   `<= ENC_M0` -> 1; set_filter_intra_ctrls case 1 :8053):
            //   max_filter_intra_mode FILTER_PAETH_PRED -> all five fi modes
            //   are candidates (fi_max 4), vs M1's fi_max 0 (FILTER_DC only).
            // - nsq_search level 3 vs M1's 10 (NsqCfg::for_preset_qp).
            // pd0_lvl 0, txt_level 2, txs_level 2, intra_level 1, dr_level 6
            // are all shared with M1.
            // MRP is MR's row except for the txs/encdec pieces the arm
            // applies restamp; MRS additionally restamps txt. Keeping the
            // research presets out of this arm used to drop them into the
            // eff-M9 catch-all below.
            -3..=0 => FunnelCfg {
                mode_end: 12,
                angular_level: 1,
                nic_num: (20, 20, 20),
                mds1_cand_base_th: u64::MAX,
                mds1_rank_factor: 0,
                mds2_cand_base_th: 50,
                mds2_rank_factor: 0,
                mds2_rel_dev_th: 0,
                mds3_cand_base_th: 50,
                // nic_level 1 (case 1, enc_mode_config.c:4549-4576).
                mds3_class_th: 25,
                mds3_band_cnt: 4,
                mds1_cand_base_th_inter: u64::MAX,
                mds1_class_th: u64::MAX,
                mds1_band_cnt: 0,
                mds2_class_th: 25,
                mds2_band_cnt: 4,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 2's inter row (case 2): 6/6, satd 20.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 20,
                txt_satd_th_inter: 20,
                txt_rate_th: 250,
                txs_max_sq: 2,
                txs_max_nsq: 2,
                txs_inter_max_sq: 1,
                txs_inter_max_nsq: 1,
                // txs_level 2 inter caps (set_txs_controls case 2).
                txt_d1_off: 0,
                txt_d2_off: 0,
                fi_max: 4,
                ind_uv_mds3: false,
                ind_uv_independent: Some(16),
                // M0 cfl_level 1: itr_th 2, cplx_th 0 (detector bypassed —
                // CfL always evaluated). M1..M6 keep m6_tail's level-4 (1/10).
                cfl_itr_th: 2,
                cfl_cplx_th: 0,
                ..m6_tail
            },
            1 => FunnelCfg {
                mode_end: 12,
                angular_level: 1,
                nic_num: (12, 12, 12),
                mds1_rank_factor: 0,
                mds2_cand_base_th: 30,
                mds2_rank_factor: 0,
                mds2_rel_dev_th: 0,
                mds3_cand_base_th: 25,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 2's inter row (case 2): 6/6, satd 20.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 20,
                txt_satd_th_inter: 20,
                txt_rate_th: 250,
                txs_max_sq: 2,
                txs_max_nsq: 2,
                txs_inter_max_sq: 1,
                txs_inter_max_nsq: 1,
                // txs_level 2 inter caps (set_txs_controls case 2).
                txt_d1_off: 0,
                txt_d2_off: 0,
                ind_uv_mds3: false,
                ind_uv_independent: Some(8),
                ind_uv_last_mds1: true,
                // nic_level 3 (case 3, enc_mode_config.c:4610-4638).
                mds3_class_th: 25,
                mds3_band_cnt: 8,
                mds1_cand_base_th_inter: 500,
                mds1_class_th: u64::MAX,
                mds1_band_cnt: 0,
                mds2_class_th: 25,
                mds2_band_cnt: 4,
                ..m6_tail
            },
            // M2/M3 (still/420): the M5DBG CFG enc_mode=2/3 rows
            // (docs/captures/m0m5_config_dlf.txt lines 12-13) — config ==
            // M4 except:
            // - txt_level 2 (svt_aom_set_txt_controls case 2):
            //   satd_early_exit_th_intra 20 (vs 15), groups 6/6 + rate_th
            //   250 unchanged.
            // - txs_level 2 (set_txs_controls, enc_mode_config.c:7992):
            //   intra_class_max_depth_sq/nsq = 2/2 (vs 1/0),
            //   depth1/2_txt_group_offset = 0/0 (vs 3/3).
            // - M2 additionally drops nic_level 5 -> 3 (set_nic_controls
            //   case 3, enc_mode_config.c:6124): scaling level 3 -> nums
            //   12/12/12, mds1_base 1200 rank 0, mds2_base 30 rank 0
            //   rel_dev 0, mds3_base 25 (single intra class, staging
            //   MODE_1 — same walk semantics as case 5's zeros).
            // update_cdf_level 1 (vs 2) differs only in update_mv, which
            // is forced 0 on I-slices (set_cdf_controls,
            // enc_mode_config.c:12047-12085) — no funnel impact.
            2 => FunnelCfg {
                mode_end: 12,
                angular_level: 1,
                nic_num: (12, 12, 12),
                mds1_rank_factor: 0,
                mds2_cand_base_th: 30,
                mds2_rank_factor: 0,
                mds2_rel_dev_th: 0,
                mds3_cand_base_th: 25,
                // nic_level 3 (case 3, enc_mode_config.c:4610-4638).
                mds3_class_th: 25,
                mds3_band_cnt: 8,
                mds1_cand_base_th_inter: 500,
                mds1_class_th: u64::MAX,
                mds1_band_cnt: 0,
                mds2_class_th: 25,
                mds2_band_cnt: 4,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 2's inter row (case 2): 6/6, satd 20.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 20,
                txt_satd_th_inter: 20,
                txt_rate_th: 250,
                txs_max_sq: 2,
                txs_max_nsq: 2,
                txs_inter_max_sq: 1,
                txs_inter_max_nsq: 1,
                // txs_level 2 inter caps (set_txs_controls case 2).
                txt_d1_off: 0,
                txt_d2_off: 0,
                ind_uv_mds3: true,
                ..m6_tail
            },
            3 => FunnelCfg {
                mode_end: 12,
                angular_level: 1,
                // nic_level 5 (case 5, enc_mode_config.c:4670-4696): class_th 15,
                // band 16 (== m6_tail).
                mds3_class_th: 15,
                mds1_cand_base_th_inter: 300,
                mds1_class_th: 300,
                mds1_band_cnt: 4,
                mds2_class_th: 25,
                mds2_band_cnt: 10,
                mds1_rank_factor: 0,
                mds2_cand_base_th: 20,
                mds2_rank_factor: 0,
                mds2_rel_dev_th: 0,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 2's inter row (case 2): 6/6, satd 20.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 20,
                txt_satd_th_inter: 20,
                txt_rate_th: 250,
                txs_max_sq: 2,
                txs_max_nsq: 2,
                txs_inter_max_sq: 1,
                txs_inter_max_nsq: 1,
                // txs_level 2 inter caps (set_txs_controls case 2).
                txt_d1_off: 0,
                txt_d2_off: 0,
                ind_uv_mds3: true,
                ..m6_tail
            },
            // M4 (still/420): the M5DBG CFG enc_mode=4 dump
            // (docs/captures/m0m5_config_dlf.txt line 14) — config == M5
            // except:
            // - intra_level 1 (svt_aom_get_intra_mode_levels_allintra
            //   enc_mode_config.c:6907 `<= ENC_M4`; set_intra_ctrls case 1
            //   :8469): mode_end PAETH, angular_pred_level[1] = 1 (:18) —
            //   the |delta| 1/2 skip (mode_decision.c:3268-3271) only arms
            //   at level >= 2, so ALL SEVEN deltas -3..+3 are injected per
            //   directional mode (61 regular candidates + FILTER_DC).
            // - SH enable_intra_edge_filter = 0 (enc_mode_config.c:
            //   4035-4048: angular_pred_level[1] = 1 not in {2,3}) ->
            //   directional prediction is UNFILTERED (disable_edge_filter,
            //   enc_intra_prediction.c:526), like M6.
            // - nic_level 5 (svt_aom_get_nic_level_allintra :5986
            //   `<= ENC_M4`; set_nic_controls case 5): same scaling 6 /
            //   mds1_base 1200 / mds3_base 15 / staging MODE_1 as case 6,
            //   but mds1_cand_th_rank_factor 0, mds2_cand_base_th 20,
            //   mds2_cand_th_rank_factor 0, mds2_relative_dev_th 0 (class
            //   ths 300/25/15 + band counts are dead: single intra class).
            // Depth refinement 6 (vs M5's 9) stays unported like M5's:
            // the ADAPTIVE extra depths lose the inter-depth compare on
            // every tracked cell (capture partition streams == PD0 trees).
            4 => FunnelCfg {
                mode_end: 12,
                angular_level: 1,
                // nic_level 5 (case 5, enc_mode_config.c:4670-4696): class_th 15,
                // band 16 (== m6_tail).
                mds3_class_th: 15,
                mds1_cand_base_th_inter: 300,
                mds1_class_th: 300,
                mds1_band_cnt: 4,
                mds2_class_th: 25,
                mds2_band_cnt: 10,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 3's inter row (case 3): 6/6, satd 15.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 15,
                txt_satd_th_inter: 15,
                txt_rate_th: 250,
                ind_uv_mds3: true,
                mds1_rank_factor: 0,
                mds2_cand_base_th: 20,
                mds2_rank_factor: 0,
                mds2_rel_dev_th: 0,
                ..m6_tail
            },
            // M5 (still/420): the M5DBG CFG enc_mode=5 dump
            // (docs/captures/m0m5_config_dlf.txt) — intra_level 2
            // (mode_end PAETH, ang 2), fi_max 0 (FILTER_DC only, same
            // candidate as M6), nic_level 6 with the SAME pruning ths as
            // M6 (1200/3, 15/5, 15), txt_level 3 (groups 6/6, satd 15,
            // rate 250, d1 offset 3), txs_sq depth 1, rdoq 1,
            // rate_est_level 1, chroma_level 4 (ind-uv at MDS3,
            // skip-if-only-DC, uv_nic 1), SH enable_intra_edge_filter=1.
            5 => FunnelCfg {
                mode_end: 12,
                angular_level: 2,
                txt_group_lt16: 6,
                txt_group_ge16: 6,
                // allintra txt_level 3's inter row (case 3): 6/6, satd 15.
                txt_group_inter_lt16: 6,
                txt_group_inter_ge16: 6,
                txt_satd_th: 15,
                txt_satd_th_inter: 15,
                txt_rate_th: 250,
                ind_uv_mds3: true,
                edge_filter: true,
                ..m6_tail
            },
            6 => m6_tail,
            // M7 (still/420): intra_level 7 (set_intra_ctrls case 7:
            // mode_end SMOOTH, angular 4, prune_using_best_mode 1,
            // prune_using_edge_info 0; enc_mode_config.c:8577), nic_level 7
            // (scaling 8 -> nums 4/4/4; set_nic_controls case 7 mds1_base
            // 1200/rank3, mds2 15/1/5, mds3 15 == M6), txs_level 3 (== M6),
            // filter_intra 0 (get_filter_intra_level_allintra > ENC_M6).
            // Deltas from m6_tail that were previously MISSED (latent on
            // synthetic, binding on real content):
            // - rate_est_level 4 (enc_mode_config.c:15040 `<= ENC_M8`) ->
            //   set_rate_est_ctrls case 4: coeff_rate_est_lvl 2 (the LUMA
            //   fast approximation, applied in tx_unit), update_skip_*_ctx
            //   0/0 (real_coeff_ctx false).
            // - txt_level 10 (enc_mode_config.c:15000 `<= ENC_M8`) ->
            //   set_txt_controls case 10: txt_group_intra lt16 3 / ge16 2,
            //   txt_rate_cost_th 50 (satd_early_exit 10 == M6's case 8).
            7 => FunnelCfg {
                filter_intra: false,
                prune_best_mode: true,
                nic_num: (4, 4, 4),
                real_coeff_ctx: false,
                coeff_rate_est_lvl: 2,
                txt_group_lt16: 3,
                txt_group_ge16: 2,
                // allintra txt_level 10's inter row (case 10): 2/1, satd 5.
                txt_group_inter_lt16: 2,
                txt_group_inter_ge16: 1,
                txt_satd_th_inter: 5,
                txt_rate_th: 50,
                cfl_enabled: false,
                ..m6_tail
            },
            // preset 8: nic_level 11 (scaling 15 -> nums 0/0/0 -> 1/1/1),
            // all cand thresholds 1, enable_skipping_mds1 (n1==1 makes it a
            // no-op for the PICK; it removes the MDS1 full loop's WORK, which
            // the funnel honours since 2026-09-04), txs_level 0. Shares M7's rate_est_level 4
            // (coeff_rate_est_lvl 2) and txt_level 10 (groups 3/2, rate_th
            // 50) — the same previously-missed real-content deltas.
            8 => FunnelCfg {
                filter_intra: false,
                prune_best_mode: true,
                nic_num: (0, 0, 0),
                mds1_cand_base_th: 1,
                mds2_cand_base_th: 1,
                mds3_cand_base_th: 1,
                // nic_level 11 (case 11, enc_mode_config.c:4858-4884). NOTE
                // this arm keeps m6_tail's `mds3_class_th`; see
                // `nic_arm::allintra_flattening_matches_the_ladder` for the
                // one row that is knowingly stale and why.
                mds1_cand_base_th_inter: 1,
                mds1_class_th: 75,
                mds1_band_cnt: 16,
                mds2_class_th: 0,
                mds2_band_cnt: 10,
                // nic level 11 (enc_mode_config.c:4867): one post-MDS0
                // survivor skips the MDS1 full loop.
                enable_skipping_mds1: true,
                real_coeff_ctx: false,
                txs_on: false,
                coeff_rate_est_lvl: 2,
                txt_group_lt16: 3,
                txt_group_ge16: 2,
                // allintra txt_level 10's inter row (case 10): 2/1, satd 5.
                txt_group_inter_lt16: 2,
                txt_group_inter_ge16: 1,
                txt_satd_th_inter: 5,
                txt_rate_th: 50,
                cfl_enabled: false,
                ..m6_tail
            },
            // eff-M9 (presets 9+): intra_level 8 arms the is_dc_only gate
            // (dc_only_gate); the non-DC funnel body is identical to M8
            // (nic 1/1/1, prune_best, 0/0 ctx, txs off). coeff_rate_est_lvl
            // differs (0 vs 2) but never affects a single-candidate MDS3
            // (mode = MDS0 SATD winner; coeffs are RDOQ), so the M8 chroma
            // approximation is reused.
            _ => FunnelCfg {
                filter_intra: false,
                prune_best_mode: true,
                nic_num: (0, 0, 0),
                mds1_cand_base_th: 1,
                mds2_cand_base_th: 1,
                mds3_cand_base_th: 1,
                // nic_level 11 (case 11, enc_mode_config.c:4858-4884). NOTE
                // this arm keeps m6_tail's `mds3_class_th`; see
                // `nic_arm::allintra_flattening_matches_the_ladder` for the
                // one row that is knowingly stale and why.
                mds1_cand_base_th_inter: 1,
                mds1_class_th: 75,
                mds1_band_cnt: 16,
                mds2_class_th: 0,
                mds2_band_cnt: 10,
                // nic level 11 (enc_mode_config.c:4867): one post-MDS0
                // survivor skips the MDS1 full loop.
                enable_skipping_mds1: true,
                real_coeff_ctx: false,
                // eff-M9: pcs->txs_level is 0 at the picture level, but the
                // FTR_COUPLE_VLPD0_TXS_PER_SB coupling bumps it per-SB to
                // MAX_TXS_LEVEL-1 (=5) for SBs the pd0 detector leaves at
                // PD0_LVL_6 (undemoted) — set_txs_controls case 5: intra
                // sq/nsq max depth 1, prev_depth_coeff_exit 100,
                // quadrant_th_sf 100 (enc_mode_config.c:8024, :11366). The
                // per-SB gate is applied in evaluate_leaf via txs_lvl6_gate.
                txs_on: true,
                txs_max_sq: 1,
                txs_max_nsq: 1,
                txs_prev_depth_exit: 100,
                txs_quadrant_sf: 100,
                txs_lvl6_gate: true,
                coeff_rate_est_lvl: 0,
                dc_only_gate: true,
                txt_on: false,
                // allintra txt_level 0's inter row (case 0): the search is
                // off, so these are dead — baked to C's written values so the
                // flattening pin can compare them anyway.
                txt_group_inter_lt16: 1,
                txt_group_inter_ge16: 1,
                txt_satd_th_inter: 0,
                cfl_enabled: false,
                ..m6_tail
            },
        };
        // `svt_aom_get_bypass_encdec_allintra(min(preset, M9)) > 0` — the
        // allintra bake. `encdec_arm::apply` overwrites it with the
        // bit-depth-aware video ladder on the video arm.
        cfg.bypass_encdec = preset >= 4;
        // `merge_inter_cands_mult = 4` at nic levels 6..=11 — the allintra
        // ladder reaches level 6 at M5 (`enc_mode <= M6 -> 6`,
        // `get_nic_level_allintra`), 7 at M7 and 11 at M8+, and every
        // preset below sits at level <= 5 (`(uint8_t)~0`). Inert on the
        // still path either way — there are no inter candidates to merge —
        // but the bake must match the ladder the walk derives.
        if preset >= 5 {
            cfg.merge_inter_cands_mult = 4;
        }
        // `svt_aom_sig_deriv_enc_dec_allintra`'s skip_sub_depth_lvl
        // (enc_mode_config.c:8156): `enc_mode <= ENC_M7 -> 1 else 2`, on
        // the still arm's M9-clamped enc_mode. The video arm's M1
        // boundary is stamped by `encdec_arm::apply`.
        cfg.skip_sub_depth = crate::port_enc_mode_config::encdec::set_skip_sub_depth_ctrls(
            if preset.min(9) <= crate::port_enc_mode_config::enc_mode::MRS {
                0
            } else if preset.min(9) <= 7 {
                1
            } else {
                2
            },
        )
        .expect("levels 0..=2 are in-domain");
        // `svt_aom_sig_deriv_enc_dec_allintra`'s depth_early_exit_lvl
        // (enc_mode_config.c:8104-8108): `enc_mode <= ENC_M7 -> 1 else 2`,
        // same M9-clamped enc_mode as skip_sub_depth. The video arm's M6
        // boundary is stamped by `encdec_arm::apply`.
        cfg.depth_early_exit = crate::port_enc_mode_config::encdec::set_depth_early_exit_ctrls(
            if preset.min(9) <= 7 { 1 } else { 2 },
        )
        .expect("levels 1/2 are in-domain");
        cfg
    }

    /// The MD-config overrides C applies to a coded-lossless frame
    /// (`md_config_process.c:1039-1046` + the `mimic_only_tx_4x4` consumers),
    /// on top of the preset's own config: `set_txs_controls` is forced to
    /// `txs_level = 1` (enc_mode_config.c:6166 — enabled, max depth 2 for every
    /// class, `prev_depth_coeff_exit_th` 1, group offsets 0, `quadrant_th_sf`
    /// 0), the tx-type search is off for every candidate
    /// (`mds_do_txt = 0`, product_coding_loop.c:7065/7173), and the eff-M9
    /// PD0_LVL_6-coupled gates cannot fire because `pic_pd0_lvl` is forced to 0
    /// (the `is_dc_only_safe` leaf gate and the per-SB TXS gate both key on
    /// PD0_LVL_6). NSQ is already off at every preset this port reaches
    /// (`nsq_search_level = 0`, enc_mode_config.c:4967) and `max_sq_size` 8 is
    /// applied by the caller through the partition tree, not here.
    pub fn apply_coded_lossless(&mut self) {
        self.txs_on = true;
        self.txs_max_sq = 2;
        self.txs_max_nsq = 2;
        self.txs_inter_max_sq = 2;
        self.txs_inter_max_nsq = 2;
        self.txs_prev_depth_exit = 1;
        self.txt_d1_off = 0;
        self.txt_d2_off = 0;
        self.txs_quadrant_sf = 0;
        self.txs_lvl6_gate = false;
        self.dc_only_gate = false;
        self.txt_on = false;
    }
}

pub(super) use svtav1_types::math::rd::rdcost_u64 as rdcost;

/// C `DIVIDE_AND_ROUND`.
pub(super) use svtav1_types::math::shift_u32::divide_and_round_u64 as div_round;

/// C `svt_aom_get_qp_based_th_scaling_factors(true, ..)` — the pd0 port.
pub(super) fn qp_scale_factors(cli_qp: u32) -> (u64, u64) {
    let (w, d) = crate::pd0::qp_th_scaling_factors(cli_qp);
    (w as u64, d as u64)
}

/// The three per-stage NIC caps this funnel runs its lanes at — C
/// `svt_aom_set_nics` (product_coding_loop.c:1358) for `pic_type`, read off
/// CLASS 0 of the result.
///
/// `pic_type` is `set_md_stage_counts`'s (`:1398`): 0 on an I_SLICE, 1 on an
/// inter frame that is not the highest temporal layer, 2 on one that is —
/// [`crate::port_md::nics::nics_pic_type`]. It selects the `MD_STAGE_NICS`
/// row (definitions.h:811-815: `{64,0,0,64,64}` / `{32,..}` / `{16,..}`) and
/// the per-stage minimum (`:1367-1369`: 2 when `pic_type < 2` and the stage's
/// scaling numerator is non-zero, else 1).
///
/// Why one triple is exact for every lane: on rows 1 and 2 every class has
/// the same base, so class 0's counts ARE every class's; on row 0 classes 3
/// and 4 (palette, IntraBC) share class 0's 64, and classes 1 and 2 — the
/// inter classes, whose base is 0 and whose count is therefore the bare
/// minimum — carry no candidate on an I_SLICE, so their (different) count is
/// never consulted.
///
/// Until 2026-09-04 this hardcoded row 0 (`64/32/16`) with the `pic_type < 2`
/// minimum, i.e. every inter frame ran I-slice caps: at the campaign's
/// `p6 q40` that is an MDS1 cap of 5 where C runs 3, and at `p8 q20` 3 where
/// C runs 2 (the later stages agreed). MEASURED byte-inert on the whole
/// 96-cell grid and on all eight `frames=3` cells with the row forced
/// either way, positive control included — the extra MDS1 survivors never
/// won — so this is C's derivation landing with no cell to witness it, not a
/// fix that closed one.
///
/// This is a thin front on the tier-1 `port_md::nics::set_nics` (pinned to
/// the EXPORTED C in `tests/c_parity_md_nics.rs`); the second transcription
/// that used to live here is gone. `nic_max_qp_based_th_scaling` was `true`
/// for every caller until 2026-09-26 — a stale claim that the only 0 is the
/// `default` arm at `ENC_MR` (enc_handle.c:3796), which the port CAN reach:
/// the video key frame at preset -1. Pass [`FunnelCfg::nic_txt_qp_scaling`].
pub(super) fn nic_counts(
    cli_qp: u32,
    num: (u64, u64, u64),
    pic_type: u8,
    qp_scaling: bool,
) -> (u32, u32, u32) {
    let c = crate::port_md::nics::set_nics(
        &crate::port_md::nics::NicScalingCtrls {
            stage1_scaling_num: num.0 as u32,
            stage2_scaling_num: num.1 as u32,
            stage3_scaling_num: num.2 as u32,
        },
        pic_type,
        cli_qp,
        qp_scaling,
    );
    (c.mds1[0], c.mds2[0], c.mds3[0])
}

/// C `svt_nxm_sad_kernel` (svt_nxm_sad_kernel_helper_c, compute_sad_c.c:21) —
/// the plain 8-bit SAD (sum of absolute differences) used as the bd8 fast-loop
/// chroma distortion in `search_best_independent_uv_mode`
/// (product_coding_loop.c:7643). `ctx->mds0_ctrls.mds0_dist_type` is NEVER
/// assigned anywhere in the C tree (definitions.h:892 `enum { SAD=0, VAR=1,
/// SSD=2 }`, and grep of `Source/Lib` finds no `mds0_dist_type =` site), so it
/// stays zero-initialized = SAD for EVERY preset/bit-depth — the fast loop
/// scores SAD, not the `vf` variance. `residual_sad`/`residual_sad_hbd` are the
/// u8/u16 halves of the same metric (C picks `svt_nxm_sad_kernel` vs
/// `sad_16b_kernel` on `hbd_md`). Using variance here (DC-invariant) mis-orders
/// the candidate SET on non-flat recon: a flat prediction scores 0 and displaces
/// the above-following modes (V/PAETH/D45) that SAD ranks best, dropping UV_PAETH
/// from the nfl=32 survivors where C keeps it — the gradient q32 p0 32x32 VERT_4
/// pin (a 4x16 chroma block whose luma-PAETH sub-block resolved to UV_DC under
/// variance but UV_PAETH under SAD, flipping the whole node NONE<->VERT_4).
pub(super) fn residual_sad(
    src: &[u8],
    src_stride: usize,
    sx: usize,
    sy: usize,
    pred: &[u8],
    w: usize,
    h: usize,
) -> u64 {
    let mut sad: u64 = 0;
    for r in 0..h {
        let base = (sy + r) * src_stride + sx;
        for c in 0..w {
            sad += (src[base + c] as i64 - pred[r * w + c] as i64).unsigned_abs();
        }
    }
    sad
}

/// Pristine C `svt_aom_highbd_{10,12}_variance{W}x{H}_c` (svt_psnr.c).
/// Normalize SSE and the signed residual sum separately, before subtracting.
/// C's UV call order is prediction minus source; the signed rounding makes
/// reversing those operands observably different for some residuals.
#[allow(clippy::too_many_arguments)]
pub(super) fn residual_variance_hbd(
    src: &[u16],
    src_stride: usize,
    sx: usize,
    sy: usize,
    pred: &[u16],
    w: usize,
    h: usize,
    bd: u8,
) -> u64 {
    let mut sum = 0i64;
    let mut sse = 0i64;
    for r in 0..h {
        for c in 0..w {
            let diff = i64::from(pred[r * w + c]) - i64::from(src[(sy + r) * src_stride + sx + c]);
            sum += diff;
            sse += diff * diff;
        }
    }
    let sh = u32::from(bd.saturating_sub(8));
    let sum = if sh > 0 {
        (sum + (1i64 << (sh - 1))) >> sh
    } else {
        sum
    };
    let sse = if sh > 0 {
        (sse + (1i64 << (2 * sh - 1))) >> (2 * sh)
    } else {
        sse
    };
    (sse - sum * sum / (w * h) as i64).max(0) as u64
}

/// C `sad_16b_kernel` (svt_aom_sad_16b_kernel_c), used for 16-bit
/// independent chroma admission when Ratchet's MDS0 distortion type differs
/// from VAR. Variance and SAD can admit different candidates at the cutoff.
pub(super) fn residual_sad_hbd(
    src: &[u16],
    src_stride: usize,
    sx: usize,
    sy: usize,
    pred: &[u16],
    w: usize,
    h: usize,
) -> u64 {
    let mut sad: u64 = 0;
    for r in 0..h {
        let base = (sy + r) * src_stride + sx;
        for c in 0..w {
            sad += (src[base + c] as i64 - pred[r * w + c] as i64).unsigned_abs();
        }
    }
    sad
}
