//! Number-of-InterCandidates staging: which candidates survive each MD stage.
//!
//! C keeps candidates in a fixed-size replacement POOL per candidate class
//! (`md_stage_0`, product_coding_loop.c:9342), sorts each class with its own
//! exchange sort, and then runs a chain of deviation-threshold prunes --
//! `post_mds0_nic_pruning` (:7819), `post_mds1_nic_pruning` (:7885),
//! `post_mds2_nic_pruning` (:7961) -- each relative to that class's OWN best
//! cost, never the global one. Getting that per-class scoping wrong is what
//! let palette candidates prune out every regular mode on screen content
//! (EPICA p6: 2064 palette blocks vs C's 178); see ba58a3ec2 / 765d60a7e.
//!
//! Both stages here are PURE over the candidate list -- stage 1 reads only
//! `cli_qp` and the frame's SLICE TYPE besides the candidates and the config,
//! stage 2 reads nothing external at all. That is why they are the cleanest
//! seam in `evaluate_leaf` and the first phase to come out of it.
//!
//! # The CLASS prunes, and why they were missing until 2026-09-03
//!
//! Each of the three prunes has TWO halves: an inter-class half that can set a
//! whole class's stage count to ZERO, and an intra-class half that trims the
//! candidate count within a class (floored at 1). This module carried only the
//! trims and `post_mds2`'s class half, because C forces `mds1_class_th`
//! (`:7826`) and `mds2_class_th` (`:7897`) to the disabled sentinel on an
//! I_SLICE and applies `post_mds2`'s `MAX(25, scaled * i_mds3_class_th_mult)`
//! re-floor only there (`:7977`) -- and this funnel had only ever run on
//! I-slices. It now runs on inter frames, where all three of those facts flip.
//!
//! MEASURED, `diag 72x72 q55 p6` frame 1, block (64,32) 16x32, nic level 8
//! (`SVT_FULLCOST_OUT` + `SVT_FULLCOST_XY=64,32` through
//! `tools/ctrace-linux/run.sh`, which now dumps the per-class stage counts):
//!
//! ```text
//! n0 = 29,6,3,0,0   injected
//! n1 =  0,3,3,0,0   post_mds0: mds1_class_th (200 -> 183) deletes ALL intra
//! n2 =  0,1,0,0,0   post_mds1: mds2_class_th (10 -> 9) deletes class 2
//! n3 =  0,1,0,0,0   MDS3 evaluates ONE candidate
//! ```
//!
//! Class 2's best MDS1 cost is 36 661 249 against the MDS1 global best
//! 27 427 295 -- a 33 % deviation against a threshold of 9. The port reached
//! MDS3 with three candidates and coded the NEWMV C had already dropped, which
//! is what `docs/INTER-ENCODE-PLAN.md` §1z32 localized without being able to
//! name the threshold.

use super::*;

/// What the MDS0 -> MDS1 staging hands to the MDS1 full loop, and on to
/// [`stage_mds1_to_mds3`].
pub(super) struct Mds1Staging {
    /// Surviving candidate indices, class-CONCATENATED in class order
    /// (C0 regular, C3 palette, C4 IntraBC). NOT cost-merged across classes:
    /// C never merges them, and the winner scan's strict `<` breaks
    /// cross-class ties toward the earlier class.
    pub(super) order: Vec<usize>,
    /// Per-class segment lengths of `order` in C's class order — C0
    /// (regular intra), C1 (inter), C3 (palette), C4 (IntraBC) — or `None`
    /// on the
    /// single-class fast path.
    pub(super) seg: Option<[usize; LANES]>,
    /// C `mds0_best` -- strict `<` over the per-class sorted heads.
    pub(super) mds0_best_idx: usize,
    /// qp-scaled MDS2/MDS3 stage counts, needed by the later prunes.
    pub(super) nic2: u32,
    pub(super) nic3: u32,
    /// C `svt_aom_get_qp_based_th_scaling_factors` numerator / denominator.
    pub(super) qw: u64,
    pub(super) qwd: u64,
    /// C `pcs->slice_type != I_SLICE`. Gates the two class prunes that C
    /// forces off on an I_SLICE, and the I-slice-only `mds3_class_th`
    /// re-floor. Carried on the staging rather than re-passed so the two
    /// stages cannot disagree about which frame they are on.
    pub(super) non_i_slice: bool,
}

