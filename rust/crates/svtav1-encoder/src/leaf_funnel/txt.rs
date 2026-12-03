//! Per-txb transform-type search.
//!
//! C `tx_type_search` (product_coding_loop.c:4660): the candidate tx-type
//! group for this block size and depth, the SATD early exit, and the RD pick.
//!
//! Split out of `leaf_funnel/mod.rs` on 2026-08-25. PURE CODE MOVEMENT: every
//! item keeps its name, order and effective visibility (file-private became
//! `pub(super)`, the same scope).

use super::*;

/// The 10-bit inputs one [`txt_search`] txb needs to run at true depth.
pub(super) struct Bd10Txb<'a> {
    /// Block-local 10-bit source and this txb's origin inside it.
    pub(super) src10: &'a [u16],
    pub(super) src10_stride: usize,
    pub(super) src10_off: usize,
    /// This txb's 10-bit prediction (txw*txh at stride txw).
    pub(super) pred10: &'a [u16],
    pub(super) qt: &'a QuantTable,
    pub(super) lambda: u64,
    pub(super) bd: u8,
}

/// txb skip / dc sign contexts from TX-local (block-span) overlay arrays.
/// `spans` are the block's above/left coeff-byte slices (4x4 units);
/// txb at (tx_x, tx_y) within the block, `tx` square dims.
pub(super) fn txb_ctx_from_spans(
    above_span: &[u8],
    left_span: &[u8],
    tx_x: usize,
    tx_y: usize,
    txw: usize,
    txh: usize,
    block_eq_tx: bool,
) -> (usize, usize) {
    // A txb of a leaf that STRADDLES the aligned frame edge (partial-SB path,
    // task #95) can sit entirely past the frame extent — its 4x4 origin then
    // exceeds the block's coeff-context span, which `above_coeff_span` /
    // `left_coeff_span` already clip to the in-frame extent. Clamp the START so
    // the slice is empty rather than panicking (start > end). An empty span is
    // exactly what `get_txb_ctx` treats as "no coded neighbour" (== a 0xFF /
    // INVALID entry -> zero contribution), which is the context of an off-frame
    // neighbour — so this is byte-neutral for every in-frame txb (start <= len,
    // clamp is a no-op) and gives the off-frame txb the unavailable-neighbour
    // context. C reads its SB-extent-padded neighbour arrays here; the off-frame
    // cells were never coded, so C's contribution is likewise zero.
    let a0 = (tx_x / 4).min(above_span.len());
    let l0 = (tx_y / 4).min(left_span.len());
    let a = &above_span[a0..(a0 + txw / 4).min(above_span.len())];
    let l = &left_span[l0..(l0 + txh / 4).min(left_span.len())];
    cc::get_txb_ctx(0, a, l, block_eq_tx, false)
}

/// The tx-shortcut gates for ONE txb's transform-type search —
/// C's `search_dct_dct_only` shortcut arms + `tx_search_skip_flag` +
/// `pf_shape`, resolved per candidate per txb.
///
/// `#[derive(Default)]` gives the all-false struct — C's level-0
/// (`tx_shortcut_level = 0`, always on a still).
#[derive(Clone, Copy, Default)]
pub(super) struct TxtGate {
    /// `use_tx_shortcuts_mds3 || bypass_tx` — OR'd into
    /// `search_dct_dct_only` (product_coding_loop.c:4560-4572).
    pub force_dct: bool,
    /// `tx_search_skip_flag` (product_coding_loop.c:5413/6990) — the
    /// MDS3 `bypass_tx_th` shortcut; every txb emits eob=0.
    pub skip_tx: bool,
    /// `pf_shape == N4_SHAPE` — keep only the top-left
    /// `(w>>2)x(h>>2)` transform quadrant.
    pub n4: bool,
}