/// C `md_stage_0`'s replacement pool + `sort_fast_cost_based_candidates` +
/// `post_mds0_nic_pruning`, per candidate class.
// Every division here is guarded by a `best > 0` / `global_best != 0` test that
// scopes a whole block, not one expression, so `checked_div` cannot express it
// without restructuring hot RD control flow. `clippy::manual_checked_ops`
// post-dates the 1.89 MSRV floor's clippy, so the allow must tolerate being
// unknown there (`cargo +1.89 clippy` otherwise reports `unknown lint` here).
#[allow(unknown_lints, clippy::manual_checked_ops)]
pub(super) fn stage_mds0_to_mds1(
    cands: &[Cand],
    cfg: FunnelCfg,
    cli_qp: u32,
    non_i_slice: bool,
    is_highest_layer: bool,
) -> Mds1Staging {
    let ncand = cands.len();

    // -- MDS0 -> MDS1 MEMBERSHIP: C's replacement POOL, not a sort. --
    // md_stage_0 keeps candidates in max_buffers = md_stage_1_count + 1
    // slots (product_coding_loop.c:9342): the first max_buffers candidates
    // fill slots in PROCESSING order; every later candidate OVERWRITES the
    // current worst slot, where the victim scan is a FIRST-argmax with
    // strict `>` (:1692-1699) — so when two candidates TIE on fast cost at
    // the pool boundary, the EARLIER-processed one is the victim and the
    // LATER-processed one survives. After the last candidate the current
    // victim is discarded (cost set to MAX, :1708). A stable
    // sort + take(n1) keeps the EARLIER tied candidate instead — one
    // swapped survivor flips the whole SB downstream (1624307 q32 p2
    // mi(66,108): (mode5,d-1) vs (mode5,d+3) tied at fast 19175060; C
    // carries d+3, the sort carried d-1, the mds3 uv table then lost its
    // uv=2 row and tbl[SMOOTH] flipped H->SMOOTH).
    // NOTE: ties BETWEEN adjacent same-mode deltas share our injection
    // order with C; cross-mode/cross-iteration ties additionally depend on
    // C's two-iteration MDS0 order (regulars, then angular+fi, :1600) —
    // refine if a cell ever demands it.
    // C `set_md_stage_counts` (product_coding_loop.c:1394-1413): the
    // `MD_STAGE_NICS` row is the PICTURE TYPE's — I_SLICE, REF or NON-REF
    // (`:1398`) — not always the I-slice row this funnel was written for.
    let pic_type = crate::port_md::nics::nics_pic_type(!non_i_slice, is_highest_layer);
    let (nic1, nic2, nic3) = nic_counts(cli_qp, cfg.nic_num, pic_type, cfg.nic_txt_qp_scaling);
    // C runs md_stage_0's replacement pool PER CANDIDATE CLASS
    // (svt_aom_set_nics gives each class its own mds1_count, product_
    // coding_loop.c:1358; the pool + argmax-victim loop runs once per
    // cand_class_it, :9330-9360). On the allintra I-slice only two intra
    // classes are live: CAND_CLASS_0 (regular + fi intra) and
    // CAND_CLASS_3 (palette), and MD_STAGE_NICS gives BOTH base 64
    // (definitions.h:811), so each lane keeps up to `nic1` survivors and
    // MDS1/MDS3 evaluate the UNION (construct_best_sorted_arrays_md_
    // stage_3, :1455); on an inter frame every class shares one base
    // (`{32,..}` / `{16,..}`), so `nic1` is every lane's cap there too — see
    // `nic_counts`. A single shared pool let palette candidates
    // (huge SATD advantage on screen content) flood out the regular
    // survivors — EPICA p6 coded 2064 palette blocks vs C's 178. The
    // per-class dist-to-cost prune (product_coding_loop.c:1309) is INERT
    // here: allintra mds0_level == 0 (enc_mode_config.c:10042) sets
    // pruning_method_th = 0, so no class-th cut runs.
    let lane_pool = |lane: &[usize], cands: &[Cand], cap: usize| -> Vec<usize> {
        if lane.len() < cap {
            return lane.to_vec();
        }
        let argmax_first = |pool: &[usize]| -> usize {
            let mut vi = 0usize;
            let mut vc = cands[pool[0]].fast_cost;
            for (i, &ci) in pool.iter().enumerate().skip(1) {
                if cands[ci].fast_cost > vc {
                    vi = i;
                    vc = cands[ci].fast_cost;
                }
            }
            vi
        };
        let mut pool: Vec<usize> = Vec::with_capacity(cap);
        let mut victim = 0usize;
        for &ci in lane {
            if pool.len() < cap {
                pool.push(ci);
                if pool.len() == cap {
                    victim = argmax_first(&pool);
                }
            } else {
                pool[victim] = ci;
                victim = argmax_first(&pool);
            }
        }
        if pool.len() == cap {
            pool.remove(victim);
        }
        pool
    };
    // Class-partition preserving injection (processing) order within each
    // lane — the argmax-victim tie rule depends on it (the MDS0 pool
    // fix, 1624307). Regular (C0) then palette (C3), matching C's class
    // iteration order in construct_best_sorted_arrays.
    let has_palette_lane = cands.iter().any(|c| c.palette.is_some());

    // -- post_mds0_nic_pruning (product_coding_loop.c:7819) --
    // `nic_pruning_qp_based_th_scaling` (:7822) — off on the video arm at
    // `enc_mode <= ENC_MR` only (`FunnelCfg::nic_txt_qp_scaling`).
    let (qw, qwd) = if cfg.nic_txt_qp_scaling {
        qp_scale_factors(cli_qp)
    } else {
        (1, 1)
    };
    // nic_level 1 (M0) sets mds1_cand_base_th_intra = (uint64_t)~0 (no mds1
    // cand pruning); the qp-scaled threshold stays saturated so the loop
    // below never prunes (guard avoids the base*qw overflow).
    let scale_th = |base: u64| -> u64 {
        if base == u64::MAX {
            u64::MAX
        } else {
            div_round(base * qw, qwd)
        }
    };
    // C splits the post-MDS0 candidate threshold by class:
    // `is_intra_class(cidx) ? mds1_cand_base_th_intra : ..._inter`
    // (product_coding_loop.c:7840). Equal at nic level 8, 1200 vs 300 at
    // levels 4..7 — so a funnel that uses the intra half for the inter
    // classes keeps candidates C drops as soon as an inter class is live.
    let mds1_cand_th_intra = scale_th(cfg.mds1_cand_base_th);
    let mds1_cand_th_inter = scale_th(cfg.mds1_cand_base_th_inter);
    // post_mds0's CLASS prune (:7847-7862). C forces the threshold to the
    // disabled sentinel on an I_SLICE (:7826), so this is inert on every
    // still frame and live on every inter one.
    let mds1_class_th = if non_i_slice {
        scale_th(cfg.mds1_class_th)
    } else {
        u64::MAX
    };
    // C runs the intra dev-threshold prune PER CLASS (`for cidx`, :7840),
    // each relative to that class's OWN best fast cost (`cand_buff[cidx]
    // [0]`, :7845/:7868) — never the global best. The inter-class
    // (class_th) block :7847-7862 is inert on the I-slice: mds1_class_th
    // == ~0 (:7826) forces band_idx 0 (:7859), so no class is zeroed or
    // band-reduced. Running this prune over the sorted UNION with the
    // global best (as a single shared pool did) let palette — whose
    // screen-content fast cost sits far below any regular mode — prune
    // out every regular candidate (EPICA p6: 2064 palette blocks vs C's
    // 178, and every port-only block's ONLY MDS1 survivors were palette).
    // Prune each lane against its own class-best, then union + sort.
    // `global_best` is C's `best_md_stage_cost` entering post_mds0: the
    // strict-`<` minimum over the per-class sorted HEADS, computed during the
    // MDS0 class loop (:9517-9524) and therefore BEFORE any pruning.
    let dev_prune = |sorted: &[usize], cands: &[Cand], lane: usize, global_best: u64| -> usize {
        if sorted.is_empty() {
            return 0;
        }
        let best = cands[sorted[0]].fast_cost;
        // -- inter-CLASS prune (product_coding_loop.c:7847-7862) --
        // Not a trim: the `continue` arms set this class's MDS1 count to
        // ZERO, so the whole class is gone. On `diag 72x72 q55 p6` frame 1 at
        // block (64,32) this is what removes all 29 injected intra
        // candidates before MDS1 even runs.
        let mut cnt = sorted.len();
        if mds1_class_th != u64::MAX && best != 0 && global_best != 0 && best != global_best {
            if mds1_class_th == 0 {
                return 0; // C :7849-7851 md_stage_1_count = 0; continue
            }
            let dev = (best - global_best) * 100 / global_best;
            if dev != 0 {
                if dev >= mds1_class_th {
                    return 0; // C :7854-7856
                }
                if cfg.mds1_band_cnt >= 3 && cnt > 1 {
                    // C :7858-7860 band reduce (DIVIDE_AND_ROUND).
                    let band_idx = dev * (u64::from(cfg.mds1_band_cnt) - 1) / mds1_class_th;
                    cnt = div_round(cnt as u64, band_idx + 1) as usize;
                }
            }
        }
        let mds1_cand_th = if lane == 1 || lane == 2 {
            mds1_cand_th_inter
        } else {
            mds1_cand_th_intra
        };
        let mut count = 1usize;
        if best > 0 {
            while count < cnt {
                let dev = (cands[sorted[count]].fast_cost - best) * 100 / best;
                // C: `mds1_cand_th / (rank ? rank * cand_count : 1)`
                // (product_coding_loop.c:7869) — rank 0 (M4 nic case 5)
                // means the raw threshold, NOT a zero divisor.
                let div = if cfg.mds1_rank_factor != 0 {
                    cfg.mds1_rank_factor * count as u64
                } else {
                    1
                };
                if dev >= mds1_cand_th / div {
                    break;
                }
                count += 1;
            }
        }
        count
    };
    // C `sort_fast_cost_based_candidates` (product_coding_loop.c:1415) over
    // each class's surviving pool. MUST be the C exchange sort, not a stable
    // sort: on exact fast-cost ties the two differ (see [`c_exchange_sort_by`]),
    // and the pool arrangement entering it is C's buffer arrangement
    // (lane_pool), so the tie order here is the one C's MDS1 walks.
    let sort_lane = |mut lane: Vec<usize>, cands: &[Cand]| -> Vec<usize> {
        c_exchange_sort_by(&mut lane, |i| cands[i].fast_cost);
        lane
    };
    // IBC chunk 8: C classes IntraBC CAND_CLASS_4 (mode_decision.c:3659)
    // — its own MDS0 pool + per-class prunes, exactly like palette's C3.
    // The class NIC bases are all 64 on I-slices (MD_STAGE_NICS,
    // definitions.h:811-813: {64, 0, 0, 64, 64}) so every lane shares the
    // same `cap` derivation; with <= 2 IBC candidates the C4 pool never
    // overflows in practice. Union order = class order (C0, C3, C4 —
    // construct_best_sorted_arrays), stable-sorted by fast cost.
    let has_ibc_lane = cands.iter().any(|c| c.ibc.is_some());
    // The inter lanes are C's own classes 1 and 2 (`lane_of`). They must NOT
    // share lane 0 with the intra modes: the per-class dev-prune below
    // measures each candidate against its OWN class's best, and an inter
    // candidate on a well-predicted block has a fast cost far below any
    // intra mode's — the exact shape that let palette prune out every
    // regular mode before the per-class lanes landed (see the EPICA note
    // above).
    let has_inter_lane = cands.iter().any(|c| c.inter.is_some());
    // Multi-lane: `seg` carries the per-class segment lengths (k0, k3, k4)
    // of the CLASS-CONCATENATED `order` — C's cand_buff_indices structure.
    // C never merges the classes into one cost-sorted list: MDS1 evaluates
    // each class's own fast-sorted survivors (md_stage_1 per target_class),
    // and every later union (construct_best_sorted_arrays_md_stage_3,
    // :1454) is a pure concatenation in class order C0, C3, C4. The
    // previous union `sort_by_key(fast_cost)` matched C on all DISTINCT
    // costs but flipped cross-class tie/order corners (winner-scan ties,
    // uv_list order, mds1-best identity) — the screen multi-lane pins.
    let (order, seg): (Vec<usize>, Option<[usize; LANES]>) =
        if has_palette_lane || has_ibc_lane || has_inter_lane {
            let cap = (ncand as u32).min(nic1).max(1) as usize + 1;
            let lanes: [Vec<usize>; LANES] =
                core::array::from_fn(|l| (0..ncand).filter(|&i| lane_of(&cands[i]) == l).collect());
            // Per-class MDS0 replacement pool -> sort -> per-class dev-prune.
            let sorted: [Vec<usize>; LANES] =
                lanes.map(|l| sort_lane(lane_pool(&l, cands, cap), cands));
            // C `best_md_stage_cost` at post_mds0 — the min over class heads.
            let mut g = u64::MAX;
            for l in &sorted {
                if let Some(&h) = l.first()
                    && cands[h].fast_cost < g
                {
                    g = cands[h].fast_cost;
                }
            }
            let k: [usize; LANES] = core::array::from_fn(|l| dev_prune(&sorted[l], cands, l, g));
            #[cfg(feature = "std")]
            if crate::dbgenv::mrgdbg() {
                for l in 0..LANES {
                    if sorted[l].is_empty() {
                        continue;
                    }
                    let mut s = alloc::string::String::new();
                    for (r, &ci) in sorted[l].iter().enumerate() {
                        let c = &cands[ci];
                        let (m, rf) =
                            c.inter
                                .as_deref()
                                .map_or(("?".to_string(), "?".to_string()), |i| {
                                    (
                                        alloc::format!("{:?}", i.mode),
                                        alloc::format!("{:?}", i.ref_frame),
                                    )
                                });
                        s.push_str(&alloc::format!(
                            "{}{}rf{}:{}{} ",
                            if r < k[l] { "+" } else { "-" },
                            m,
                            rf,
                            c.fast_cost,
                            if c.inter.as_deref().is_some_and(|i| i.skip_mode_allowed) {
                                "(skm)"
                            } else {
                                ""
                            },
                        ));
                    }
                    std::eprintln!("NICDBG lane{l} cap={cap} k={} g={g} [{s}]", k[l]);
                }
            }
            // MDS1 evaluates the per-class survivors, class-concatenated in
            // class order (C0..C4) — NOT cost-merged.
            let mut u: Vec<usize> = Vec::new();
            for l in 0..LANES {
                u.extend_from_slice(&sorted[l][..k[l]]);
            }
            (u, Some(k))
        } else {
            // Single-class fast path (no palette candidates) — byte-identical
            // to the prior single-pool behaviour: pool -> sort -> dev-prune.
            let cap = (ncand as u32).min(nic1) as usize + 1;
            let all: Vec<usize> = (0..ncand).collect();
            let s = sort_lane(lane_pool(&all, cands, cap), cands);
            // Single class: `best == best_md_stage_cost` by construction, so
            // the class prune's `best_cost != best_md_stage_cost` guard is
            // false and the whole block is inert. Passing the head's own cost
            // says that in the code rather than in a comment.
            let g = s.first().map_or(0, |&h| cands[h].fast_cost);
            let k = dev_prune(&s, cands, 0, g);
            (s[..k].to_vec(), None)
        };
    // C mds0_best (:9518-9524): strict `<` over the per-class sorted heads
    // in class order (the head survives every dev-prune, count >= 1). On
    // the single-class path this is order[0]; on the multi-lane concat it
    // must be scanned (the concat head is C0's head, not the global min).
    let mds0_best_idx = match seg {
        Some(k) => {
            let mut bi = order[0];
            let mut bc = u64::MAX;
            let mut off = 0usize;
            for len in k {
                if let Some(head) = order.get(off)
                    && len > 0
                    && cands[*head].fast_cost < bc
                {
                    bc = cands[*head].fast_cost;
                    bi = *head;
                }
                off += len;
            }
            bi
        }
        None => order[0],
    };
    Mds1Staging {
        order,
        seg,
        mds0_best_idx,
        nic2,
        nic3,
        qw,
        qwd,
        non_i_slice,
    }
}

/// C's five candidate CLASSES (`CandClass`, definitions.h:787-794), one lane
/// each, in class order. The lane index IS the class value.
pub(super) const LANES: usize = 5;

/// C's candidate class for one funnel candidate
/// (`mode_decision.c:3646-3672`, the loop that assigns `cand->cand_class`):
///
/// | class | C's own comment | this port |
/// |---|---|---|
/// | 0 | intra, no palette, no intrabc | the regular intra lane |
/// | 1 | "MVP Prediction" — every inter mode EXCEPT `NEWMV` / `NEW_NEWMV` | `NEARESTMV` |
/// | 2 | "MV Prediction" — `NEWMV`, `NEW_NEWMV`, and everything when `merge_inter_cands` | `NEWMV` |
/// | 3 | palette | palette |
/// | 4 | IntraBC | IntraBC |
///
/// **`merge_inter_cands` IS ported** (`mode_decision.c:3638-3643`): when
/// `nic_ctrls.pruning_ctrls.merge_inter_cands_mult != ~0` and
/// `min(md_me_dist, md_pme_dist) / (bw * bh)` is under its threshold, C puts
/// EVERY inter candidate in class 2. The port stamps the decision on
/// `InterCand::cand_class` at injection (`inter_md_arm::build_inter_
/// candidates`), so this read is unconditional — the merge itself lives
/// where C's `md_me_dist`/`md_pme_dist` are known.
pub(super) fn lane_of(c: &Cand) -> usize {
    match c.inter.as_deref() {
        Some(i) => i.cand_class as usize,
        None if c.palette.is_some() => 3,
        None if c.ibc.is_some() => 4,
        None => 0,
    }
}