/// `SVTAV1_TXT_XY="x,y"` per-candidate TXT-search dump tag (block org +
/// txb identity), mirroring the sibling-C `SVT_TXT_OUT` instrument lines.
#[derive(Clone, Copy)]
pub(super) struct TxtDbg {
    pub(super) abs_x: usize,
    pub(super) abs_y: usize,
    pub(super) tx_x: usize,
    pub(super) tx_y: usize,
    pub(super) mode: u8,
    pub(super) fi: u8,
    /// Inter candidate identity — `cand.mode` is meaningless for inter
    /// (it stays 0), so the mode/mv/ref/drl tuple is what joins a dump
    /// line to one candidate. `None` for intra candidates.
    pub(super) inter: Option<(u8, i8, i8, i16, i16, u8)>,
}

/// TXT search for one luma txb (`tx_type_search`, product_coding_loop.c:
/// 4660): DCT-only above 16x16 intra (ext-tx set), otherwise the intra
/// tx-type groups with SATD early exit + rate-cost gate. Returns the best
/// type's unit output.
///
/// `crop` is this txb's cropped-TX distortion extent — C computes it ONCE
/// per txb at :4664-4665 (and identically in `perform_dct_dct_tx` at
/// :5752-5754), i.e. OUTSIDE the tx-type loop, so every candidate type is
/// scored over the same in-frame region. Passed in rather than derived
/// here because the caller owns the absolute txb origin.
#[allow(clippy::too_many_arguments)]
pub(super) fn txt_search(
    src: &[u8],
    src_stride: usize,
    src_off: usize,
    pred: &[u8],
    w: usize,
    h: usize,
    crop: (usize, usize),
    depth: u8,
    txb_skip_ctx: usize,
    dc_sign_ctx: usize,
    intra_dir: usize,
    qt: &QuantTable,
    frame: &FunnelFrame,
    rates: &MdRates,
    rdoq: RdoqCtrls,
    lambda: u64,
    bd10: Option<&Bd10Txb<'_>>,
    dbg: Option<TxtDbg>,
    rate_mode: RateMode,
    gate: TxtGate,
) -> (TxUnitOut, Option<TxUnitOutHbd>, usize) {
    macro_rules! txt_dbg {
        ($($t:tt)*) => {
            #[cfg(feature = "std")]
            if let Some(d) = &dbg {
                eprint!(
                    "PTXT org=({},{}) tx=({},{}) {w}x{h} d={depth} mode={} fi={} ",
                    d.abs_x, d.abs_y, d.tx_x, d.tx_y, d.mode, d.fi
                );
                if let Some((im, r0, r1, mx, my, drl)) = d.inter {
                    eprint!("im={im} rf={r0},{r1} mv={mx},{my} drl={drl} ");
                }
                eprintln!($($t)*);
            }
        };
    }
    let c_tx = cc::tx_size_from_dims(w, h);
    // IBC chunk 7: inter-classified txbs (real inter + IntraBC) carry the
    // sentinels — the whole search then runs over the INTER ext-tx
    // machinery (tx_type_search's `is_inter`, product_coding_loop.c
    // :4597-4601, `is_inter_mode(mode) || use_intrabc`).
    let is_inter = inter_txt_dir(intra_dir);
    let qmpsnr_enabled_u8 = tx_pipeline::use_qmpsnr(
        frame.qmpsnr,
        frame.coded_lossless,
        qt.qm_level,
        frame.allintra,
        true,
    );
    let qmpsnr_enabled_hbd = bd10.is_some_and(|b| {
        tx_pipeline::use_qmpsnr(
            b.qt.qmpsnr,
            frame.coded_lossless,
            b.qt.qm_level,
            b.qt.allintra,
            true,
        )
    });
    let qmpsnr_enabled_active = if bd10.is_some() {
        qmpsnr_enabled_hbd
    } else {
        qmpsnr_enabled_u8
    };
    let skip_tx = gate.skip_tx && !qmpsnr_enabled_active;
    // search_dct_dct_only (product_coding_loop.c:4601): txt disabled
    // (eff-M9 txt_level 0 -> !mds_do_txt), dims > 32, a single-type ext
    // set, ext set index 0 — OR the tx-shortcut arms
    // (use_tx_shortcuts_mds3 || tx_search_skip_flag, :4560-4572; the skip
    // flag is cleared first when QM-PSNR is active at :4752).
    let only_dct = !frame.cfg.txt_on
        || gate.force_dct
        || skip_tx
        || w > 32
        || h > 32
        || cc::ext_tx_types(c_tx, is_inter, false) == 1
        || cc::ext_tx_set(c_tx, is_inter, false) == 0;
    // get_tx_type_group (product_coding_loop.c:4358): the group-count pair is
    // chosen on `is_intra_mode(cand->block_mi.mode)` — REAL inter blocks
    // (mode >= NEARESTMV, the INTER_TXT_DIR sentinel) take
    // `txt_group_inter_*`, while intra AND IntraBC (block_mi.mode = DC_PRED)
    // take the intra pair. The pairs split at txt_level 6+: at level 9 the
    // inter row is 3/2 where the intra row is 4/3, so a real-inter block
    // never iterates group 4's IDTX or group 5's flip/ADST-1D types.
    let intra_mode_groups = intra_dir != INTER_TXT_DIR;
    let mut groups: i32 = if only_dct {
        1
    } else if w >= 16 && h >= 16 {
        if intra_mode_groups {
            frame.cfg.txt_group_ge16
        } else {
            frame.cfg.txt_group_inter_ge16
        }
    } else if intra_mode_groups {
        frame.cfg.txt_group_lt16
    } else {
        frame.cfg.txt_group_inter_lt16
    };
    if depth == 1 && !only_dct {
        groups = (groups - frame.cfg.txt_d1_off).max(1);
    } else if depth == 2 && !only_dct {
        groups = (groups - frame.cfg.txt_d2_off).max(1);
    }

    const TX_TYPE_GROUPS: [&[usize]; 6] = [
        &[cc::DCT_DCT],
        &[10, 11], // V_DCT, H_DCT
        &[3],      // ADST_ADST
        &[1, 2],   // ADST_DCT, DCT_ADST
        &[6, 9],   // FLIPADST_FLIPADST, IDTX
        &[4, 5, 7, 8, 12, 13, 14, 15],
    ];

    let set_type = cc::ext_tx_set_type(c_tx, is_inter, false);
    #[cfg(feature = "std")]
    if dbg.is_some()
        && let Some(b) = bd10
    {
        let (mut rsum, mut rabs) = (0i64, 0i64);
        let mut row0 = [0i64; 8];
        let mut col0 = [0i64; 8];
        for r in 0..h {
            let srow = b.src10_off + r * b.src10_stride;
            let prow = r * w;
            for c in 0..w {
                let v = b.src10[srow + c] as i64 - b.pred10[prow + c] as i64;
                rsum += v;
                rabs += v.abs();
                if r == 0 && c < 8 {
                    row0[c] = v;
                }
                if c == 0 && r < 8 {
                    col0[r] = v;
                }
            }
        }
        txt_dbg!("RESID sum={rsum} abs={rabs} row0={row0:?} col0={col0:?}");
        let prow0: Vec<u16> = b.pred10[..8.min(w)].to_vec();
        let pcol0: Vec<u16> = (0..8.min(h)).map(|r| b.pred10[r * w]).collect();
        txt_dbg!("PRED row0={prow0:?} col0={pcol0:?}");
    }
    // qp-scaled SATD early-exit th (satd_th_q_weight = 1). The threshold is
    // chosen on C's `is_inter` = `is_inter_mode(mode) || use_intrabc`
    // (product_coding_loop.c:4633) — real inter AND IntraBC take the inter
    // th, which is HALF the intra one at every level >= 5 (5 vs 10). Using
    // the intra th for inter trials admits tx types C's screen rejects —
    // measured on the 104x104 p10 inter cell, where an IDTX trial at
    // satd-best delta 3.1% survives th=6 but not C's th=3.
    // `txt_qp_based_th_scaling` (product_coding_loop.c:4652) — off on the
    // video arm at `enc_mode <= ENC_MR` only (`FunnelCfg::nic_txt_qp_scaling`).
    // C scales this screen with `scs->static_config.qp`
    // (`product_coding_loop.c:4833-4837`), not the variance-boost-recentred
    // picture-QP lane. Keep the correction inside the measured Ratchet
    // allintra-still scope; Mainline and video keep the prior input here.
    let scaling_qp = if frame.reference == crate::reference::SvtReference::Ratchet && frame.allintra
    {
        frame.static_config_qp
    } else {
        frame.cli_qp
    };
    let (qw, qwd) = if frame.cfg.nic_txt_qp_scaling {
        qp_scale_factors(scaling_qp)
    } else {
        (1, 1)
    };
    let satd_th = if only_dct {
        0
    } else {
        let th = if is_inter {
            frame.cfg.txt_satd_th_inter
        } else {
            frame.cfg.txt_satd_th
        };
        div_round(th * qw, qwd)
    } as i64;

    // C's level-0 closed form replaces `out.bits`, which also feeds the
    // per-tx-type `cost` compare below. That is inert only when exactly ONE
    // type is evaluated (`only_dct`), where `best` is assigned on the sole
    // iteration whatever the cost. `coeff_rate_est_lvl == 0` implies
    // `txt_on == false` (`FunnelCfg::for_preset`'s `_ =>` arm sets both), which
    // implies `only_dct`, so the demotion below never fires today — it is a
    // structural guard so a future preset table cannot make the search
    // rate-sensitive behind our back.
    let rate_mode = if only_dct { rate_mode } else { RateMode::Exact };
    debug_assert!(only_dct || rate_mode == RateMode::Exact);

    // C's `ctx->quant_coeff_ptr[txt_itr]` / `ctx->recon_ptr[txt_itr]` pools
    // (`md_process.c:585-600`), which `svt_aom_mode_decision_context_ctor`
    // allocates ONCE per encoder thread and reuses for every trial of every
    // block — the reason C's whole-encode allocator traffic is ~2,600 calls.
    // The port's twin is two per-thread `TxOutBufs`: the trial writes into
    // `cur`, a new best swaps `cur` and `bst` (C's `best_tx_type` index), and
    // the winner is materialised into an owned `Vec` ONCE per transform unit
    // instead of once per trial.
    tx_pipeline::with_txt_out(move |txs| {
        let tx_pipeline::TxtScratch {
            cur,
            bst,
            residual: res_buf,
        } = txs;
        // WHICH BUFFER A TRIAL WRITES INTO. C picks per tx type
        // (`product_coding_loop.c:4723-4725`): `(tx_type == DCT_DCT) ?
        // cand_bf->recon : ctx->recon_ptr[tx_type]`, and the same for
        // `quant_coeff_ptr`. Both sides of C's select are POOLED — `cand_bf` comes
        // out of `cand_pred_pool` / `cand_rec_coeff_pool` / `cand_quant_pool`
        // (`md_process.c:640-655`), allocated once per encoder thread — so C pays
        // nothing either way and the split exists only to save `copy_txt_data`
        // (`:5082-5084`) when DCT_DCT wins.
        //
        // The port's owned output is a REAL allocation, so the split is drawn
        // where it pays instead: on `only_dct`, i.e. does this search have more
        // than one candidate. A one-candidate search (M9+, any dim > 32, and the
        // whole video/inter arm at preset 13, where `txt_on` is false) has no loser
        // to save an allocation on, and routing it through the pool anyway measured
        // **+4.4 % aarch64 inter peak RSS at 2048** (interleaved `mem_bisect.sh`,
        // 11 rounds: 142,112 -> 148,352 KiB median, non-overlapping) for no
        // instruction saving — macOS `libmalloc` keeps whole empty regions resident
        // and the size-class mix moved. So `only_dct` takes the pre-existing owned
        // path, byte for byte and allocation for allocation, and only a real
        // multi-candidate search pools.
        let mut best: Option<TxUnitMeta> = None;
        // The one-candidate path's own buffers. EMPTY: `tx_unit_inner` fills each
        // with the same `vec![0; n]`, at the same point in the pipeline, as
        // before this change — see `grown_out` for why that is load-bearing on
        // the memory axis and not just tidiness. Never touched at all on the
        // pooled path, and therefore never allocated there.
        let mut owned = tx_pipeline::TxOutBufs::default();
        // C's `cand_bf->residual->y_buffer`: `perform_tx_partitioning` fills it
        // ONCE per (tx-depth, TXB) with `svt_aom_residual_kernel`
        // (`product_coding_loop.c:5336`) and every tx-type trial transforms
        // that buffer — `tx_type_search` has no call-graph edge into the
        // residual kernel at any preset (`callcount_2026-09-04`'s HEADLINE #2).
        // `src`, `pred` and the dims are all invariant across the group loop
        // below, so this is the same subtraction the per-trial form did, done
        // once. Only on the multi-candidate path: a one-candidate search has
        // nothing to share it with, and the per-call derivation writes into the
        // `TxScratch` buffer it already owns.
        let shared_residual: Option<&[i16]> = if only_dct {
            None
        } else {
            let n = w * h;
            if res_buf.len() < n {
                res_buf.resize(n, 0);
            }
            let r = &mut res_buf[..n];
            svtav1_dsp::residual::residual_i16(&src[src_off..], src_stride, pred, w, w, h, r);
            Some(&*r)
        };
        // The bd10 twin of the SELECTED type (not of the u8-best type): when the
        // bd10 context is present the winner is chosen by the 10-bit cost, so both
        // outputs must come from the same tx_type.
        let mut best10: Option<TxUnitOutHbd> = None;
        let mut best_type = cc::DCT_DCT;
        let mut best_cost = u64::MAX;
        let mut dct_cost = u64::MAX;
        // C's `best_satd_tx_search` + `satd_early_exit_th`, carried across the
        // whole search (product_coding_loop.c:4643/:4645). `None` is C's
        // `if (satd_early_exit_th)` being false — the screen does not exist and
        // every gated candidate is committed, which is what `only_dct` already
        // implies (one candidate, nothing to screen).
        let mut screen = (satd_th > 0).then(|| SatdScreen::new(satd_th));

        'groups: for g in 0..groups as usize {
            for &tx_type in TX_TYPE_GROUPS[g] {
                if only_dct && tx_type != cc::DCT_DCT {
                    continue;
                }
                if tx_type != cc::DCT_DCT {
                    if AV1_EXT_TX_USED[set_type][tx_type] == 0 {
                        continue;
                    }
                    // txt_rate_cost_th (100 at M6, 250 at M5): skip types
                    // whose signalling rate alone exceeds the DCT cost
                    // fraction (product_coding_loop.c:4710-4716).
                    //
                    // The lambda here MUST be the same one that produced
                    // `dct_cost`, or the gate compares two different scales. C
                    // uses ONE `full_lambda` for both — `ctx->hbd_md ?
                    // full_lambda_md[EB_10_BIT_MD] : full_lambda_md[EB_8_BIT_MD]`
                    // (:4590) — in the gate at :4714 AND in the cost at :4944.
                    // The port had the cost on the bd10 lambda but the gate on the
                    // u8 one, so at bd10 the left side stayed 8-bit-scaled while
                    // `dct_cost` was 10-bit-scaled: the gate under-fired and the
                    // port evaluated (and sometimes picked) tx types C prunes
                    // before it ever quantizes them. `bd10.map_or` mirrors
                    // `lambda3`, so bd8 is byte-unchanged by construction.
                    let gate_lambda = bd10.map_or(lambda, |b| b.lambda);
                    let tx_type_rate = rates.txt_rate(c_tx, intra_dir, tx_type) as u64;
                    // C gates the whole prune on `txt_rate_cost_th` being
                    // non-zero (product_coding_loop.c:4947). At research txt
                    // level 1 the zero threshold means "full search", not
                    // "reject every non-DCT type".
                    if frame.cfg.txt_rate_th != 0
                        && dct_cost != u64::MAX
                        && rdcost(gate_lambda, tx_type_rate, 0) * 1000
                            > dct_cost * frame.cfg.txt_rate_th
                    {
                        txt_dbg!(
                            "cand txt={tx_type} SKIP rate_gate rate={tx_type_rate} dctcost={dct_cost}"
                        );
                        continue;
                    }
                    txt_dbg!(
                        "cand txt={tx_type} rate_gate_pass rate={tx_type_rate} dctcost={dct_cost}"
                    );
                }
                // ---- C's two-phase trial (product_coding_loop.c:4729-4776) ----
                //
                // Phase 1, the CHEAP one, is the residual + forward transform and a
                // SATD over the coefficients it produced; phase 2 — quantize,
                // conditional RDOQ, inverse, distortion, coefficient rate — runs
                // only for the trials the SATD admits. `tx_unit_screened` /
                // `tx_unit_hbd_screened` are that single pipeline with the gate at
                // C's position in its middle, so the transform feeds the SATD
                // directly and neither the residual nor the transform is derived
                // twice. Until 2026-09-04 this loop ran the WHOLE pipeline first and
                // applied the SATD post-hoc from a `txb_coeff_satd` that re-derived
                // both — 488,414 committed trials against C's 270,415 at gradient
                // 512x512 qp40 preset 2, plus 484,442 redundant residual passes
                // (`benchmarks/callcount_2026-09-04`). The ADMITTED SET is
                // unchanged: the SATDs, their order and the running minimum are the
                // same, and a rejected trial never reached `best`/`best_cost`/
                // `dct_cost` under either shape — so this is byte-identical by
                // construction, not by luck.
                //
                // bd10 (task #94): C's SATD reads `ctx->tx_coeffs` at the ACTIVE MD
                // bit depth, so with the 10-bit context present the gate runs on the
                // 10-bit transform and the u8 twin is computed only for admitted
                // trials. Every gate around the pair (group order, ext-tx set, the
                // rate-cost th, the SATD early exit, the non-signalable-eob rule) is
                // bit-depth INDEPENDENT — only the residual, the quant table, the
                // lambda and the distortion move.
                let out10 = match bd10 {
                    Some(b) => {
                        let o = tx_unit_hbd_screened(
                            frame.coded_lossless,
                            b.src10,
                            b.src10_stride,
                            b.src10_off,
                            b.pred10,
                            w,
                            0,
                            w,
                            h,
                            tx_type,
                            0,
                            txb_skip_ctx,
                            dc_sign_ctx,
                            b.qt,
                            frame.rdoq_level,
                            b.lambda,
                            frame.sharpness,
                            frame.sharp_tx_active,
                            frame.rdoq_allintra_rd_mult,
                            intra_dir == INTER_TXT_DIR,
                            rates,
                            rdoq.enabled,
                            b.bd,
                            b.qt.qm_level,
                            Some(&TxRdArgs {
                                spatial_dist: true, // MDS3
                                intra_dir,
                                coeff_rate_est_lvl: frame.cfg.coeff_rate_est_lvl,
                                tx_bias: frame.tx_bias,
                                ac_bias_eff: if frame.reference
                                    == crate::reference::SvtReference::Ratchet
                                {
                                    frame.ac_bias_eff
                                } else {
                                    0.0
                                },
                                crop,
                            }),
                            screen.as_mut(),
                            TxGate {
                                skip_tx,
                                n4: gate.n4,
                                tx_search: true,
                                qmpsnr_only_dct: only_dct,
                                ..TxGate::default()
                            },
                        )
                        .expect("high-bit-depth transform allocation");
                        if let Some(sc) = screen.as_ref() {
                            let (satd, prev) = sc.last();
                            txt_dbg!(
                                "cand txt={tx_type} satd={satd} best_satd={prev} skip={}",
                                i32::from(o.is_none())
                            );
                        }
                        match o {
                            Some(o) => Some(o),
                            // C `:4753` — the trial is dropped before quantize.
                            None => continue,
                        }
                    }
                    None => None,
                };
                let out = {
                    // The gate has already run on the 10-bit transform above when
                    // bd10 is live; passing it again here would fold the same
                    // candidate into the running minimum twice.
                    let s = if bd10.is_some() {
                        None
                    } else {
                        screen.as_mut()
                    };
                    // C's `(tx_type == DCT_DCT) ? cand_bf->quant :
                    // ctx->quant_coeff_ptr[tx_type]` select, drawn on `only_dct`
                    // — see the comment on `best` above.
                    let target = if only_dct { &mut owned } else { &mut *cur };
                    let o = {
                        tx_unit_screened_into(
                            src,
                            src_stride,
                            src_off,
                            pred,
                            w,
                            0,
                            w,
                            h,
                            tx_type,
                            0,
                            txb_skip_ctx,
                            dc_sign_ctx,
                            intra_dir,
                            qt,
                            frame,
                            rates,
                            rdoq,
                            true, // MDS3 spatial dist
                            crop,
                            true,
                            rate_mode,
                            s,
                            shared_residual,
                            TxGate {
                                skip_tx,
                                n4: gate.n4,
                                tx_search: true,
                                qmpsnr_only_dct: only_dct,
                                ..TxGate::default()
                            },
                            target,
                        )
                        .expect("tx_unit allocation")
                    };
                    if bd10.is_none()
                        && let Some(sc) = screen.as_ref()
                    {
                        let (satd, prev) = sc.last();
                        txt_dbg!(
                            "cand txt={tx_type} satd={satd} best_satd={prev} skip={}",
                            i32::from(o.is_none())
                        );
                    }
                    match o {
                        Some(o) => o,
                        None => continue,
                    }
                };
                // A non-DCT type with no coefficients is not signalable.
                let dec_eob = out10.as_ref().map_or(out.eob, |o| o.eob);
                txt_dbg!("cand txt={tx_type} eob={dec_eob}");
                if dec_eob == 0 && tx_type != cc::DCT_DCT {
                    txt_dbg!("cand txt={tx_type} SKIP eob0");
                    continue;
                }
                let cost = match (&out10, bd10) {
                    (Some(o), Some(b)) => rdcost(b.lambda, o.bits as u64, o.dist),
                    _ => rdcost(lambda, out.bits as u64, out.dist),
                };
                #[cfg(feature = "std")]
                if dbg.is_some() {
                    let (b_, d_) = match &out10 {
                        Some(o) => (o.bits, o.dist),
                        None => (out.bits, out.dist),
                    };
                    txt_dbg!(
                        "cand txt={tx_type} bits={b_} dist={d_} cost={cost} best={best_cost}{}",
                        if cost < best_cost { " NEW_BEST" } else { "" }
                    );
                }
                if cost < best_cost {
                    best_cost = cost;
                    best_type = tx_type;
                    if tx_type == cc::DCT_DCT {
                        dct_cost = cost;
                    }
                    // C's `best_tx_type = txt_itr` — the winning POOLED slot is
                    // REMEMBERED, not copied, so the two slots trade places and the
                    // next trial overwrites the discarded loser's buffers. The
                    // one-candidate path has nothing to swap: `owned` is the only
                    // buffer it ever writes.
                    if !only_dct {
                        core::mem::swap(cur, bst);
                    }
                    best = Some(out);
                    best10 = out10;
                } else if tx_type == cc::DCT_DCT {
                    dct_cost = cost;
                }
                if only_dct {
                    break 'groups;
                }
            }
        }
        txt_dbg!("WINNER txt={best_type} cost={best_cost}");
        // C `:5082-5084`: `if (best_tx_type != DCT_DCT) copy_txt_data(...)` — the
        // winner is copied out of its pooled slot ONCE per transform unit, and not
        // at all on the one-candidate path (its output went into the owned buffer
        // to begin with). `qcoeff` is stored in the block's `dep_q` and outlives this
        // call; `recon` is copied into `dep_recon` by the caller. The slices carry
        // the meta's lengths because a pooled buffer keeps the largest capacity it
        // has ever held (`recon_len == 0` reproduces the old empty-when-skipped
        // `Vec`).
        let m = best.expect("DCT_DCT always evaluated");
        let (qcoeff, recon) = if only_dct {
            // Nothing was copied: the sole trial wrote into buffers this call
            // already owned. The `truncate`s are no-ops (`owned` was sized to
            // exactly these lengths) and are kept so the `TxUnitOut` contract holds
            // by construction rather than by arithmetic agreement two screens
            // apart.
            let (mut q, mut r) = (owned.qcoeff, owned.recon);
            q.truncate(m.q_len);
            r.truncate(m.recon_len);
            (q, r)
        } else {
            (
                crate::vecpool::PoolVec::from_slice(&bst.qcoeff[..m.q_len]),
                crate::vecpool::PoolVec::from_slice(&bst.recon[..m.recon_len]),
            )
        };
        let mut out = TxUnitOut {
            eob: m.eob,
            qcoeff,
            recon,
            dist: m.dist,
            dist_pred: m.dist_pred,
            bits: m.bits,
            cul: m.cul,
            txb_culs: [m.cul, 0, 0, 0],
        };
        // C `product_coding_loop.c:5283-5314`: weighted QM-PSNR costs choose
        // the transform in video TX search, then nonzero winners are converted
        // back to pixel-space distortion before feeding mode/partition/SKIP.
        let spatial_mode_decision = !frame.allintra;
        let qmpsnr_search_u8 =
            qmpsnr_enabled_u8 && (!spatial_mode_decision || (w < 64 && h < 64 && !only_dct));
        if qmpsnr_search_u8 && spatial_mode_decision && out.eob > 0 {
            let (d, dp) = tx_pipeline::spatial_dist_pair_u8(
                src, src_off, src_stride, pred, 0, w, &out.recon, w, crop.0, crop.1, intra_dir,
                frame, true,
            );
            out.dist = d;
            out.dist_pred = dp;
        }
        if let (Some(b), Some(o10)) = (bd10, best10.as_mut()) {
            let spatial_md_hbd = !b.qt.allintra;
            let qmpsnr_search_hbd =
                qmpsnr_enabled_hbd && (!spatial_md_hbd || (w < 64 && h < 64 && !only_dct));
            if qmpsnr_search_hbd && spatial_md_hbd && o10.eob > 0 {
                let ac_eff = if frame.reference == crate::reference::SvtReference::Ratchet {
                    frame.ac_bias_eff
                } else {
                    0.0
                };
                let (d, dp) = tx_pipeline::spatial_dist_pair_hbd(
                    b.src10,
                    b.src10_off,
                    b.src10_stride,
                    b.pred10,
                    0,
                    w,
                    &o10.recon,
                    w,
                    crop.0,
                    crop.1,
                    intra_dir,
                    frame.tx_bias,
                    ac_eff,
                    true,
                );
                o10.dist = d;
                o10.dist_pred = dp;
            }
        }
        (out, best10, best_type)
    })
}