/// The C `CandClass` VALUE for a lane index — what the rank-staging compare
/// tests for equality. Identity now that all five lanes exist; kept as a
/// function so the two concepts stay separable if a class is ever dropped.
pub(super) fn class_value(lane: usize) -> u8 {
    lane as u8
}

/// What the MDS1 -> MDS3 staging hands to the MDS3 full loop.
pub(super) struct Mds3Staging {
    /// Per-class full-cost-sorted survivors, class-concatenated (see
    /// [`Mds1Staging::order`] for why the concatenation order is load-bearing).
    pub(super) order1: Vec<usize>,
    /// How many of `order1` MDS3 evaluates.
    pub(super) n3: usize,
}

/// C `sort_full_cost_based_candidates` + `post_mds1_nic_pruning` +
/// `post_mds2_nic_pruning`, per candidate class.
///
/// Reads the MDS1 full costs the caller has just written into `cands`.
// Every division here is guarded by a `best > 0` / `global_best != 0` test that
// scopes a whole block, not one expression, so `checked_div` cannot express it
// without restructuring hot RD control flow. `clippy::manual_checked_ops`
// post-dates the 1.89 MSRV floor's clippy, so the allow must tolerate being
// unknown there (`cargo +1.89 clippy` otherwise reports `unknown lint` here).
#[allow(unknown_lints, clippy::manual_checked_ops)]
pub(super) fn stage_mds1_to_mds3(cands: &[Cand], cfg: FunnelCfg, st: &Mds1Staging) -> Mds3Staging {
    let order = &st.order;
    let seg = st.seg;
    let mds0_best_idx = st.mds0_best_idx;
    let (nic2, nic3, qw, qwd) = (st.nic2, st.nic3, st.qw, st.qwd);
    let n1 = order.len();
    // -- Sort survivors by full cost --
    // C `sort_full_cost_based_candidates` (product_coding_loop.c:1438, the
    // post-MDS1 :9561 sort). Same exchange-sort tie semantics as the fast
    // sort: on an exact full-cost TIE the survivor set into MDS3 depends on
    // it. Measured on clic 8426ed... 512^2 bd10 p6 q5, blk (472,208) 8x8:
    // MDS1 costs {DC+fi 2709194, SMOOTH 2710447, DC 2710447} in fast order
    // [SMOOTH, DC, DC+fi] — C's i=0/j=2 swap moves SMOOTH BEHIND the tied
    // DC, so C's MDS3 pair is {DC+fi, DC} while a stable sort keeps SMOOTH
    // -> the port coded SMOOTH and desynced the whole tail of the frame
    // (305 tree flips downstream of one tie).
    // Multi-lane: C sorts PER CLASS (`sort_full_cost_based_candidates(ctx,
    // md_stage_1_count[cidx], cand_buff_indices[cidx])` inside the per-class
    // MDS1 loop, :9560-9564) — never across the union. The class segments
    // stay contiguous; the mds1 best is the strict-`<` scan over the class
    // heads in class order (:9565-9569) — on a cross-class exact full-cost
    // tie the EARLIER class keeps the best (identity feeds the rank-staging
    // `mds0_best_idx == mds1_best_idx` compare and the class +3 arm).
    let mut order1: Vec<usize> = order[..n1].to_vec();
    let mds1_best_idx = match seg {
        Some(k) => {
            let mut off = 0usize;
            for len in k {
                c_exchange_sort_by(&mut order1[off..off + len], |i| cands[i].full_cost);
                off += len;
            }
            let mut bi = order1[0];
            let mut bc = u64::MAX;
            let mut off = 0usize;
            for len in k {
                if let Some(head) = order1.get(off)
                    && len > 0
                    && cands[*head].full_cost < bc
                {
                    bc = cands[*head].full_cost;
                    bi = *head;
                }
                off += len;
            }
            bi
        }
        None => {
            c_exchange_sort_by(&mut order1, |i| cands[i].full_cost);
            order1[0]
        }
    };

    // -- post_mds1_nic_pruning (:7885) + post_mds2_nic_pruning (:7961) --
    // BOTH run PER CANDIDATE CLASS in C (`for cidx`, :7903/:7969), each
    // dev-threshold relative to that class's OWN best full_cost
    // (cand_buff[cidx][0]). Running them over the sorted UNION with the
    // global best (as the single block below did) prunes the regular
    // (DC/dir) candidates out before MDS3 whenever a palette candidate's
    // lower full cost sets `best` — the MDS1/MDS3 sibling of the MDS0
    // dev-prune fix (ba58a3ec2). Without this DC never reaches MDS3, so
    // palette wins by default even though C's DC MDS3 (residual coded)
    // beats it. The post_mds1 inter-class (mds2_class_th) block IS inert on
    // the I-slice (forced ~0, :7897) — but the post_mds2 inter-class
    // (mds3_class_th) block is NOT (:7978-7979 re-floors it to
    // MAX(25, scaled*mult) for I_SLICE); that one is applied per lane below
    // (the #71 palette under-pick root: it zeroes the regular class when its
    // best cost deviates too far from the palette global best). Only the
    // palette (multi-class) path takes the per-lane branch; the single-class
    // path is byte-identical to before (best == global best => inert).
    let mds2_cand_th = div_round(cfg.mds2_cand_base_th * qw, qwd);
    let mds3_cand_th = div_round(cfg.mds3_cand_base_th * qw, qwd);
    // Inter-class MDS1 threshold (post_mds1_nic_pruning, :7899-7901). C
    // forces it to the disabled sentinel on an I_SLICE, so it is inert on
    // every still frame — which is why the allintra funnel never carried it
    // and why an inter frame reached MDS3 with a class C had already deleted.
    let mds2_class_th = if st.non_i_slice {
        if cfg.mds2_class_th == u64::MAX {
            u64::MAX
        } else {
            div_round(cfg.mds2_class_th * qw, qwd)
        }
    } else {
        u64::MAX
    };
    // Inter-class MDS3 threshold (post_mds2_nic_pruning, :7975-7979). Unlike
    // the two above, this one is live on BOTH slice types — but the
    // MAX(25, scaled * i_mds3_class_th_mult) re-floor is I_SLICE-ONLY
    // (`if (pcs->slice_type == I_SLICE ...)`, :7977). Applying it
    // unconditionally turned nic level 8's base 5 into 250 on an inter frame,
    // i.e. a fiftyfold-looser class prune than C runs there.
    // u64::MAX == the `(uint64_t)~0` disabled sentinel.
    let mds3_class_th = if cfg.mds3_class_th == u64::MAX {
        u64::MAX
    } else {
        let scaled = div_round(cfg.mds3_class_th * qw, qwd);
        if st.non_i_slice {
            scaled
        } else {
            25u64.max(scaled * cfg.i_mds3_class_th_mult)
        }
    };
    // C `best_md_stage_cost` at post_mds2: MDS2 is bypassed on this funnel
    // (no MD_STAGE_2 full loop), so it stays the MDS1 GLOBAL best
    // (product_coding_loop.c:9580-9585) — the overall cheapest MDS1 full cost.
    let global_best = cands[mds1_best_idx].full_cost;
    // Class id for the rank-staging compare: C's CandClass VALUE.
    let class_of = |c: &Cand| -> u8 { class_value(lane_of(c)) };
    let n3;
    if let Some(ks) = seg {
        let mds1_best_class = class_of(&cands[mds1_best_idx]);
        // post_mds1 (n2) then post_mds2 (n3) for one class lane, each
        // against that lane's own best. Returns the post_mds2 survivor
        // count. `cands`/`cfg`/thresholds captured by ref; no `order1`
        // capture (lanes are copied index lists).
        let prune_lane = |lane: &[usize]| -> usize {
            if lane.is_empty() {
                return 0;
            }
            let best = cands[lane[0]].full_cost;
            // post_mds1 -> n2
            let mut n2 = lane.len().min(nic2 as usize);
            // -- inter-CLASS prune (post_mds1_nic_pruning, :7911-7928) --
            // Runs BEFORE the candidate prune and can zero the class outright
            // (C `continue`s past the candidate prune when it does). MEASURED
            // on `diag 72x72 q55 p6` frame 1, block (64,32) 16x32: class 2's
            // best MDS1 cost is 36 661 249 against the MDS1 global best
            // 27 427 295 — dev 33, against a threshold of 9 at nic level 8 /
            // CLI qp 55 — so C admits NOTHING from the NEWMV class to MDS3,
            // while the port carried that candidate through and coded it.
            if mds2_class_th != u64::MAX && best != 0 && global_best != 0 && best != global_best {
                if mds2_class_th == 0 {
                    return 0; // C :7913-7915 md_stage_2_count = 0; continue
                }
                let dev = (best - global_best) * 100 / global_best;
                if dev != 0 {
                    if dev >= mds2_class_th {
                        return 0; // C :7918-7920
                    }
                    if cfg.mds2_band_cnt >= 3 && n2 > 1 {
                        // C :7922-7925 band reduce (DIVIDE_AND_ROUND).
                        let band_idx = dev * (u64::from(cfg.mds2_band_cnt) - 1) / mds2_class_th;
                        n2 = div_round(n2 as u64, band_idx + 1) as usize;
                    }
                }
            }
            if best > 0 && 1 < n2 {
                // C rank staging (:7934-7939): +3 when this lane is NOT
                // the MDS1-best class, else +2 when the MDS0 and MDS1
                // winners coincide (only if the base factor is nonzero).
                let lane_class = class_of(&cands[lane[0]]);
                let mut rank_factor = cfg.mds2_rank_factor;
                if rank_factor != 0 {
                    if lane_class != mds1_best_class {
                        rank_factor += 3;
                    } else if mds0_best_idx == mds1_best_idx {
                        rank_factor += 2;
                    }
                }
                let mut count = 1usize;
                let mut prev_dev = (cands[lane[count]].full_cost - best) * 100 / best;
                let mut dev = prev_dev;
                while (cfg.mds2_rel_dev_th == 0 || dev <= prev_dev + cfg.mds2_rel_dev_th)
                    && dev
                        < mds2_cand_th
                            / (if rank_factor != 0 {
                                rank_factor * count as u64
                            } else {
                                1
                            })
                {
                    count += 1;
                    if count >= n2 {
                        break;
                    }
                    prev_dev = dev;
                    dev = (cands[lane[count]].full_cost - best) * 100 / best;
                }
                n2 = count;
            }
            // post_mds2 -> n3. C: md_stage_3_count = min(md_stage_2_count,
            // nic3_base) (product_coding_loop.c:9589), then post_mds2 prunes.
            let mut n3l = n2.min(nic3 as usize);
            if n3l == 0 {
                return 0; // C guard :7986 md_stage_3_count[cidx] > 0
            }
            // INTER-CLASS prune (:7993-8008): zero a class whose best full
            // cost deviates >= mds3_class_th% from the GLOBAL best (`continue`
            // skips its intra prune), else band-reduce the count. `best` is
            // this lane's best; on the single-class path best == global_best
            // so this whole block is skipped (byte-inert). The zeroing arm is
            // the #71 fix: the regular lane (best 455607) vs the palette
            // global best (295193) gives dev 54 >= 50 at q5/p6, dropping DC
            // from MDS3 so palette (the C winner) is no longer beaten.
            if mds3_class_th != u64::MAX && best != 0 && global_best != 0 && best != global_best {
                if mds3_class_th == 0 {
                    return 0; // C :7994-7996 md_stage_3_count=0; continue
                }
                let dev = (best - global_best) * 100 / global_best;
                if dev != 0 {
                    if dev >= mds3_class_th {
                        return 0; // C :8000-8002 md_stage_3_count=0; continue
                    }
                    if cfg.mds3_band_cnt >= 3 && n3l > 1 {
                        // C :8004-8007 band reduce (DIVIDE_AND_ROUND).
                        let band_idx = dev * (cfg.mds3_band_cnt as u64 - 1) / mds3_class_th;
                        n3l = div_round(n3l as u64, band_idx + 1) as usize;
                    }
                }
            }
            // INTRA-CLASS prune (mds3_cand_th, :8011-8019): C floors cand_count
            // at 1, so a band-reduced 0 is lifted back to 1 here (only the
            // inter-class `continue` above yields a true 0).
            if best > 0 {
                let mut count = 1usize;
                while count < n3l {
                    let dev = (cands[lane[count]].full_cost - best) * 100 / best;
                    if dev >= mds3_cand_th {
                        break;
                    }
                    count += 1;
                }
                n3l = count;
            }
            n3l
        };
        // The class segments are contiguous in `order1` (per-class sorted
        // above) — C's cand_buff_indices[cidx] arrays.
        let mut off = 0usize;
        let lanes: [Vec<usize>; LANES] = core::array::from_fn(|l| {
            let v = order1[off..off + ks[l]].to_vec();
            off += ks[l];
            v
        });
        let kept: [usize; LANES] = core::array::from_fn(|l| prune_lane(&lanes[l]));
        // MDS3 evaluates the class-CONCATENATED survivors in class order —
        // C `construct_best_sorted_arrays_md_stage_3` (:1454) does NOT
        // re-sort the union; the winner scan's strict-`<` therefore breaks
        // cross-class full-cost ties toward the earlier class (C0 intra
        // beats palette/IBC on an exact tie), and the ind-uv uv_list /
        // MDS3 evaluation order follow the same concatenation.
        let mut u: Vec<usize> = Vec::new();
        for l in 0..LANES {
            u.extend_from_slice(&lanes[l][..kept[l]]);
        }
        n3 = u.len();
        order1 = u;
    } else {
        // Single-class fast path — byte-identical to the prior union prune.
        let mut n2 = (n1 as u32).min(nic2) as usize;
        {
            let best = cands[order1[0]].full_cost;
            let mut count = 1usize;
            if best > 0 && count < n2 {
                // C rank staging (product_coding_loop.c:8158-8166): only
                // when the config factor is nonzero — same class (the
                // inter-class +3 arm is dead: single intra class == the
                // mds1 best class), +2 when MDS0 and MDS1 winners coincide.
                let mut rank_factor = cfg.mds2_rank_factor;
                if rank_factor != 0 && mds0_best_idx == mds1_best_idx {
                    rank_factor += 2;
                }
                let mut prev_dev = (cands[order1[count]].full_cost - best) * 100 / best;
                let mut dev = prev_dev;
                while (cfg.mds2_rel_dev_th == 0 || dev <= prev_dev + cfg.mds2_rel_dev_th)
                    && dev
                        < mds2_cand_th
                            / (if rank_factor != 0 {
                                rank_factor * count as u64
                            } else {
                                1
                            })
                {
                    count += 1;
                    if count >= n2 {
                        break;
                    }
                    prev_dev = dev;
                    dev = (cands[order1[count]].full_cost - best) * 100 / best;
                }
                n2 = count;
            }
        }
        let mut n3v = (n2 as u32).min(nic3) as usize;
        {
            let best = cands[order1[0]].full_cost;
            let mut count = 1usize;
            if best > 0 {
                while count < n3v {
                    let dev = (cands[order1[count]].full_cost - best) * 100 / best;
                    if dev >= mds3_cand_th {
                        break;
                    }
                    count += 1;
                }
                n3v = count;
            }
        }
        n3 = n3v;
    }
    Mds3Staging { order1, n3 }
}

#[cfg(test)]
mod nic_class_prune_tests {
    use super::*;
    use svtav1_types::prediction::PredictionMode;

    /// A candidate that is nothing but a lane and two costs — the only three
    /// things the NIC staging reads.
    fn cand(lane: usize, fast: u64, full: u64) -> Cand {
        let mut c = Cand {
            fast_cost: fast,
            full_cost: full,
            ..Default::default()
        };
        match lane {
            1 | 2 => {
                let mode = if lane == 2 {
                    PredictionMode::NewMv
                } else {
                    PredictionMode::NearMv
                };
                c.inter = Some(alloc::boxed::Box::new(InterCand {
                    mode,
                    ref_frame: [1, -1],
                    mv: Default::default(),
                    pred_mv: Default::default(),
                    drl_index: 0,
                    interp_filters: 0,
                    motion_mode: crate::port_entropy_inter::modes::MotionMode::SimpleTranslation,
                    num_proj_ref: 0,
                    overlappable_neighbors: 0,
                    u_pred: alloc::vec::Vec::new(),
                    v_pred: alloc::vec::Vec::new(),
                    u_pred10: alloc::vec::Vec::new(),
                    v_pred10: alloc::vec::Vec::new(),
                    wm_params: Default::default(),
                    wm_params_l1: Default::default(),
                    cand_class: lane as u8,
                    comp_group_idx: 0,
                    compound_idx: 0,
                    interinter_comp_type: 0,
                    interinter_mask_type: 0,
                    interinter_wedge_index: 0,
                    interinter_wedge_sign: false,
                    is_interintra_used: false,
                    interintra_mode: 0,
                    use_wedge_interintra: false,
                    interintra_wedge_index: 0,
                    skip_mode_allowed: false,
                    skip_mode_ctx: 0,
                    skip_mode: false,
                }));
            }
            _ => {}
        }
        assert_eq!(lane_of(&c), lane, "test cand landed in the wrong lane");
        c
    }

    /// M6's VIDEO arm is nic level 8; the still arm is level 6. This is the
    /// row the two prunes below are measured against.
    fn cfg_m6_video() -> FunnelCfg {
        let mut cfg = FunnelCfg::for_preset(6);
        crate::nic_arm::apply(
            &mut cfg,
            crate::sc_detect::ScArm::Video { is_islice: false },
            6,
            true,
            crate::reference::SvtReference::Mainline431,
        );
        assert_eq!(cfg.mds2_class_th, 10, "nic level 8 mds2_class_th");
        assert_eq!(cfg.mds1_class_th, 200, "nic level 8 mds1_class_th");
        cfg
    }

    /// The MEASURED C staging at `diag 72x72 q55 p6` frame 1, block
    /// (64,32) 16x32 — `SVT_FULLCOST_OUT` with `SVT_FULLCOST_XY=64,32`
    /// through `tools/ctrace-linux/run.sh`:
    ///
    /// ```text
    /// CNIC slice=0 mds1_class_th=200 m1band=16 mds2_class_th=10 m2band=10
    ///      mds3_class_th=5 m3band=16 imult=50 m1ci=300 m1ce=300 m1rank=3
    ///      m2c=3 m2rank=1 m2dev=5 m3c=3 scal=2,1,1 staging=1
    /// n1 = 0,3,3,0,0    n2 = 0,1,0,0,0    n3 = 0,1,0,0,0
    /// ```
    ///
    /// with these MDS1 full costs (C `st=1` rows, and the port matched five
    /// of six to the unit before this fix):
    ///
    /// | class | costs |
    /// |---|---|
    /// | 1 | 27 427 295 (NEARMV) / 29 296 708 / 32 230 458 |
    /// | 2 | 36 661 249 (NEWMV) / 37 647 060 / 44 842 470 |
    ///
    /// The MDS1 global best is class 1's 27 427 295. Class 2's head deviates
    /// 33 %, against a `mds2_class_th` of 10 base / 9 q-scaled at CLI qp 55 —
    /// so C admits NOTHING from the NEWMV class to MDS3.
    #[test]
    fn post_mds1_class_prune_deletes_the_newmv_class_on_an_inter_frame() {
        let cfg = cfg_m6_video();
        let cands = [
            cand(1, 1, 27_427_295),
            cand(1, 2, 29_296_708),
            cand(1, 3, 32_230_458),
            cand(2, 4, 36_661_249),
            cand(2, 5, 37_647_060),
            cand(2, 6, 44_842_470),
        ];
        let st = stage_mds0_to_mds1(&cands, cfg, 55, true, false);
        let out = stage_mds1_to_mds3(&cands, cfg, &st);
        assert_eq!(out.n3, 1, "C evaluates ONE candidate at MDS3 here");
        assert_eq!(
            cands[out.order1[0]].full_cost, 27_427_295,
            "the survivor is class 1's NEARMV"
        );

        // The SAME costs on an I_SLICE keep the NEWMV class, because C forces
        // `mds2_class_th` to the disabled sentinel there (:7897). This is the
        // half of the behaviour the funnel had before, and it must not move.
        let st_i = stage_mds0_to_mds1(&cands, cfg, 55, false, false);
        let out_i = stage_mds1_to_mds3(&cands, cfg, &st_i);
        assert!(
            out_i.n3 > 1,
            "the I_SLICE form must not run the class prune (got n3 = {})",
            out_i.n3
        );
    }

    /// The post-MDS0 half of the same mechanism, from the same dump:
    /// `n0 = 29,6,3` candidates injected, `n1 = 0,3,3` admitted to MDS1 —
    /// every intra candidate is deleted by `mds1_class_th` (200 base, 183
    /// q-scaled at CLI qp 55) because the intra class's best FAST cost sits
    /// far enough above the inter classes' on a translated frame.
    ///
    /// Exact fast costs are not on the C dump (it wraps the FULL cost), so
    /// this pins the ARITHMETIC at a deviation either side of the threshold
    /// rather than C's own numbers: 100 -> 300 is dev 200 >= 183 (killed),
    /// 100 -> 250 is dev 150 < 183 (kept).
    #[test]
    fn post_mds0_class_prune_can_delete_a_whole_class_on_an_inter_frame() {
        let cfg = cfg_m6_video();
        let killed = [
            cand(1, 100, 1),
            cand(0, 300, 2),
            cand(0, 310, 3),
            cand(0, 320, 4),
        ];
        let st = stage_mds0_to_mds1(&killed, cfg, 55, true, false);
        assert!(
            st.order.iter().all(|&i| killed[i].inter.is_some()),
            "dev 200 >= 183: the intra class must be gone"
        );

        let kept = [
            cand(1, 100, 1),
            cand(0, 250, 2),
            cand(0, 260, 3),
            cand(0, 270, 4),
        ];
        let st = stage_mds0_to_mds1(&kept, cfg, 55, true, false);
        assert!(
            st.order.iter().any(|&i| kept[i].inter.is_none()),
            "dev 150 < 183: the intra class must survive"
        );

        // On an I_SLICE the threshold is the disabled sentinel (:7826), so
        // even the killed case keeps its intra candidates.
        let st_i = stage_mds0_to_mds1(&killed, cfg, 55, false, false);
        assert!(
            st_i.order.iter().any(|&i| killed[i].inter.is_none()),
            "the I_SLICE form must not run the post-MDS0 class prune"
        );
    }

    /// `post_mds2_nic_pruning`'s `MAX(25, scaled * i_mds3_class_th_mult)`
    /// re-floor is I_SLICE-ONLY (`product_coding_loop.c:7977`). At nic level
    /// 8 that is the difference between a class threshold of 5 and one of
    /// 250 — a fiftyfold-looser prune, which is what the funnel applied to
    /// every inter frame before this fix.
    #[test]
    fn the_mds3_class_refloor_is_i_slice_only() {
        let cfg = cfg_m6_video();
        // Two classes whose heads deviate by 40 %: over the inter-frame
        // threshold (5), under the I-slice one (250).
        let cands = [
            cand(1, 1, 1_000_000),
            cand(1, 2, 1_010_000),
            cand(2, 3, 1_400_000),
            cand(2, 4, 1_410_000),
        ];
        // Reach post_mds2 with both classes still alive: disable the post_mds1
        // class prune only, so this test names ONE threshold.
        let mut c_no_mds2 = cfg;
        c_no_mds2.mds2_class_th = u64::MAX;
        let st = stage_mds0_to_mds1(&cands, c_no_mds2, 55, true, false);
        let inter = stage_mds1_to_mds3(&cands, c_no_mds2, &st);
        assert!(
            inter.order1.iter().all(|&i| cands[i].full_cost < 1_400_000),
            "dev 40 >= 5: the deviating class must be gone on an inter frame"
        );
        let st_i = stage_mds0_to_mds1(&cands, c_no_mds2, 55, false, false);
        let islice = stage_mds1_to_mds3(&cands, c_no_mds2, &st_i);
        assert!(
            islice
                .order1
                .iter()
                .any(|&i| cands[i].full_cost >= 1_400_000),
            "dev 40 < 250: the I-slice re-floor must keep it"
        );
    }
}
