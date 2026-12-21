//! Unit tests for the leaf funnel.
//!
//! Split out of `leaf_funnel/mod.rs` on 2026-08-25 — this was `mod tests` in
//! that file, moved verbatim and de-indented one level.

use super::*;

/// IBC chunk 7: the inter txb origins must reproduce the C
/// `tx_org[bsize][is_inter=1]` rows exactly. Depths 0/1 equal the
/// intra raster everywhere; depth 2 is the var-tx z-order on exactly
/// 6 bsizes (values extracted from transforms.c:48 during the chunk-7
/// landing — the 16X8/16X16 rows locked verbatim here, the others by
/// the parent-major rule those two pin).
#[test]
fn uv_tx_count_matches_ratchet_444_geometry() {
    use super::{max_uv_tx_dims, uv_tx_count, uv_txb_origin};
    // Ratchet `svt_aom_uv_tx_count`: independent chroma TXBs come from the
    // 32-pixel transform cap, not from the luma transform depth.
    assert_eq!(max_uv_tx_dims(64, 64), (32, 32));
    assert_eq!(uv_tx_count(64, 64), 4);
    assert_eq!(uv_tx_count(64, 32), 2);
    assert_eq!(uv_tx_count(32, 64), 2);
    assert_eq!(uv_tx_count(64, 16), 2);
    assert_eq!(uv_tx_count(16, 64), 2);
    assert_eq!(uv_tx_count(32, 32), 1);
    assert_eq!(uv_tx_count(16, 16), 1);
    assert_eq!(uv_txb_origin(64, 64, 0), (0, 0, 32, 32));
    assert_eq!(uv_txb_origin(64, 64, 1), (32, 0, 32, 32));
    assert_eq!(uv_txb_origin(64, 64, 2), (0, 32, 32, 32));
    assert_eq!(uv_txb_origin(64, 64, 3), (32, 32, 32, 32));
    assert_eq!(uv_txb_origin(64, 16, 1), (32, 0, 32, 16));
}

/// Ratchet `full_loop_uv` crops every independent chroma transform from its
/// own plane-space origin. A 64x64 4:4:4 block is four 32x32 transforms;
/// feeding the whole-block crop to each one oversizes the spatial reader,
/// while a partial edge clips only the transforms that actually reach it.
#[test]
fn uv_txb_crop_uses_each_transform_plane_origin() {
    use super::chroma::uv_txb_crop;
    // Exact-interior witness geometry: 64x64 frame, block origin (0,0).
    for (x, y) in [(0usize, 0usize), (32, 0), (0, 32), (32, 32)] {
        assert_eq!(uv_txb_crop(64, 64, 0, x, y, 32, 32), (32, 32));
    }
    // Partial-right witness geometry: aligned 104x104 frame, block origin
    // (64,0); the second column of transforms straddles the aligned edge.
    assert_eq!(uv_txb_crop(104, 104, 0, 64, 0, 32, 32), (32, 32));
    assert_eq!(uv_txb_crop(104, 104, 0, 96, 0, 32, 32), (8, 32));
    assert_eq!(uv_txb_crop(104, 104, 0, 64, 32, 32, 32), (32, 32));
    assert_eq!(uv_txb_crop(104, 104, 0, 96, 32, 32, 32), (8, 32));
    // Partial-bottom witness geometry: aligned 104x104 frame, block origin
    // (0,64); the second row of transforms straddles the aligned edge.
    assert_eq!(uv_txb_crop(104, 104, 0, 0, 64, 32, 32), (32, 32));
    assert_eq!(uv_txb_crop(104, 104, 0, 32, 64, 32, 32), (32, 32));
    assert_eq!(uv_txb_crop(104, 104, 0, 0, 96, 32, 32), (32, 8));
    assert_eq!(uv_txb_crop(104, 104, 0, 32, 96, 32, 32), (32, 8));
}

#[test]
fn inter_txb_origins_match_c_tx_org() {
    // Depth 0/1: identical to the intra raster for every dim pair.
    for &(w, h) in &[(64, 64), (32, 16), (16, 8), (8, 8), (16, 64)] {
        for depth in 0..=1u8 {
            let (txw, txh) = txb_dims_at_depth(w, h, depth);
            let cols = w / txw;
            let n = cols * (h / txh);
            for txb in 0..n {
                assert_eq!(
                    txb_org_inter(w, h, depth, txb),
                    ((txb % cols) * txw, (txb / cols) * txh),
                    "{w}x{h} d{depth} txb{txb}"
                );
            }
        }
    }
    // Depth 2, BLOCK_16X8 (C inter row):
    // {0,0},{4,0},{0,4},{4,4},{8,0},{12,0},{8,4},{12,4}.
    let c_16x8: [(usize, usize); 8] = [
        (0, 0),
        (4, 0),
        (0, 4),
        (4, 4),
        (8, 0),
        (12, 0),
        (8, 4),
        (12, 4),
    ];
    for (i, &xy) in c_16x8.iter().enumerate() {
        assert_eq!(txb_org_inter(16, 8, 2, i), xy, "16x8 d2 txb{i}");
    }
    // Depth 2, BLOCK_16X16 (C inter row).
    let c_16x16: [(usize, usize); 16] = [
        (0, 0),
        (4, 0),
        (0, 4),
        (4, 4),
        (8, 0),
        (12, 0),
        (8, 4),
        (12, 4),
        (0, 8),
        (4, 8),
        (0, 12),
        (4, 12),
        (8, 8),
        (12, 8),
        (8, 12),
        (12, 12),
    ];
    for (i, &xy) in c_16x16.iter().enumerate() {
        assert_eq!(txb_org_inter(16, 16, 2, i), xy, "16x16 d2 txb{i}");
    }
    // Vertical rects coincide with the raster even at depth 2
    // (verified against the C table): 8X16 d2.
    let (txw, txh) = txb_dims_at_depth(8, 16, 2);
    let cols = 8 / txw;
    for txb in 0..(cols * (16 / txh)) {
        assert_eq!(
            txb_org_inter(8, 16, 2, txb),
            ((txb % cols) * txw, (txb / cols) * txh),
            "8x16 d2 txb{txb}"
        );
    }
}

/// IBC chunk 7: `MdRates::txt_rate` INTER arm — the sentinel routes to
/// `inter_ext_tx` rows with the inter set indexing; the intra arm is
/// untouched (same inputs give the pre-chunk value).
#[test]
fn txt_rate_inter_sentinel_routes_to_inter_rows() {
    let fc = FrameContext::new_default();
    let cfc = cc::CoeffFc::default_for_qindex(60);
    let rates = build_md_rates(&fc, &cfc);
    // 8x8: intra set DTT4_IDTX_1DDCT (7 types), inter set ALL16.
    let tx = cc::TX_8X8;
    let intra_dct = rates.txt_rate(tx, 0, cc::DCT_DCT);
    let inter_dct = rates.txt_rate(tx, INTER_TXT_DIR, cc::DCT_DCT);
    // Both nonzero (multi-type sets), from DIFFERENT tables.
    assert!(intra_dct > 0 && inter_dct > 0);
    let set_inter = cc::ext_tx_set_type(tx, true, false);
    let eset_inter = cc::EXT_TX_SET_INDEX[1][set_inter] as usize;
    let sym = cc::AV1_EXT_TX_IND[set_inter][cc::DCT_DCT];
    assert_eq!(
        inter_dct,
        rates.inter_ext_tx[eset_inter * 4 + cc::TXSIZE_SQR_MAP[tx]][sym]
    );
    // 32x32: intra DCT-only (rate 0); inter DCT_IDTX (2 types, nonzero).
    assert_eq!(rates.txt_rate(cc::TX_32X32, 0, cc::DCT_DCT), 0);
    assert!(rates.txt_rate(cc::TX_32X32, INTER_TXT_DIR, cc::DCT_DCT) > 0);
}

/// SHIPPED-C QUIRK, second half: a tx type OUTSIDE the queried row's ext
/// set costs ZERO, because C's `{intra,inter}_tx_type_fac_bits` are
/// TX-TYPE-indexed and `svt_aom_get_syntax_rate_from_cdf(...,
/// av1_ext_tx_inv[set])` (md_rate_estimation.c:225-243) only ever writes
/// the set's own members — every other entry keeps its zero init.
///
/// Reachable in exactly one place: the IntraBC coeff cost, whose
/// `cost_dir` remap in `cost_coeffs_txb` (mirroring
/// `svt_av1_cost_coeffs_txb`'s `is_inter = is_inter_mode(mode)` WITHOUT
/// `|| use_intrabc`, rd_cost.c:392) reads the INTRA row for a tx type that
/// came from the INTER search set. This port's tables are SYMBOL-indexed,
/// so without the membership guard `AV1_EXT_TX_IND[set][out_of_set_type]`
/// returns its own 0 filler and the query silently prices SYMBOL 0.
///
/// Witness (measured, gb82-sc graph.png 512x512 q63 preset 2): block
/// mi(8,80), a 32x32 IntraBC leaf, luma txb (16,0) 16x16. C prices V_DCT
/// at 0 for a txb cost of 2808; symbol 0 of that row is IDTX and costs
/// 2489 more, taking the port to 5297 and flipping the per-txb TXT winner
/// to DCT_DCT/eob=0 where C codes V_DCT/eob=1.
#[test]
fn txt_rate_out_of_set_type_costs_zero_like_c() {
    let fc = FrameContext::new_default();
    let cfc = cc::CoeffFc::default_for_qindex(255);
    let rates = build_md_rates(&fc, &cfc);
    // The witnessed geometry: 16x16 on the INTRA row (the IntraBC
    // `cost_dir` remap sends intra_dir = DC_PRED = 0). TxType ids 10/11 =
    // V_DCT / H_DCT — both members of the INTER 16x16 set
    // (DTT9_IDTX_1DDCT) and neither a member of the INTRA one
    // (DTT4_IDTX).
    let tx = cc::TX_16X16;
    let intra_set = cc::ext_tx_set_type(tx, false, false);
    for t in [10usize, 11usize] {
        assert_eq!(
            AV1_EXT_TX_USED[intra_set][t], 0,
            "precondition: tx type {t} must be outside the intra 16x16 set"
        );
        assert_eq!(
            rates.txt_rate(tx, 0, t),
            0,
            "out-of-set tx type {t} must cost 0 on the intra row (C never \
             populates that entry), not symbol 0's rate"
        );
    }
    // Anti-vacuity: symbol 0 of that very row IS expensive, so the guard
    // is doing real work rather than agreeing with an all-zero table.
    let eset = cc::EXT_TX_SET_INDEX[0][intra_set] as usize;
    let row = (eset * 4 + cc::TXSIZE_SQR_MAP[tx]) * 13;
    assert!(
        rates.intra_ext_tx[row][0] > 0,
        "symbol 0 of the intra 16x16 DC row must be nonzero"
    );
    // In-set types on the same row still price normally.
    assert!(rates.txt_rate(tx, 0, cc::DCT_DCT) > 0);
}

/// bd10 ind_uv fast metric: [`residual_sad_hbd`] is the 16-bit SAD C sorts
/// the `search_best_independent_uv_mode` candidates by when `mds0_dist_type
/// != VAR` (`sad_16b_kernel` in product_coding_loop.c) — the fork's
/// complex-HVS SSD arm. Pin it BIT-EXACT to the real
/// `svt_aom_sad_16b_kernel_c` across the chroma sizes the uv search reaches,
/// over randomized 10-bit content. The ordinary mds0 levels 0..2 use
/// residual variance instead; using the wrong metric mis-orders the admitted
/// SET on non-flat recon.
#[test]
fn residual_sad_hbd_matches_c_sad_16b_kernel() {
    // Deterministic xorshift so the test needs no rng dependency.
    let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    for &(w, h) in &[
        (4usize, 4usize),
        (8, 8),
        (16, 16),
        (32, 32),
        (4, 8),
        (8, 4),
        (16, 8),
        (8, 16),
    ] {
        for _ in 0..300 {
            let n = w * h;
            let src: Vec<u16> = (0..n).map(|_| (next() % 1024) as u16).collect();
            let pred: Vec<u16> = (0..n).map(|_| (next() % 1024) as u16).collect();
            let port = residual_sad_hbd(&src, w, 0, 0, &pred, w, h);
            let c = svtav1_cref::sad_16b_kernel(&src, w, &pred, w, w, h) as u64;
            assert_eq!(port, c, "sad_16b mismatch at {w}x{h}: port={port} c={c}");
        }
    }
}

#[test]
fn pristine_chroma_variance_matches_sized_c_at_both_depths() {
    let mut seed = 0x42u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed & 1023) as u16
    };
    for (w, h) in [
        (4, 4),
        (4, 8),
        (4, 16),
        (8, 4),
        (8, 8),
        (8, 16),
        (8, 32),
        (16, 4),
        (16, 8),
        (16, 16),
        (16, 32),
        (16, 64),
        (32, 8),
        (32, 16),
        (32, 32),
        (32, 64),
        (64, 16),
        (64, 32),
        (64, 64),
    ] {
        let stride = w + 5;
        for _ in 0..30 {
            let src: Vec<u16> = (0..stride * (h + 1)).map(|_| next()).collect();
            let pred: Vec<u16> = (0..w * h).map(|_| next()).collect();
            let offset = stride + 2;
            let got = residual_variance_hbd(&src, stride, 2, 1, &pred, w, h, 10);
            let expected = svtav1_cref::chroma_variance10(&pred, w, &src[offset..], stride, w, h);
            assert_eq!(got, u64::from(expected), "10-bit {w}x{h}");
            let src8: Vec<u8> = src.iter().map(|x| (x >> 2) as u8).collect();
            let pred8: Vec<u8> = pred.iter().map(|x| (x >> 2) as u8).collect();
            assert_eq!(
                svtav1_dsp::variance::variance_diff(&pred8, w, &src8[offset..], stride, w, h),
                svtav1_cref::variance(w, h, &pred8, 0, w, &src8, offset, stride).0
            );
        }
    }
    // Signed rounding is asymmetric. Pin an actual witness in BOTH orders.
    let mut pred = [0u16; 16];
    pred[0] = 6;
    pred[1] = 8;
    let src = [0u16; 16];
    let forward = residual_variance_hbd(&src, 4, 0, 0, &pred, 4, 4, 10);
    let reverse = residual_variance_hbd(&pred, 4, 0, 0, &src, 4, 4, 10);
    assert_eq!(
        forward,
        u64::from(svtav1_cref::chroma_variance10(&pred, 4, &src, 4, 4, 4))
    );
    assert_eq!(
        reverse,
        u64::from(svtav1_cref::chroma_variance10(&src, 4, &pred, 4, 4, 4))
    );
    assert_ne!(forward, reverse);
}

/// The bd10 CfL AC luma has TWO producers that must agree: the in-search
/// [`cfl_ac_subsample_hbd`], which overlays the block's *uncommitted*
/// winner recon onto the frame's ROUND_UV pair, and the re-encode
/// post-pass's [`cfl_ac_from_frame_recon_hbd`], which reads the pair
/// straight out of the committed frame recon. They are only allowed to
/// differ before the block is committed; once the frame recon HOLDS the
/// block (exactly the post-pass's situation, since `bd10_reencode_luma`
/// walks the whole frame before chroma starts) they must be identical.
/// This pins that invariant, which is what lets the post-pass reproduce
/// the search's CfL prediction — the condition for re-encoding UV_CFL_PRED
/// leaves correctly.
#[test]
fn cfl_ac_producers_agree_once_block_is_committed() {
    use svtav1_dsp::intra_pred::CFL_BUF_LINE;
    let stride = 64usize;
    // Deterministic pseudo-random 10-bit frame recon.
    let mut frame = alloc::vec![0u16; stride * stride];
    let mut s: u32 = 0x1234_5678;
    for px in frame.iter_mut() {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *px = ((s >> 13) & 0x3ff) as u16;
    }
    // (block x, y, w, h) — the >=8 fast path, a 4-wide and a 4-high
    // sub-8 chroma-ref pair, and an off-origin 8x8.
    // Legal AV1 leaf geometries only: an N-wide block is N-aligned in x
    // (and N-high in y), so the ROUND_UV pair origin `abs & !7` never
    // splits the block across the pair. The >=8 fast path, then the two
    // sub-8 chroma-ref shapes (4xN at an 8-aligned x, Nx4 at an 8-aligned
    // x with an odd 4-row offset).
    for &(bx, by, w, h) in &[(8, 8, 8, 8), (16, 24, 16, 16), (8, 8, 4, 8), (8, 12, 8, 4)] {
        let cw = w.max(8) / 2;
        let chh = h.max(8) / 2;
        // The block's own recon, as the search carries it (`best_recon10`).
        let mut blk = alloc::vec![0u16; w * h];
        for r in 0..h {
            let src = (by + r) * stride + bx;
            blk[r * w..(r + 1) * w].copy_from_slice(&frame[src..src + w]);
        }
        let mut a = alloc::vec![0i16; CFL_BUF_LINE * chh.max(1)];
        cfl_ac_subsample_hbd(&frame, stride, &blk, bx, by, w, h, 1, &mut a);
        svtav1_dsp::intra_pred::cfl_subtract_average(&mut a, cw, chh);
        let mut b = alloc::vec![0i16; CFL_BUF_LINE * chh.max(1)];
        cfl_ac_from_frame_recon_hbd(&frame, stride, bx, by, w, h, cw, chh, 1, &mut b);
        assert_eq!(a, b, "CfL AC producers disagree for {w}x{h} at ({bx},{by})");
        // Non-degenerate: a flat AC would make the comparison vacuous.
        assert!(
            a[..cw].iter().any(|&v| v != a[0]),
            "AC row is constant for {w}x{h} — test content is degenerate"
        );
    }
}

/// `cfl_idx_to_alpha` round-trips the packed `(u << 4) + v` index and the
/// joint sign exactly as C's `cfl_idx_to_alpha` (intra_prediction.h:134);
/// the re-encode post-pass re-derives both plane alphas from the leaf's
/// stored `cfl_alpha_idx`/`cfl_alpha_signs`, so a mis-unpack there would
/// silently mispredict chroma on every CfL leaf.
#[test]
fn cfl_idx_to_alpha_unpacks_both_planes() {
    // joint_sign 6 decodes to (signU = POS, signV = NEG) via C's
    // CFL_SIGN_U/V ((js+1)/3, (js+1)%3). The magnitude index c maps to
    // |alpha| = c + 1, so c=1 POS is +2 and c=2 NEG is -3 — cross-checked
    // against a real C `md_cfl_rd_pick_alpha` dump, where idx=2/sgn=6
    // evaluated alpha +1 on U (c=0) and -3 on V (c=2).
    assert_eq!(cfl_idx_to_alpha((1 << 4) + 2, 6, 0), 2); // u c=1, POS
    assert_eq!(cfl_idx_to_alpha((1 << 4) + 2, 6, 1), -3); // v c=2, NEG
    assert_eq!(cfl_idx_to_alpha(2, 6, 0), 1); // u c=0, POS
    assert_eq!(cfl_idx_to_alpha(2, 6, 1), -3); // v c=2, NEG
    // CFL_SIGN_ZERO on a plane forces alpha 0 regardless of magnitude.
    let js = plane_sign_to_joint_sign(0, 0, 1); // (ZERO, NEG)
    assert_eq!(cfl_idx_to_alpha((7 << 4) + 7, js, 0), 0);
}

/// Instrumented-capture pins: `M6FNL NICS c0` lines — mds1/2/3
/// counts at CLI qp 20/40/55 (M6 nic level 6, nums 6/6/6, base
/// 24/12/6 q-scaled).
///
/// (These docs + a stray duplicate `#[test]` were left attached to the
/// CfL producers test by the 977136df8 splice; relocated here, where the
/// test they describe lives.)
#[test]
fn nic_counts_match_c() {
    // M6 (nic level 6): nums 6/6/6, I-slice row.
    assert_eq!(nic_counts(20, (6, 6, 6), 0, true), (8, 4, 2));
    assert_eq!(nic_counts(40, (6, 6, 6), 0, true), (15, 8, 4));
    assert_eq!(nic_counts(55, (6, 6, 6), 0, true), (22, 11, 5));
    // M8 (nic level 11 -> scaling level 15 -> nums 0/0/0): the min-1
    // floor (scaling num == 0) pins every stage to 1 at all tracked qps.
    assert_eq!(nic_counts(20, (0, 0, 0), 0, true), (1, 1, 1));
    assert_eq!(nic_counts(40, (0, 0, 0), 0, true), (1, 1, 1));
    assert_eq!(nic_counts(55, (0, 0, 0), 0, true), (1, 1, 1));
}

/// The INTER rows, at the cells the campaign stands on — the values C's
/// `SVT_FULLCOST_OUT` dump reported for picture type 1
/// (`docs/INTER-ENCODE-PLAN.md` §1z³³: `diag 72x72 q55 p6`, nic level 8,
/// caps 4/2/2 where the I-slice row gives 7/2/2), and the two derived from
/// the same table for the grid's other live nic levels. Each pair asserts
/// the row is OBSERVABLE at that cell (the I-slice value differs), so a
/// `nic_counts` that ignored `pic_type` fails here by name rather than by
/// the sweep below.
#[test]
fn nic_counts_inter_rows_at_the_campaign_cells() {
    // p6 (video nic level 8, nums 2/1/1).
    assert_eq!(nic_counts(55, (2, 1, 1), 1, true), (4, 2, 2));
    assert_eq!(nic_counts(55, (2, 1, 1), 0, true), (7, 2, 2));
    assert_eq!(nic_counts(40, (2, 1, 1), 1, true), (3, 2, 2));
    assert_eq!(nic_counts(40, (2, 1, 1), 0, true), (5, 2, 2));
    // p8 (video nic level 9, nums 2/0/0): the MDS1 cap is the only stage
    // with a numerator, and the row still moves it.
    assert_eq!(nic_counts(20, (2, 0, 0), 1, true), (2, 1, 1));
    assert_eq!(nic_counts(20, (2, 0, 0), 0, true), (3, 1, 1));
    // Picture type 2 (highest temporal layer, unreachable on a flat GOP)
    // loses the minimum-of-2 as well: base 16, `16 * 2 / 16 = 2`, then
    // qp 20 scales `2 * 20 / 63` to 1 and the floor is 1, not 2.
    assert_eq!(nic_counts(20, (2, 0, 0), 2, true), (1, 1, 1));
}

/// The same function against the REAL exported C, over EVERY row of
/// `MD_STAGE_NICS_SCAL_NUM` and every CLI qp — **evidence tier 1**
/// (`docs/WORKING-ON-THIS.md` §4), where `nic_counts_match_c` above is a
/// handful of transcribed values.
///
/// This is the function the funnel actually runs.
/// `crates/svtav1-encoder/tests/c_parity_md_nics.rs` gates a DIFFERENT
/// transcription of the same C function — `port_md::nics::set_nics`, which has
/// no caller on the live path — and its "exhaustive over the reachable grid"
/// sweep draws the scaling numerators from `[0,1,2,4,8,12,16,20,32]` /
/// `[0,1,8,16,32]` and the qp from nine points. Neither set contains
/// `(4, 4, 4)`, which is `nic_scaling_level` 8, i.e. `nic_level` 7 — the level
/// the VIDEO arm takes at presets 4 and 5 — and neither contains qp 40. So the
/// cell the inter campaign is standing on (`gradient 72x88 q40 p5`) sat in a
/// hole in both gates: one covered the wrong function, the other the wrong
/// grid. Found 2026-09-01 while attributing that cell's byte delta.
///
/// Since 2026-09-04 `nic_counts` is a front on `port_md::nics::set_nics`
/// (one transcription, not two) and takes the PICTURE TYPE, so this sweep
/// runs all three `MD_STAGE_NICS` rows — the I-slice row this funnel was
/// written for and the two inter rows it now runs on the campaign's frames.
///
/// `nic_max_qp_based_th_scaling` is `true` at every preset on both arms
/// EXCEPT the video `default` arm at `ENC_MR` (enc_handle.c:3796 — preset -1,
/// which IS reachable: `svt_aom_get_nic_level_default(MR)` = level 1). The
/// flag is `nic_counts`'s 4th arg, fed by `FunnelCfg::nic_txt_qp_scaling`;
/// the `false` half is asserted at the end of this test so the plumbing is a
/// recorded decision, not an accident.
#[test]
fn nic_counts_match_the_real_c_over_every_scaling_row_and_qp() {
    // C `MD_STAGE_NICS_SCAL_NUM` (definitions.h:819), stages 1..3 of each row.
    const ROWS: [(u8, u8, u8); 16] = [
        (20, 20, 20),
        (18, 18, 18),
        (16, 16, 16),
        (12, 12, 12),
        (10, 10, 10),
        (8, 8, 8),
        (6, 6, 6),
        (4, 5, 5),
        (4, 4, 4),
        (3, 4, 4),
        (3, 3, 3),
        (3, 2, 2),
        (3, 1, 1),
        (2, 1, 1),
        (2, 0, 0),
        (0, 0, 0),
    ];
    let mut checked = 0usize;
    let mut rows_differ = 0usize;
    for row in ROWS {
        for qp in 0..=63u32 {
            let mut per_type = [(0u32, 0u32, 0u32); 3];
            for pic_type in 0u8..3 {
                let c = svtav1_cref::mode_decision::set_nics(row, pic_type, qp, true);
                let r = nic_counts(
                    qp,
                    (u64::from(row.0), u64::from(row.1), u64::from(row.2)),
                    pic_type,
                    true,
                );
                assert_eq!(
                    (c.mds1[0], c.mds2[0], c.mds3[0]),
                    r,
                    "nic_counts row={row:?} qp={qp} pic_type={pic_type}"
                );
                per_type[usize::from(pic_type)] = r;
                checked += 1;
            }
            if per_type[0] != per_type[1] || per_type[1] != per_type[2] {
                rows_differ += 1;
            }
        }
    }
    assert_eq!(checked, 16 * 64 * 3, "the sweep must actually have run");
    // ANTI-VACUITY on the picture-type axis: the three rows must actually
    // produce different counts somewhere, or agreement with C on all three
    // could be agreement on one row read three times.
    assert!(
        rows_differ > 0,
        "the picture type must be observable somewhere in the sweep"
    );

    // The exact cell the campaign stands on, spelled out so a regression names
    // itself: video nic_level 7 (presets 4/5) and 8 (preset 6) at CLI qp 40,
    // on the I-slice row (frame 0) and the REF row (frame 1 of a flat GOP).
    assert_eq!(nic_counts(40, (4, 4, 4), 0, true), (10, 5, 3));
    assert_eq!(nic_counts(40, (2, 1, 1), 0, true), (5, 2, 2));
    assert_eq!(nic_counts(40, (4, 4, 4), 1, true), (5, 3, 2));
    assert_eq!(nic_counts(40, (2, 1, 1), 1, true), (3, 2, 2));

    // ANTI-VACUITY on the qp axis: without the qp scaling the counts differ,
    // so a `nic_counts` that dropped it would fail the sweep above rather than
    // pass it by symmetry.
    let unscaled = svtav1_cref::mode_decision::set_nics((4, 4, 4), 0, 40, false);
    assert_ne!(
        (unscaled.mds1[0], unscaled.mds2[0], unscaled.mds3[0]),
        nic_counts(40, (4, 4, 4), 0, true),
        "qp scaling must be observable at this cell"
    );

    // The video-MR row: `nic_max_qp_based_th_scaling = 0` leaves the
    // scal-derived counts UNSCALED. This is the cell that closed the p-1
    // video key-frame divergence — C's `SVT_FULLCOST_OUT` reported
    // `n1=66 n2=40 n3=20` (cap-clamped, not qp-shrunk) on diag 72x88 q40.
    assert_eq!(
        nic_counts(40, (20, 20, 20), 0, false),
        {
            let c = svtav1_cref::mode_decision::set_nics((20, 20, 20), 0, 40, false);
            (c.mds1[0], c.mds2[0], c.mds3[0])
        },
        "the unscaled MR row must match C at the p-1 key-frame cell"
    );
    assert_eq!(nic_counts(40, (20, 20, 20), 0, false), (80, 40, 20));
}

/// `pd_process.c:5559-5561` as a truth table, with the flat-GOP row that two
/// paraphrases in this port got wrong (`inter_hdr_arm` carried
/// `temporal_layer_index != hierarchical_levels` until 2026-09-04, which is
/// FALSE at (0, 0) where C is TRUE for `is_not_last_layer`).
#[test]
fn is_highest_layer_matches_pd_process() {
    use crate::port_picstruct::is_highest_layer;
    // Flat GOP: never highest, whatever the layer says.
    assert!(!is_highest_layer(0, 0));
    // Pyramids: only the top layer.
    assert!(!is_highest_layer(0, 1));
    assert!(is_highest_layer(1, 1));
    assert!(!is_highest_layer(0, 3));
    assert!(!is_highest_layer(2, 3));
    assert!(is_highest_layer(3, 3));
    assert!(is_highest_layer(5, 5));
}

/// RDCOST identity from the captured g64 q55 MDS3 rows: the DC
/// candidate's full cost decomposition
/// (rate 547+273+176560+112+112+1280+26, dist 10963760).
#[test]
fn rdcost_matches_capture() {
    assert_eq!(rdcost(1527856, 178910, 10963760), 1937245493);
    // H row: rate 181608, dist 10996528 -> 1949490882.
    assert_eq!(rdcost(1527856, 181608, 10996528), 1949490882);
    // MDS0 fast cost, DC @ q55: rate 820, satd 204088 << 4.
    assert_eq!(rdcost(1527856, 820, 204088 << 4), 420419181);
}

/// Mode/uv/fi/tx_size rate pins from the M6FNL MDS0/FLC dumps
/// (default contexts, coeff tables at the respective qindexes).
#[test]
fn md_rates_match_c_captures() {
    let fc = crate::entropy::context::FrameContext::new_default();
    let cfc = crate::entropy::coeff_c::CoeffFc::default_for_qindex(220);
    let r = build_md_rates(&fc, &cfc);
    // kf y mode at ctx (0,0): DC 547, SMOOTH 1556 (q55 64x64 flr).
    assert_eq!(r.kf_y[0][0][0], 547);
    assert_eq!(r.kf_y[0][0][9], 1556);
    // V/H flr include the angle0 symbol: 2874 / 2555.
    assert_eq!(r.kf_y[0][0][1] + r.angle[0][3], 2874);
    assert_eq!(r.kf_y[0][0][2] + r.angle[1][3], 2555);
    // uv fcr rows: 64x64 (CFL-disallowed) DC 273, V 1033, H 1009;
    // 32x32 (CFL-allowed) DC 845, SMOOTH 1362.
    assert_eq!(r.uv[0][0][0], 273);
    assert_eq!(r.uv[0][1][1] + r.angle[0][3], 1033);
    assert_eq!(r.uv[0][2][2] + r.angle[1][3], 1009);
    assert_eq!(r.uv[1][0][0], 845);
    assert_eq!(r.uv[1][9][9], 1362);
    // filter-intra at 32x32 (bsize_idx 9): flag-off 281 (DC flr
    // 828 - 547), flag-on + FILTER_DC mode = 1803 (FI flr 2350).
    assert_eq!(r.fi_flag[9][0], 281);
    assert_eq!(r.fi_flag[9][1] + r.fi_mode[0], 1803);
    // skip=0 at ctx 0: 26.
    assert_eq!(r.skip[0][0], 26);
    // tx_size bits: 64x64 ctx0 depth0/1 = 1280/1292; 32x32 ctx0
    // depth0 = 683 (q40 FLC nsk_txsz).
    assert_eq!(r.tx_size[3][0][0], 1280);
    assert_eq!(r.tx_size[3][0][1], 1292);
    assert_eq!(r.tx_size[2][0][0], 683);
}

/// FunnelCfg::for_preset(5) pins vs the instrumented M5DBG CFG
/// enc_mode=5 dump (docs/captures/m0m5_config_dlf.txt): intra_level 2
/// -> mode_end PAETH / ang 2; fi_max 0 (FILTER_DC only); nic 6 with
/// M6's pruning ths; txt 6/6 satd 15 rate 250; chroma_level 4
/// (ind-uv MDS3); SH edge filter.
#[test]
fn m5_cfg_matches_capture() {
    let c = FunnelCfg::for_preset(5);
    assert_eq!(c.mode_end, 12);
    assert_eq!(c.angular_level, 2);
    assert!(c.filter_intra && !c.prune_best_mode);
    assert_eq!(c.nic_num, (6, 6, 6));
    assert_eq!(
        (c.mds1_cand_base_th, c.mds1_rank_factor, c.mds2_cand_base_th),
        (1200, 3, 15)
    );
    assert_eq!((c.mds2_rel_dev_th, c.mds3_cand_base_th), (5, 15));
    assert_eq!((c.txt_group_lt16, c.txt_group_ge16), (6, 6));
    assert_eq!((c.txt_satd_th, c.txt_rate_th), (15, 250));
    assert!(c.real_coeff_ctx && c.txs_on && c.txt_on);
    assert!(c.ind_uv_mds3 && c.edge_filter && !c.dc_only_gate);
    assert_eq!(c.mds2_rank_factor, 1);
    // M6 keeps the original shape (regression pin for the shared tail).
    let m6 = FunnelCfg::for_preset(6);
    assert_eq!(m6.mode_end, 9);
    assert_eq!(m6.angular_level, 4);
    assert_eq!((m6.txt_group_lt16, m6.txt_group_ge16), (5, 4));
    assert_eq!((m6.txt_satd_th, m6.txt_rate_th), (10, 100));
    assert!(!m6.ind_uv_mds3 && !m6.edge_filter);
    assert_eq!(m6.mds2_rank_factor, 1);
}

/// FunnelCfg::for_preset(4) pins vs the instrumented M5DBG CFG
/// enc_mode=4 dump (docs/captures/m0m5_config_dlf.txt line 14):
/// intra_level 1 -> mode_end PAETH / angular_pred_level 1 (ALL 7
/// deltas); SH edge filter OFF (ang 1 not in {2,3}); nic case 5 —
/// scal 6, mds1 1200/rank 0, mds2 20/rank 0/rel-dev 0, mds3 15;
/// txt/txs/rdoq/chroma identical to M5.
#[test]
fn m4_cfg_matches_capture() {
    let c = FunnelCfg::for_preset(4);
    assert_eq!(c.mode_end, 12);
    assert_eq!(c.angular_level, 1);
    assert!(c.filter_intra && !c.prune_best_mode);
    assert_eq!(c.nic_num, (6, 6, 6));
    assert_eq!(
        (c.mds1_cand_base_th, c.mds1_rank_factor, c.mds2_cand_base_th),
        (1200, 0, 20)
    );
    assert_eq!((c.mds2_rank_factor, c.mds2_rel_dev_th), (0, 0));
    assert_eq!(c.mds3_cand_base_th, 15);
    assert_eq!((c.txt_group_lt16, c.txt_group_ge16), (6, 6));
    assert_eq!((c.txt_satd_th, c.txt_rate_th), (15, 250));
    assert!(c.real_coeff_ctx && c.txs_on && c.txt_on);
    assert!(c.ind_uv_mds3 && !c.edge_filter && !c.dc_only_gate);
}

/// M4 candidate enumeration (angular_pred_level 1): every directional
/// mode carries all 7 deltas in counter order -3..+3
/// (mode_decision.c:3259-3271 — the |1|/|2| skip only arms at
/// level >= 2), non-directionals one entry each, FILTER_DC last:
/// 13 modes + 8 x 6 extra deltas = 61 regular + 1 filter-intra.
#[test]
fn m4_candidate_set_shape() {
    let cfg = FunnelCfg::for_preset(4);
    let mut n = 0usize;
    let mut first_dir_deltas: Vec<i8> = Vec::new();
    for mode in 0..=cfg.mode_end {
        let directional = matches!(mode, 1..=8);
        if matches!(mode, 3..=8) && cfg.angular_level >= 4 {
            continue;
        }
        if directional && cfg.angular_level <= 2 {
            for d in -3i8..=3 {
                if cfg.angular_level >= 2 && matches!(d, -2 | -1 | 1 | 2) {
                    continue;
                }
                if mode == 1 {
                    first_dir_deltas.push(d);
                }
                n += 1;
            }
        } else {
            n += 1;
        }
    }
    assert_eq!(n, 61);
    assert_eq!(first_dir_deltas, alloc::vec![-3, -2, -1, 0, 1, 2, 3]);
}

/// The chroma tx type derivation confirmed by the WIN dumps
/// (ttuv 0/1/2/3 for DC/V/H/SMOOTH; DCT-only at >= 32) + the full
/// g_intra_mode_to_tx_type rows the M5 ind-uv modes reach.
#[test]
fn txb_geometry_matches_c_tables() {
    // Pinned against the instrumented tx_org/tx_blocks_per_depth/
    // tx_depth_to_tx_size dump (intra rows; docs/captures/nsq_m2m3
    // provenance): (w, h, depth) -> (txw, txh).
    const CASES: [(usize, usize, u8, usize, usize); 16] = [
        (64, 64, 1, 32, 32),
        (64, 64, 2, 16, 16),
        (32, 32, 2, 8, 8),
        (16, 16, 2, 4, 4),
        (64, 32, 0, 64, 32),
        (64, 32, 1, 32, 32),
        (64, 32, 2, 16, 16),
        (32, 64, 2, 16, 16),
        (64, 16, 1, 32, 16),
        (64, 16, 2, 16, 16),
        (16, 64, 2, 16, 16),
        (32, 8, 1, 16, 8),
        (32, 8, 2, 8, 8),
        (16, 8, 2, 4, 4),
        (4, 16, 1, 4, 8),
        (4, 16, 2, 4, 4),
    ];
    for &(w, h, d, tw, th) in &CASES {
        assert_eq!(txb_dims_at_depth(w, h, d), (tw, th), "{w}x{h} d{d}");
    }
}

#[test]
fn m2_m3_funnel_cfg_matches_capture() {
    // M5DBG CFG enc_mode=2/3 rows (docs/captures/m0m5_config_dlf.txt
    // lines 12-13): txt satd 20, groups 6/6, rate 250; txs 2/2 with
    // d1/d2 offsets 0; M2 nic case 3 (scal 12, mds1 1200/rank 0,
    // mds2 30/rank 0/rel 0, mds3 25); M3 nic case 5 == M4.
    for p in [2i8, 3] {
        let c = FunnelCfg::for_preset(p);
        assert_eq!(c.txt_satd_th, 20, "p{p}");
        assert_eq!((c.txt_group_lt16, c.txt_group_ge16), (6, 6));
        assert_eq!(c.txt_rate_th, 250);
        assert_eq!((c.txs_max_sq, c.txs_max_nsq), (2, 2));
        assert_eq!((c.txt_d1_off, c.txt_d2_off), (0, 0));
        assert_eq!(c.mode_end, 12);
        assert_eq!(c.angular_level, 1);
        assert!(c.ind_uv_mds3);
        assert_eq!(c.mds1_rank_factor, 0);
        assert_eq!(c.mds2_rank_factor, 0);
        assert_eq!(c.mds2_rel_dev_th, 0);
    }
    let m2 = FunnelCfg::for_preset(2);
    assert_eq!(m2.nic_num, (12, 12, 12));
    assert_eq!(m2.mds2_cand_base_th, 30);
    assert_eq!(m2.mds3_cand_base_th, 25);
    let m3 = FunnelCfg::for_preset(3);
    assert_eq!(m3.nic_num, (6, 6, 6));
    assert_eq!(m3.mds2_cand_base_th, 20);
    assert_eq!(m3.mds3_cand_base_th, 15);
    // M4 (txs level 3) unchanged by the M2/M3 additions.
    let m4 = FunnelCfg::for_preset(4);
    assert_eq!((m4.txs_max_sq, m4.txs_max_nsq), (1, 0));
    assert_eq!((m4.txt_d1_off, m4.txt_d2_off), (3, 3));
    assert_eq!(m4.txt_satd_th, 15);
}

#[test]
fn uv_tx_type_matches_c() {
    // SMOOTH_V -> ADST_DCT, SMOOTH_H -> DCT_ADST, PAETH -> ADST_ADST,
    // D45 -> DCT_DCT, D135 -> ADST_ADST (mode_decision.c:2991 table).
    assert_eq!(uv_tx_type(10, 16, 16), 1);
    assert_eq!(uv_tx_type(11, 16, 16), 2);
    assert_eq!(uv_tx_type(12, 16, 16), 3);
    assert_eq!(uv_tx_type(3, 16, 16), 0);
    assert_eq!(uv_tx_type(4, 16, 16), 3);
}

#[test]
fn uv_tx_type_m6_subset_matches_c() {
    assert_eq!(uv_tx_type(0, 16, 16), 0);
    assert_eq!(uv_tx_type(1, 16, 16), 1);
    assert_eq!(uv_tx_type(2, 16, 16), 2);
    assert_eq!(uv_tx_type(9, 16, 16), 3);
    assert_eq!(uv_tx_type(2, 32, 32), 0); // 64x64 luma -> DCT only
}

/// A minimal mainline (non-fork) [`FunnelFrame`] for the TX-unit tests:
/// every fork knob off, so `tx_unit`'s spatial arm is the plain SSE << 4
/// that C's `svt_spatial_full_distortion_kernel_facade` produces at
/// `tx_bias == 0 && ac_bias == 0`.
fn test_frame(base_qindex: u8, frame_w_px: usize, frame_h_px: usize) -> FunnelFrame {
    FunnelFrame {
        native_preset: 0,
        reference: crate::reference::SvtReference::Mainline431,
        // Key-frame fixture: no inter search reads this.
        inter_fast_lambda: 0,
        // Default-tune fixture: no SSIM/IQ/MS_SSIM rdmult runs.
        ssim_rdmult: None,
        // Still fixture: `blk_lambda_tuning` is a TPL-gated inter arm.
        tpl_rdmult: None,
        sb_mi_size: 16,
        lambda: 100_000,
        // Key-frame fixture: the MDS3 hbd_md=2 bump is an inter-frame arm.
        lambda10: 0,
        // These fixtures are the still/allintra funnel, i.e. an I-slice.
        non_i_slice: false,
        // A key frame is temporal layer 0 and never the highest layer
        // (`pd_process.c:5560`); with `non_i_slice: false` this is NIC
        // picture type 0 either way.
        is_highest_layer: false,
        cli_qp: 32,
        static_config_qp: 32,
        rdoq_level: 0,
        rdoq: crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED,
        // These fixtures exercise the still/allintra funnel.
        rdoq_allintra_rd_mult: true,
        base_qindex,
        delta_q_present: false,
        fh_qindex: [base_qindex, base_qindex, base_qindex],
        fh_qindex_dc: [base_qindex, base_qindex, base_qindex],
        bit_depth: 8,
        pic_hbd_md: 0,
        qindex_u: base_qindex,
        qindex_v: base_qindex,
        qindex_u_dc: base_qindex,
        qindex_v_dc: base_qindex,
        ac_bias_eff: 0.0,
        sharpness: 0,
        sharp_tx_active: false,
        noise_norm_strength: 0,
        qm_levels: [15, 15, 15],
        qmpsnr: false,
        allintra: true,
        mds0_ssd: false,
        tune_ssim: false,
        tune_ssim_threshold: 1.03,
        tx_bias: 0,
        dv_tables: None,
        frame_h_px,
        frame_w_px,
        chroma_ss: 1,
        coded_lossless: false,
        // Allintra M6: `frm_hdr->tx_mode` is always SELECT on that arm.
        tx_mode_select: true,
        cfg: FunnelCfg::for_preset(6),
        #[cfg(all(test, feature = "fallible-alloc"))]
        test_fail_multi_uv_alloc: None,
    }
}

/// Task #95 (b)+(c) — the CROPPED-TX RD distortion, differentially pinned
/// to the REAL exported C kernel.
///
/// C computes a boundary TX block's SPATIAL distortion only over the part
/// inside the ALIGNED frame: `cropped_tx_width`/`cropped_tx_height`
/// (product_coding_loop.c:4664-4665, re-derived identically in
/// `perform_dct_dct_tx` at :5752-5754) and `cropped_tx_width_uv`/`_height_uv`
/// (full_loop.c:2228-2232), which it then passes straight into
/// `svt_spatial_full_distortion_kernel_facade` (:4818/:4846, :5781/:5809,
/// full_loop.c:2376/:2405) — the FULL tx stride, the CROPPED area.
///
/// That facade IS exported and is what `cref::spatial_facade` drives, so
/// this is the strongest evidence tier: the port's `tx_unit` distortion is
/// compared against the real C kernel invoked with the C-derived cropped
/// dims, on a straddling geometry taken from a real partial-superblock
/// frame (aligned 96x80: an SB(1,0) 16x32 txb at (32,64) hangs 16 rows
/// past the bottom; an SB(0,1) 32x16 txb at (64,32) hangs 8 columns past
/// the right — cf. `edge_flags_match_c_rule_on_the_96x80_milestone`).
///
/// ANTI-VACUITY is asserted in the test itself: the same C kernel over the
/// FULL tx dims must give a DIFFERENT number, which is exactly what the
/// port produced before the crop was wired.
/// The crop reaches THREE consumers in `tx_unit`'s spatial arm: the plain
/// SSE, `tx_bias::facade_bias`, and `ac_bias::psy_full_dist`. The
/// differential above runs at `tx_bias == 0 && ac_bias_eff == 0.0` —
/// exactly the configuration where the latter two are no-ops — so it
/// covered one of the three. Flagged by the adversarial pass.
///
/// This drives the psy consumer against the REAL exported C kernel
/// (`svt_cref::psy_distortion` -> `get_svt_psy_full_dist`'s inner
/// distortion, which C calls with `cropped_tx_width/height` and the FULL
/// recon stride at product_coding_loop.c:4834/:4862 and :5803/:5831).
///
/// ANTI-VACUITY: asserts the cropped and FULL-dims results differ, so a
/// regression that passed full dims to the psy call would fail here.
#[test]
fn cropped_psy_distortion_matches_c_on_a_straddling_txb() {
    use crate::frame_geom::{FrameDims, cropped_tx_dims};
    let dims = FrameDims::new(96, 80);
    let stride = 128usize;
    let mut src = alloc::vec![0u8; stride * stride];
    let mut s: u32 = 0x9e37_79b9;
    for px in src.iter_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *px = (s >> 20) as u8;
    }
    // Bottom straddle: a 16x32 txb at (32,64) keeps 80-64 = 16 of 32 rows.
    let (tx_x, tx_y, w, h) = (32usize, 64usize, 16usize, 32usize);
    let (crop_w, crop_h) = cropped_tx_dims(&dims, tx_x, tx_y, w, h);
    assert_eq!((crop_w, crop_h), (16, 16), "the txb must actually straddle");

    let src_off = tx_y * stride + tx_x;
    let mut recon = alloc::vec![0u8; w * h];
    for (i, r) in recon.iter_mut().enumerate() {
        *r = src[src_off + (i / w) * stride + (i % w)].wrapping_add(23);
    }

    // C: cropped area, FULL recon stride.
    let c_cropped = svtav1_cref::psy_distortion(
        &src[src_off..],
        stride as u32,
        &recon,
        w as u32,
        crop_w as u32,
        crop_h as u32,
    );
    let c_full = svtav1_cref::psy_distortion(
        &src[src_off..],
        stride as u32,
        &recon,
        w as u32,
        w as u32,
        h as u32,
    );
    assert_ne!(
        c_cropped, c_full,
        "ANTI-VACUITY: cropped and full psy distortion must differ on a \
         straddling txb, else this test cannot detect the wrong dims"
    );

    let port = svtav1_dsp::ac_bias::psy_full_dist(
        &src, src_off, stride, &recon, 0, w, crop_w, crop_h, 1.0,
    );
    // psy_full_dist folds C's `llrint(psy * ac_bias)`; at ac_bias 1.0 that
    // is the kernel value itself.
    assert_eq!(
        port, c_cropped,
        "port psy_full_dist at the cropped dims must equal the real C kernel"
    );
}

#[test]
fn cropped_tx_distortion_matches_c_spatial_facade() {
    if !svtav1_cref::fork_api_oracle_is_available() {
        return;
    }
    use crate::frame_geom::{FrameDims, cropped_tx_dims, cropped_tx_dims_uv};
    // Aligned 96x80 partial-SB frame (the #95 milestone geometry).
    let dims = FrameDims::new(96, 80);
    assert_eq!((dims.aligned_w, dims.aligned_h), (96, 80));
    let frame = test_frame(120, dims.aligned_w, dims.aligned_h);
    let fc = FrameContext::new_default();
    let cfc = cc::CoeffFc::default_for_qindex(frame.base_qindex);
    let rates = build_md_rates(&fc, &cfc);
    let qt = crate::quant::build_quant_table(frame.base_qindex);

    // Source plane at the SB extent (128x128) — a partial SB's straddling
    // rows/cols live in the edge-replicated pad, exactly as the encoder
    // lays it out (`frame_geom::pad_input_plane`).
    let stride = 128usize;
    let mut src = alloc::vec![0u8; stride * stride];
    let mut s: u32 = 0x2545_f491;
    for px in src.iter_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *px = (s >> 20) as u8;
    }

    // (tx origin x, y, tx w, h, plane_type) — a bottom straddle, a right
    // straddle, and a fully-interior control.
    let cases: [(usize, usize, usize, usize, usize); 3] = [
        (32, 64, 16, 32, 0), // bottom: 80 - 64 = 16 of 32 rows in frame
        (64, 32, 32, 16, 0), // right:  96 - 64 = 32 -> full; use 40 below
        (16, 16, 16, 16, 0), // interior control (crop == full)
    ];
    let mut saw_crop = false;
    for &(tx_x, tx_y, w, h, plane_type) in &cases {
        let crop = cropped_tx_dims(&dims, tx_x, tx_y, w, h);
        let src_off = tx_y * stride + tx_x;
        // A prediction that is NOT the source, so the SSE is non-trivial
        // and the cropped and uncropped sums genuinely differ.
        let mut pred = alloc::vec![0u8; w * h];
        for (i, p) in pred.iter_mut().enumerate() {
            *p = src[src_off + (i / w) * stride + (i % w)].wrapping_add(17);
        }
        let out = tx_unit(
            &src,
            stride,
            src_off,
            &pred,
            w,
            0,
            w,
            h,
            cc::DCT_DCT,
            plane_type,
            0,
            0,
            0,
            &qt,
            &frame,
            &rates,
            crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED,
            true, /* spatial_dist */
            crop,
            true,
            RateMode::Exact,
        );
        // The REAL C facade, cropped area + full recon stride — the exact
        // call C makes at product_coding_loop.c:4839-4853.
        let c_cropped = svtav1_cref::spatial_facade(
            &src[src_off..],
            stride as u32,
            &out.recon,
            w as u32,
            crop.0 as u32,
            crop.1 as u32,
            0,     // DC_PRED
            0,     // UV_DC_PRED
            false, // is_chroma
            false, // is_interintra
            0,     // comp_type
            0,     // temporal_layer_index (still = layer 0)
            0.0,   // ac_bias off
            0,     // tx_bias off (mainline)
        );
        assert_eq!(
            out.dist,
            c_cropped << 4,
            "cropped spatial dist mismatch at tx ({tx_x},{tx_y}) {w}x{h}"
        );
        // ANTI-VACUITY: on a straddling txb the UNcropped kernel — what
        // the port computed before this wiring — must differ.
        let c_full = svtav1_cref::spatial_facade(
            &src[src_off..],
            stride as u32,
            &out.recon,
            w as u32,
            w as u32,
            h as u32,
            0,
            0,
            false,
            false,
            0,
            0,
            0.0,
            0,
        );
        if crop != (w, h) {
            saw_crop = true;
            assert_ne!(
                c_full, c_cropped,
                "straddling txb ({tx_x},{tx_y}) {w}x{h} must be crop-sensitive"
            );
            assert_ne!(
                out.dist,
                c_full << 4,
                "tx_unit must NOT price the out-of-frame part of ({tx_x},{tx_y}) {w}x{h}"
            );
        } else {
            assert_eq!(c_full, c_cropped, "interior control must be crop-inert");
        }
    }
    assert!(saw_crop, "no straddling case exercised — test is vacuous");

    // ---- CHROMA (full_loop.c:2228-2232) ----
    // The chroma crop is taken in the CHROMA domain from the ROUND_UV
    // origin: `(aligned_w >> 1) - (ROUND_UV(luma_x) >> 1)`. Aligned 96x80
    // -> chroma 48x40; a 16x16 chroma txb at (32,32) hangs 8 rows past the
    // chroma bottom.
    let (ccx, ccy, cw, chh) = (32usize, 32usize, 16usize, 16usize);
    let uv_crop = cropped_tx_dims_uv(&dims, ccx, ccy, cw, chh);
    assert_eq!(uv_crop, (16, 8));
    let c_off = ccy * stride + ccx;
    let mut uv_pred = alloc::vec![0u8; cw * chh];
    for (i, p) in uv_pred.iter_mut().enumerate() {
        *p = src[c_off + (i / cw) * stride + (i % cw)].wrapping_sub(23);
    }
    let uv_out = tx_unit(
        &src,
        stride,
        c_off,
        &uv_pred,
        cw,
        0,
        cw,
        chh,
        cc::DCT_DCT,
        1,
        0,
        0,
        0,
        &qt,
        &frame,
        &rates,
        crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED,
        true,
        uv_crop,
        true,
        RateMode::Exact,
    );
    let uv_c_cropped = svtav1_cref::spatial_facade(
        &src[c_off..],
        stride as u32,
        &uv_out.recon,
        cw as u32,
        uv_crop.0 as u32,
        uv_crop.1 as u32,
        0,
        0,
        true, // is_chroma
        false,
        0,
        0,
        0.0,
        0,
    );
    assert_eq!(
        uv_out.dist,
        uv_c_cropped << 4,
        "chroma cropped dist mismatch"
    );
    let uv_c_full = svtav1_cref::spatial_facade(
        &src[c_off..],
        stride as u32,
        &uv_out.recon,
        cw as u32,
        cw as u32,
        chh as u32,
        0,
        0,
        true,
        false,
        0,
        0,
        0.0,
        0,
    );
    assert_ne!(
        uv_c_full, uv_c_cropped,
        "chroma case must be crop-sensitive"
    );
    assert_ne!(
        uv_out.dist,
        uv_c_full << 4,
        "chroma must not price out-of-frame rows"
    );
}

/// The cropped-TX bound itself, as hand-derived from the C expressions
/// (product_coding_loop.c:4664-4665 luma, full_loop.c:2228-2232 chroma).
/// Complements the differential above, which pins the CONSUMPTION.
#[test]
fn cropped_tx_dims_match_the_c_expressions() {
    use crate::frame_geom::{FrameDims, cropped_tx_dims, cropped_tx_dims_uv};
    let d = FrameDims::new(96, 80);
    // Interior: no crop.
    assert_eq!(cropped_tx_dims(&d, 0, 0, 64, 64), (64, 64));
    assert_eq!(cropped_tx_dims(&d, 32, 32, 16, 16), (16, 16));
    // Bottom straddle: MIN(32, 80 - 64) = 16 rows.
    assert_eq!(cropped_tx_dims(&d, 32, 64, 16, 32), (16, 16));
    // Right straddle: MIN(32, 96 - 80) = 16 cols.
    assert_eq!(cropped_tx_dims(&d, 80, 0, 32, 32), (16, 32));
    // Both.
    assert_eq!(cropped_tx_dims(&d, 80, 64, 32, 32), (16, 16));
    // Chroma: bound is (aligned >> 1) - chroma_origin, chroma dims 48x40.
    assert_eq!(cropped_tx_dims_uv(&d, 0, 0, 32, 32), (32, 32));
    assert_eq!(cropped_tx_dims_uv(&d, 32, 32, 16, 16), (16, 8));
    assert_eq!(cropped_tx_dims_uv(&d, 40, 32, 8, 8), (8, 8));
    assert_eq!(cropped_tx_dims_uv(&d, 32, 24, 16, 16), (16, 16));
    // 64-aligned frame: BOTH crops are the identity at every geometry —
    // the byte-neutrality guarantee for every full-SB gate cell.
    let full = FrameDims::new(128, 128);
    for &(x, y, w, h) in &[
        (0usize, 0usize, 64usize, 64usize),
        (64, 64, 64, 64),
        (96, 112, 32, 16),
    ] {
        assert_eq!(cropped_tx_dims(&full, x, y, w, h), (w, h));
    }
    for &(x, y, w, h) in &[(0usize, 0usize, 32usize, 32usize), (32, 48, 32, 16)] {
        assert_eq!(cropped_tx_dims_uv(&full, x, y, w, h), (w, h));
    }
}

/// Issue #16 — SHIPPED-C QUIRK, CDF-UPDATE half. C's encode pass evolves
/// the MD-side per-SB context (`ec_ctx_array[sb]`) through
/// `svt_av1_cost_coeffs_txb` at `allow_update_cdf = 1`, whose
/// `is_inter = is_inter_mode(mode)` (rd_cost.c) ignores `use_intrabc`. An
/// IntraBC luma txb therefore adapts `intra_ext_tx_cdf[..][DC_PRED]` with
/// the INTRA set's symbol there, while the bitstream writer
/// (`av1_write_tx_type`, `use_intrabc || is_inter_mode`) codes and adapts
/// the inter row. The chain simulation must reproduce the MD-side arm or
/// the per-SB rate tables it rebuilds price DCT_DCT on the DC row (and, via
/// the `cost_dir` remap, every IntraBC candidate) differently from C —
/// measured on `terminal` 188x256 p2 q55 mi=(50,42) as 3 of 57 MDS1 costs
/// cheaper by exactly 103 rate units (0.20 bits) with the same `ydist`.
#[test]
fn md_side_ibc_tx_type_update_adapts_the_intra_dc_row_like_c() {
    use crate::entropy::writer::AomWriter;
    let base = cc::CoeffFc::default_for_qindex(60);
    let tx = cc::TX_8X8;
    let sqr = cc::TXSIZE_SQR_MAP[tx];
    let intra_set = cc::ext_tx_set_type(tx, false, false);
    let intra_eset = cc::EXT_TX_SET_INDEX[0][intra_set] as usize;
    let dc_row = (intra_eset * 4 + sqr) * 13; // + DC_PRED = 0
    let inter_set = cc::ext_tx_set_type(tx, true, false);
    let inter_eset = cc::EXT_TX_SET_INDEX[1][inter_set] as usize;
    let inter_row = inter_eset * 4 + sqr;
    // One nonzero DC coefficient: eob = 1, so the tx type is coded.
    let mut coeffs = vec![0i32; 64];
    coeffs[0] = 3;
    let code_ibc = |md_side: bool| -> alloc::boxed::Box<cc::CoeffFc> {
        let mut fc = base.clone();
        fc.md_side_ibc_txt_update = md_side;
        let mut w = AomWriter::new(1024);
        cc::write_coeffs_txb_1d(
            &mut fc,
            &mut w,
            tx,
            cc::DCT_DCT,
            0,
            0,
            0,
            &coeffs,
            1,
            0,
            60,
            false,
            true, // is_inter: an IntraBC block
        );
        fc
    };
    let writer_side = code_ibc(false);
    let md_side = code_ibc(true);
    // Bitstream semantics: the inter row moved, the intra DC row did not.
    assert_ne!(
        writer_side.inter_ext_tx_cdf[inter_row], base.inter_ext_tx_cdf[inter_row],
        "writer: inter row must adapt"
    );
    assert_eq!(
        writer_side.intra_ext_tx_cdf[dc_row], base.intra_ext_tx_cdf[dc_row],
        "writer: intra DC row must not move"
    );
    // C's MD side: the intra DC row moved, the inter row did not.
    assert_ne!(
        md_side.intra_ext_tx_cdf[dc_row], base.intra_ext_tx_cdf[dc_row],
        "MD side: intra DC row must adapt (rd_cost.c:143 at is_inter = false)"
    );
    assert_eq!(
        md_side.inter_ext_tx_cdf[inter_row], base.inter_ext_tx_cdf[inter_row],
        "MD side: inter row must not move"
    );
    // And it is exactly the update an INTRA DC block coding DCT_DCT makes
    // (same row, same intra-set symbol, same nsymbs).
    let mut intra_ref = base.clone();
    let mut w = AomWriter::new(1024);
    cc::write_coeffs_txb_1d(
        &mut intra_ref,
        &mut w,
        tx,
        cc::DCT_DCT,
        0,
        0,
        0,
        &coeffs,
        1,
        0, // intra_dir = DC_PRED
        60,
        false,
        false,
    );
    assert_eq!(
        md_side.intra_ext_tx_cdf[dc_row], intra_ref.intra_ext_tx_cdf[dc_row],
        "MD side must equal an intra DC DCT_DCT update"
    );
    // 32x32: the intra set is DCT-only, so C's MD side updates NOTHING —
    // while the writer adapts the inter 2-type (DCT_IDTX) row.
    let mut coeffs32 = vec![0i32; 32 * 32];
    coeffs32[0] = 3;
    let mut md32 = base.clone();
    md32.md_side_ibc_txt_update = true;
    let mut w = AomWriter::new(4096);
    cc::write_coeffs_txb_1d(
        &mut md32,
        &mut w,
        cc::TX_32X32,
        cc::DCT_DCT,
        0,
        0,
        0,
        &coeffs32,
        1,
        0,
        60,
        false,
        true,
    );
    assert_eq!(
        md32.intra_ext_tx_cdf, base.intra_ext_tx_cdf,
        "32x32 MD side: no intra update"
    );
    assert_eq!(
        md32.inter_ext_tx_cdf, base.inter_ext_tx_cdf,
        "32x32 MD side: no inter update"
    );
}

/// The `TX_SIZE_FROM_C` table must agree with the 19-arm `match` it replaced on
/// EVERY power-of-two pair in 4..=64, and reject exactly the same six shapes.
#[test]
fn rs_tx_size_table_matches_the_match_form() {
    use super::tx_pipeline::{rs_tx_size, rs_tx_size_match};
    let dims = [4usize, 8, 16, 32, 64];
    let mut accepted = 0;
    for &w in &dims {
        for &h in &dims {
            match rs_tx_size_match(w, h) {
                Some(want) => {
                    assert_eq!(rs_tx_size(w, h), want, "tx {w}x{h}");
                    accepted += 1;
                }
                None => assert!(
                    std::panic::catch_unwind(|| rs_tx_size(w, h)).is_err(),
                    "tx {w}x{h} must be rejected"
                ),
            }
        }
    }
    assert_eq!(accepted, 19, "the table must accept exactly 19 shapes");
}

/// `chroma_var_arm_fires_hbd` must reproduce `vf_hbd_10`
/// (`svt_aom_highbd_10_variance`, svt_psnr.c:146) exactly — including its
/// pre-combination accumulator downscaling, which puts the result at ~u8
/// scale (~1/16 of the naive `Σd² - (Σd)²/n` on the u16 samples). That
/// scale is the whole point of the bug this test witnesses: computing the
/// raw u16 variance instead fires the CfL gate ~16x too often (measured:
/// partial-chroma p1q10's (36,28) 8x8 leaf, port bv_cr ~170 vs C's 10 —
/// strict `>` against `cplx_th=10` flips the CfL admission and the coded
/// UV mode). This test compares the port's fire decision against the REAL
/// C kernel through `svtav1_cref::chroma_variance10`, plus one fixed
/// boundary vector where the scaled block_var sits exactly at the
/// threshold (C's comparison is strict `>`).
#[test]
fn chroma_var_arm_hbd_matches_vf_hbd_10_against_c() {
    let mut seed = 0x5eed_5eedu64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed & 1023) as u16
    };
    let flat512 = [512u16; 32];
    let mut scaled_differs_from_raw = 0u32;
    for &(w, h) in &[
        (4usize, 4usize),
        (8, 8),
        (16, 16),
        (8, 16),
        (16, 8),
        (32, 32),
    ] {
        let n = w * h;
        let log2n = n.trailing_zeros();
        for _ in 0..60 {
            let u: Vec<u16> = (0..n).map(|_| next()).collect();
            let v: Vec<u16> = (0..n).map(|_| next()).collect();
            // C: var = vf_hbd_10(src, eb_av1_var_offs_hbd) — src first
            // (signed accumulator rounding is asymmetric), flat-512 ref.
            let c_var_u = svtav1_cref::chroma_variance10(&u, w, &flat512, 0, w, h);
            let c_var_v = svtav1_cref::chroma_variance10(&v, w, &flat512, 0, w, h);
            for th in [0u32, 1, 10, 40, 100] {
                let expect = (c_var_u + (1 << (log2n - 1))) >> log2n > th
                    || (c_var_v + (1 << (log2n - 1))) >> log2n > th;
                assert_eq!(
                    chroma_var_arm_fires_hbd(&u, &v, w, h, th, 10),
                    expect,
                    "{w}x{h} th={th} c_var=({c_var_u},{c_var_v})"
                );
            }
            // Witness that the C scale diverges from the naive u16
            // variance at least sometimes — a port that computed the raw
            // variance would fail the comparison above, but this count
            // also pins the ~16x downscale as load-bearing.
            let raw_var = |src: &[u16]| -> i64 {
                let mut sum: i64 = 0;
                let mut sse: i64 = 0;
                for &px in src {
                    let d = i64::from(px) - 512;
                    sum += d;
                    sse += d * d;
                }
                sse - (sum * sum) / (n as i64)
            };
            if raw_var(&u) as u32 != c_var_u {
                scaled_differs_from_raw += 1;
            }
        }
    }
    assert!(
        scaled_differs_from_raw > 100,
        "sweep must actually exercise the hbd downscale ({scaled_differs_from_raw})"
    );

    // Fixed boundary vector: a low-variance 8x8 whose scaled block_var
    // lands at/below the threshold while its raw u16 variance is ~16x
    // higher — the exact razor edge that decided partial-chroma p1q10's
    // (36,28) leaf in C's favor.
    let mut u = [512u16; 64];
    let mut v = [512u16; 64];
    // Symmetric +-dither around 512 so sum stays ~0. u: raw sse = 64*16
    // = 1024 -> naive raw var = 1024, but C's scaled var:
    // sse=RPT(1024,4)=64, var=64, block_var=RPT(64,6)=1.
    for (i, px) in u.iter_mut().enumerate() {
        *px = if i % 2 == 0 { 516 } else { 508 };
    }
    for (i, px) in v.iter_mut().enumerate() {
        *px = if i % 2 == 0 { 520 } else { 504 };
    }
    let c_var_u = svtav1_cref::chroma_variance10(&u, 8, &flat512, 0, 8, 8);
    let c_var_v = svtav1_cref::chroma_variance10(&v, 8, &flat512, 0, 8, 8);
    // raw u16 vars are 16 and 64 — both >> a th of 10 scaled sense; C's
    // scaled block vars are RPT(64,6)=1 and RPT(256,6)=4 — no fire.
    assert_eq!(c_var_u, 64);
    assert_eq!(c_var_v, 256);
    assert!(!chroma_var_arm_fires_hbd(&u, &v, 8, 8, 10, 10));
    // And one that does fire at the same threshold.
    for (i, px) in v.iter_mut().enumerate() {
        *px = if i % 2 == 0 { 700 } else { 324 };
    }
    assert!(chroma_var_arm_fires_hbd(&u, &v, 8, 8, 10, 10));
}

#[test]
fn mds3_hbd_requires_zero_pic_hbd_md_when_bypass_armed() {
    let mut frame = test_frame(120, 64, 64);
    frame.bit_depth = 10;
    frame.reference = crate::reference::SvtReference::Ratchet;
    frame.cfg = FunnelCfg::for_preset(10);
    assert!(frame.cfg.bypass_encdec);

    let rates = build_md_rates(
        &crate::entropy::context::FrameContext::new_default(),
        &crate::entropy::coeff_c::CoeffFc::default_for_qindex(120),
    );
    let mut ectx = crate::pipeline::EntropyCtx::new(
        16,
        16,
        false,
        true,
        false,
        10,
        svtav1_types::chroma::ChromaFormat::Yuv420,
    );
    let mut y_rec10 = vec![512u16; 64 * 64];
    let mut u_rec = vec![128u8; 32 * 32];
    let mut v_rec = vec![128u8; 32 * 32];
    let u_src = vec![128u8; 32 * 32];
    let v_src = vec![128u8; 32 * 32];
    let stop = almost_enough::Unstoppable;

    let mut fx = FunnelCtx {
        u_src: &u_src,
        v_src: &v_src,
        src10: None,
        u_recon: &mut u_rec,
        v_recon: &mut v_rec,
        c_stride: 32,
        ectx: &mut ectx,
        rates: &rates,
        frame: &frame,
        y_recon10: Some(&mut y_rec10),
        u_recon10: None,
        v_recon10: None,
        full_rd10: false,
        ibc: None,
        ibc_mvp: None,
        ibc_gate: IbcGateInput::default(),
        inter: None,
        inter_sq_me: None,
        lpd1: None,
        ii_preds: None,
        frame_ssim: None,
        stop: &stop,
        cancelled: false,
    };

    assert!(
        fx.mds3_hbd(),
        "pic_hbd_md=0 under bypass_encdec enables MDS3 bump"
    );
    let mut frame2 = frame.clone();
    frame2.pic_hbd_md = 2;
    fx.frame = &frame2;
    assert!(
        !fx.mds3_hbd(),
        "nonzero pic_hbd_md must never suppress 10-bit MDS0 via mds3_hbd"
    );
}

#[test]
fn qmpsnr_idtx_and_1d_stay_in_unweighted_freq_domain_u8_and_hbd() {
    let mut frame = test_frame(120, 64, 64);
    frame.reference = crate::reference::SvtReference::Ratchet;
    frame.qmpsnr = true;
    frame.allintra = true;
    frame.qm_levels = [6, 8, 8];
    frame.ac_bias_eff = 0.5;

    let mut qt = crate::quant::build_quant_table_sharp(120, 0);
    qt.qm_level = 6;
    qt.qmpsnr = true;
    qt.allintra = true;

    let mut qt10 = crate::quant::build_quant_table_bd_sharp(120, 10, 0);
    qt10.qm_level = 6;
    qt10.qmpsnr = true;
    qt10.allintra = true;

    let rates = build_md_rates(
        &crate::entropy::context::FrameContext::new_default(),
        &crate::entropy::coeff_c::CoeffFc::default_for_qindex(120),
    );
    let rdoq = crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED;

    let (w, h) = (8usize, 8usize);
    let mut src8 = vec![0u8; w * h];
    let mut pred8 = vec![0u8; w * h];
    let mut src10 = vec![0u16; w * h];
    let mut pred10 = vec![0u16; w * h];
    for r in 0..h {
        for c in 0..w {
            let s = ((r * 19 + c * 11 + 20) & 0xff) as u8;
            let p = ((r * 3 + c * 5 + 10) & 0xff) as u8;
            src8[r * w + c] = s;
            pred8[r * w + c] = p;
            src10[r * w + c] = u16::from(s) << 2;
            pred10[r * w + c] = u16::from(p) << 2;
        }
    }

    // Compare QM-PSNR enabled vs disabled on IDTX (9), V_DCT (10), H_DCT (11):
    // N4 pruning and skip_tx must be suppressed by use_qmpsnr regardless of tx_type,
    // and spatial_dist=true must route to unweighted freq distortion (+ PSY) rather
    // than pixel-space spatial SSE.
    let mut frame_no_qmpsnr = frame.clone();
    frame_no_qmpsnr.qmpsnr = false;
    let mut qt_no_qmpsnr = qt;
    qt_no_qmpsnr.qmpsnr = false;
    let mut qt10_no_qmpsnr = qt10;
    qt10_no_qmpsnr.qmpsnr = false;

    for &tx_type in &[9usize, 10, 11] {
        // Use a boundary-straddling crop (6, 8) so frequency-domain dist (full 8x8)
        // is strictly distinct from spatial-domain SSE (cropped 6x8) even for
        // orthogonal IDTX.
        let crop = (6usize, h);
        // u8: with gate.skip_tx + gate.n4 + spatial_dist = true
        let mut out_q = tx_pipeline::TxOutBufs::default();
        let meta_q = tx_pipeline::tx_unit_screened_into(
            &src8,
            w,
            0,
            &pred8,
            w,
            0,
            w,
            h,
            tx_type,
            0,
            0,
            0,
            0,
            &qt,
            &frame,
            &rates,
            rdoq,
            true,
            crop,
            true,
            RateMode::Exact,
            None,
            None,
            TxGate {
                skip_tx: true,
                n4: true,
                ..TxGate::default()
            },
            &mut out_q,
        )
        .expect("tx_unit allocation")
        .expect("u8 committed");
        assert!(
            meta_q.eob > 0,
            "skip_tx must be suppressed under IDTX/1D QM-PSNR (txt={tx_type})"
        );

        let mut out_freq = tx_pipeline::TxOutBufs::default();
        let meta_freq = tx_pipeline::tx_unit_screened_into(
            &src8,
            w,
            0,
            &pred8,
            w,
            0,
            w,
            h,
            tx_type,
            0,
            0,
            0,
            0,
            &qt_no_qmpsnr,
            &frame_no_qmpsnr,
            &rates,
            rdoq,
            false, // pure freq distortion without QM-PSNR
            crop,
            true,
            RateMode::Exact,
            None,
            None,
            TxGate::default(),
            &mut out_freq,
        )
        .expect("tx_unit allocation")
        .expect("u8 freq committed");
        // Quantized levels agree because n4 and skip_tx are both suppressed under qmpsnr.
        assert_eq!(
            out_q.qcoeff[..meta_q.q_len],
            out_freq.qcoeff[..meta_freq.q_len]
        );

        let expected_psy_res = svtav1_dsp::ac_bias::psy_full_dist(
            &src8,
            0,
            w,
            &out_q.recon,
            0,
            w,
            crop.0,
            crop.1,
            frame.ac_bias_eff,
        ) << 4;
        let expected_psy_pred = svtav1_dsp::ac_bias::psy_full_dist(
            &src8,
            0,
            w,
            &pred8,
            0,
            w,
            crop.0,
            crop.1,
            frame.ac_bias_eff,
        ) << 4;
        assert_eq!(
            meta_q.dist,
            meta_freq.dist + expected_psy_res,
            "u8 IDTX/1D (txt={tx_type}) must use unweighted coeff dist + PSY"
        );
        assert_eq!(meta_q.dist_pred, meta_freq.dist_pred + expected_psy_pred);

        let (spatial_d, spatial_dp) = tx_pipeline::spatial_dist_pair_u8(
            &src8,
            0,
            w,
            &pred8,
            0,
            w,
            &out_q.recon,
            w,
            crop.0,
            crop.1,
            0,
            &frame,
            false,
        );
        assert_ne!(
            meta_q.dist, spatial_d,
            "u8 IDTX/1D (txt={tx_type}) must not fall back to spatial SSE"
        );
        assert_ne!(meta_q.dist_pred, spatial_dp);

        // HBD twin
        let rd = tx_pipeline::TxRdArgs {
            spatial_dist: true,
            intra_dir: 0,
            coeff_rate_est_lvl: 1,
            tx_bias: 0,
            ac_bias_eff: frame.ac_bias_eff,
            crop,
        };
        let hbd_q = tx_pipeline::tx_unit_hbd_screened(
            false,
            &src10,
            w,
            0,
            &pred10,
            w,
            0,
            w,
            h,
            tx_type,
            0,
            0,
            0,
            &qt10,
            0,
            frame.lambda,
            0,
            false,
            true,
            false,
            &rates,
            false,
            10,
            qt10.qm_level,
            Some(&rd),
            None,
            TxGate {
                skip_tx: true,
                n4: true,
                ..TxGate::default()
            },
        )
        .expect("high-bit-depth transform allocation")
        .expect("hbd committed");
        assert!(hbd_q.eob > 0);

        let rd_freq = tx_pipeline::TxRdArgs {
            spatial_dist: false,
            ..rd
        };
        let hbd_freq = tx_pipeline::tx_unit_hbd_screened(
            false,
            &src10,
            w,
            0,
            &pred10,
            w,
            0,
            w,
            h,
            tx_type,
            0,
            0,
            0,
            &qt10_no_qmpsnr,
            0,
            frame.lambda,
            0,
            false,
            true,
            false,
            &rates,
            false,
            10,
            qt10.qm_level,
            Some(&rd_freq),
            None,
            TxGate::default(),
        )
        .expect("high-bit-depth transform allocation")
        .expect("hbd freq committed");
        assert_eq!(hbd_q.qcoeff, hbd_freq.qcoeff);

        let hbd_psy_res = svtav1_dsp::ac_bias::psy_full_dist_hbd(
            &src10,
            0,
            w,
            &hbd_q.recon,
            0,
            w,
            crop.0,
            crop.1,
            frame.ac_bias_eff,
        ) << 4;
        let hbd_psy_pred = svtav1_dsp::ac_bias::psy_full_dist_hbd(
            &src10,
            0,
            w,
            &pred10,
            0,
            w,
            crop.0,
            crop.1,
            frame.ac_bias_eff,
        ) << 4;
        assert_eq!(hbd_q.dist, hbd_freq.dist + hbd_psy_res);
        assert_eq!(hbd_q.dist_pred, hbd_freq.dist_pred + hbd_psy_pred);

        let (hbd_sp_d, _) = tx_pipeline::spatial_dist_pair_hbd(
            &src10,
            0,
            w,
            &pred10,
            0,
            w,
            &hbd_q.recon,
            w,
            crop.0,
            crop.1,
            0,
            0,
            frame.ac_bias_eff,
            false,
        );
        assert_ne!(hbd_q.dist, hbd_sp_d);
    }
}

#[test]
fn qmpsnr_video_txt_search_recomputes_spatial_winner_and_keeps_restrictions_u8_and_hbd() {
    let mut frame = test_frame(120, 128, 128);
    frame.reference = crate::reference::SvtReference::Ratchet;
    frame.qmpsnr = true;
    frame.allintra = false;
    frame.qm_levels = [6, 8, 8];
    frame.cfg = FunnelCfg::for_preset(5);
    assert!(frame.cfg.txt_on);

    let mut qt = crate::quant::build_quant_table_sharp(120, 0);
    qt.qm_level = 6;
    qt.qmpsnr = true;
    qt.allintra = false;

    let mut qt10 = crate::quant::build_quant_table_bd_sharp(120, 10, 0);
    qt10.qm_level = 6;
    qt10.qmpsnr = true;
    qt10.allintra = false;

    let rates = build_md_rates(
        &crate::entropy::context::FrameContext::new_default(),
        &crate::entropy::coeff_c::CoeffFc::default_for_qindex(120),
    );
    let rdoq = crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED;

    type VideoTxtCaseOut = (
        tx_pipeline::TxUnitOut,
        Option<tx_pipeline::TxUnitOutHbd>,
        usize,
        Vec<u8>,
        Vec<u8>,
        Vec<u16>,
        Vec<u16>,
    );
    let run_case = |w: usize,
                    h: usize,
                    small_res: bool,
                    force_dct: bool,
                    with_bd10: bool,
                    qidx_override: Option<u8>,
                    allintra_override: bool|
     -> VideoTxtCaseOut {
        let mut frame_c = frame.clone();
        frame_c.allintra = allintra_override;
        let qidx = qidx_override.unwrap_or(120);
        let mut qt_c = crate::quant::build_quant_table_sharp(qidx, 0);
        qt_c.qm_level = 6;
        qt_c.qmpsnr = true;
        qt_c.allintra = allintra_override;
        let mut qt10_c = crate::quant::build_quant_table_bd_sharp(qidx, 10, 0);
        qt10_c.qm_level = 6;
        qt10_c.qmpsnr = true;
        qt10_c.allintra = allintra_override;

        let mut src8 = vec![100u8; w * h];
        let pred8 = vec![100u8; w * h];
        let mut src10 = vec![400u16; w * h];
        let pred10 = vec![400u16; w * h];
        for r in 0..h {
            for c in 0..w {
                let delta = if small_res {
                    if (r + c) % 2 == 0 { 3 } else { -3 }
                } else {
                    (((r * 17 + c * 9) & 0x3f) as i32) - 32
                };
                src8[r * w + c] = (100 + delta).clamp(0, 255) as u8;
                src10[r * w + c] = (400 + (delta << 2)).clamp(0, 1023) as u16;
            }
        }
        let b = txt::Bd10Txb {
            src10: &src10,
            src10_stride: w,
            src10_off: 0,
            pred10: &pred10,
            qt: &qt10_c,
            lambda: frame_c.lambda,
            bd: 10,
        };
        let (out, out10, best_tx) = txt::txt_search(
            &src8,
            w,
            0,
            &pred8,
            w,
            h,
            (w, h),
            0,
            0,
            0,
            0,
            &qt_c,
            &frame_c,
            &rates,
            rdoq,
            frame_c.lambda,
            with_bd10.then_some(&b),
            None,
            RateMode::Exact,
            txt::TxtGate {
                force_dct,
                skip_tx: false,
                n4: false,
            },
        );
        (out, out10, best_tx, src8, pred8, src10, pred10)
    };

    // Case 1: nonzero video winner on 8x8 (!only_dct) -> spatial winner recomputation.
    let (out8, _, winner8, src8, pred8, _, _) = run_case(8, 8, false, false, false, None, false);
    assert!(out8.eob > 0);
    let (exp_d8, exp_dp8) = tx_pipeline::spatial_dist_pair_u8(
        &src8,
        0,
        8,
        &pred8,
        0,
        8,
        &out8.recon,
        8,
        8,
        8,
        0,
        &frame,
        true,
    );
    assert_eq!((out8.dist, out8.dist_pred), (exp_d8, exp_dp8));
    // Trial itself in video QM-PSNR used weighted freq distortion (differs from spatial SSE).
    let mut trial_buf = tx_pipeline::TxOutBufs::default();
    let trial_meta = tx_pipeline::tx_unit_screened_into(
        &src8,
        8,
        0,
        &pred8,
        8,
        0,
        8,
        8,
        winner8,
        0,
        0,
        0,
        0,
        &qt,
        &frame,
        &rates,
        rdoq,
        true,
        (8, 8),
        true,
        RateMode::Exact,
        None,
        None,
        TxGate {
            tx_search: true,
            ..TxGate::default()
        },
        &mut trial_buf,
    )
    .unwrap()
    .unwrap();
    assert_ne!(trial_meta.dist, out8.dist);

    let (_, out10, winner10, _, _, src10, pred10) = run_case(8, 8, false, false, true, None, false);
    let o10 = out10.unwrap();
    assert!(o10.eob > 0);
    let (exp_d10, exp_dp10) = tx_pipeline::spatial_dist_pair_hbd(
        &src10, 0, 8, &pred10, 0, 8, &o10.recon, 8, 8, 8, 0, 0, 0.0, true,
    );
    assert_eq!((o10.dist, o10.dist_pred), (exp_d10, exp_dp10));
    let trial10 = tx_pipeline::tx_unit_hbd_screened(
        false,
        &src10,
        8,
        0,
        &pred10,
        8,
        0,
        8,
        8,
        winner10,
        0,
        0,
        0,
        &qt10,
        0,
        frame.lambda,
        0,
        false,
        true,
        false,
        &rates,
        false,
        10,
        qt10.qm_level,
        Some(&tx_pipeline::TxRdArgs {
            spatial_dist: true,
            intra_dir: 0,
            coeff_rate_est_lvl: 1,
            tx_bias: 0,
            ac_bias_eff: 0.0,
            crop: (8, 8),
        }),
        None,
        TxGate {
            tx_search: true,
            ..TxGate::default()
        },
    )
    .expect("high-bit-depth transform allocation")
    .unwrap();
    assert_ne!(trial10.dist, o10.dist);

    // Case 2: non-vacuous zero-EOB DCT (nonzero sub-deadzone residual at q220) retains spatial costs (`> 0`)
    // and differs from the all-intra weighted freq distortion on the exact same input.
    let (out_z8, out_z10, _, src_z8, pred_z8, src_z10, pred_z10) =
        run_case(8, 8, true, false, true, Some(220), false);
    let (out_z8_ai, out_z10_ai, _, _, _, _, _) = run_case(8, 8, true, false, true, Some(220), true);
    assert_eq!(out_z8.eob, 0);
    let (exp_z8_d, exp_z8_dp) = tx_pipeline::spatial_dist_pair_u8(
        &src_z8,
        0,
        8,
        &pred_z8,
        0,
        8,
        &out_z8.recon,
        8,
        8,
        8,
        0,
        &frame,
        true,
    );
    assert!(exp_z8_d > 0);
    assert_eq!((out_z8.dist, out_z8.dist_pred), (exp_z8_d, exp_z8_dp));
    assert_ne!(out_z8.dist, out_z8_ai.dist);
    let oz10 = out_z10.unwrap();
    let oz10_ai = out_z10_ai.unwrap();
    assert_eq!(oz10.eob, 0);
    let (exp_z10_d, exp_z10_dp) = tx_pipeline::spatial_dist_pair_hbd(
        &src_z10,
        0,
        8,
        &pred_z10,
        0,
        8,
        &oz10.recon,
        8,
        8,
        8,
        0,
        0,
        0.0,
        true,
    );
    assert!(exp_z10_d > 0);
    assert_eq!((oz10.dist, oz10.dist_pred), (exp_z10_d, exp_z10_dp));
    assert_ne!(oz10.dist, oz10_ai.dist);

    // Case 3: DCT-only search (`force_dct = true`) keeps spatial costs inside trial too.
    let (out_dct8, out_dct10, _, src8d, pred8d, src10d, pred10d) =
        run_case(8, 8, false, true, true, None, false);
    let (exp_dct_d8, exp_dct_dp8) = tx_pipeline::spatial_dist_pair_u8(
        &src8d,
        0,
        8,
        &pred8d,
        0,
        8,
        &out_dct8.recon,
        8,
        8,
        8,
        0,
        &frame,
        true,
    );
    assert_eq!(
        (out_dct8.dist, out_dct8.dist_pred),
        (exp_dct_d8, exp_dct_dp8)
    );
    let o_dct10 = out_dct10.unwrap();
    let (exp_dct_d10, exp_dct_dp10) = tx_pipeline::spatial_dist_pair_hbd(
        &src10d,
        0,
        8,
        &pred10d,
        0,
        8,
        &o_dct10.recon,
        8,
        8,
        8,
        0,
        0,
        0.0,
        true,
    );
    assert_eq!(
        (o_dct10.dist, o_dct10.dist_pred),
        (exp_dct_d10, exp_dct_dp10)
    );

    // Case 4: 64x64 transform keeps spatial costs.
    let (out64, out64_10, _, src64, pred64, src64_10, pred64_10) =
        run_case(64, 64, false, false, true, None, false);
    let (exp64_d8, exp64_dp8) = tx_pipeline::spatial_dist_pair_u8(
        &src64,
        0,
        64,
        &pred64,
        0,
        64,
        &out64.recon,
        64,
        64,
        64,
        0,
        &frame,
        true,
    );
    assert_eq!((out64.dist, out64.dist_pred), (exp64_d8, exp64_dp8));
    let o64_10 = out64_10.unwrap();
    let (exp64_d10, exp64_dp10) = tx_pipeline::spatial_dist_pair_hbd(
        &src64_10,
        0,
        64,
        &pred64_10,
        0,
        64,
        &o64_10.recon,
        64,
        64,
        64,
        0,
        0,
        0.0,
        true,
    );
    assert_eq!((o64_10.dist, o64_10.dist_pred), (exp64_d10, exp64_dp10));
}

#[test]
fn qmpsnr_video_spatial_fallbacks_apply_pred_tx_bias_u8_and_hbd() {
    let mut frame = test_frame(120, 128, 128);
    frame.reference = crate::reference::SvtReference::Ratchet;
    frame.qmpsnr = true;
    frame.allintra = false;
    frame.qm_levels = [6, 8, 8];
    frame.tx_bias = 1;
    frame.ac_bias_eff = 0.0;
    frame.cfg = FunnelCfg::for_preset(5);

    let rates = build_md_rates(
        &crate::entropy::context::FrameContext::new_default(),
        &crate::entropy::coeff_c::CoeffFc::default_for_qindex(120),
    );
    let rdoq = crate::port_enc_mode_config::encdec::RdoqCtrls::DISABLED;

    let indep_biased_sse_u8 = |src: &[u8], cmp: &[u8], w: usize, h: usize| -> (u64, u64) {
        let raw: u64 = src
            .iter()
            .zip(cmp.iter())
            .map(|(&a, &b)| {
                let d = i64::from(a) - i64::from(b);
                (d * d) as u64
            })
            .sum();
        let biased = (crate::tx_bias::facade_bias(
            raw as i64,
            crate::tx_bias::BiasModeClass::IntraBlurry,
            true,
            w as u32,
            h as u32,
            0,
            0.0,
            1,
        ) as u64)
            << 4;
        (raw << 4, biased)
    };
    let indep_biased_sse_hbd = |src: &[u16], cmp: &[u16], w: usize, h: usize| -> (u64, u64) {
        let raw: u64 = src
            .iter()
            .zip(cmp.iter())
            .map(|(&a, &b)| {
                let d = i64::from(a) - i64::from(b);
                (d * d) as u64
            })
            .sum();
        let biased = (crate::tx_bias::facade_bias(
            raw as i64,
            crate::tx_bias::BiasModeClass::IntraBlurry,
            true,
            w as u32,
            h as u32,
            0,
            0.0,
            1,
        ) as u64)
            << 4;
        (raw << 4, biased)
    };

    // Case 1: zero-EOB DCT at qindex=220 with tx_bias=1.
    // 8x8 DC pred=100 vs alternating 103/97 (SSE=576); C bias: ((576*5/4)*17/16)=765 -> 12240.
    // HBD 400 vs 412/388 (SSE=9216); C bias: ((9216*5/4)*17/16)=12240 -> 195840.
    {
        let (w, h) = (8usize, 8usize);
        let mut src8 = vec![0u8; w * h];
        let pred8 = vec![100u8; w * h];
        let mut src10 = vec![0u16; w * h];
        let pred10 = vec![400u16; w * h];
        for r in 0..h {
            for c in 0..w {
                let delta = if (r + c) % 2 == 0 { 3i32 } else { -3i32 };
                src8[r * w + c] = (100 + delta) as u8;
                src10[r * w + c] = (400 + delta * 4) as u16;
            }
        }
        let mut qt = crate::quant::build_quant_table_sharp(220, 0);
        qt.qm_level = 6;
        qt.qmpsnr = true;
        qt.allintra = false;
        let mut qt10 = crate::quant::build_quant_table_bd_sharp(220, 10, 0);
        qt10.qm_level = 6;
        qt10.qmpsnr = true;
        qt10.allintra = false;
        let b = txt::Bd10Txb {
            src10: &src10,
            src10_stride: w,
            src10_off: 0,
            pred10: &pred10,
            qt: &qt10,
            lambda: frame.lambda,
            bd: 10,
        };
        let (out8, out10, _) = txt::txt_search(
            &src8,
            w,
            0,
            &pred8,
            w,
            h,
            (w, h),
            0,
            0,
            0,
            0,
            &qt,
            &frame,
            &rates,
            rdoq,
            frame.lambda,
            Some(&b),
            None,
            RateMode::Exact,
            txt::TxtGate {
                force_dct: false,
                skip_tx: false,
                n4: false,
            },
        );
        assert_eq!(out8.eob, 0);
        assert_eq!((out8.dist, out8.dist_pred), (12240, 12240));
        let (raw8, biased8) = indep_biased_sse_u8(&src8, &pred8, w, h);
        assert_eq!(raw8, 576 << 4);
        assert_eq!(biased8, 12240);

        let o10 = out10.unwrap();
        assert_eq!(o10.eob, 0);
        assert_eq!((o10.dist, o10.dist_pred), (195840, 195840));
        let (raw10, biased10) = indep_biased_sse_hbd(&src10, &pred10, w, h);
        assert_eq!(raw10, 9216 << 4);
        assert_eq!(biased10, 195840);
    }

    // Cases 2 & 3: DCT-only (8x8, force_dct=true) and 64x64 at qindex=120 with tx_bias=1.
    for &(w, h, force_dct) in &[(8usize, 8usize, true), (64usize, 64usize, false)] {
        let mut src8 = vec![100u8; w * h];
        let pred8 = vec![100u8; w * h];
        let mut src10 = vec![400u16; w * h];
        let pred10 = vec![400u16; w * h];
        for r in 0..h {
            for c in 0..w {
                let delta = (((r * 17 + c * 9) & 0x3f) as i32) - 32;
                src8[r * w + c] = (100 + delta).clamp(0, 255) as u8;
                src10[r * w + c] = (400 + (delta << 2)).clamp(0, 1023) as u16;
            }
        }
        let mut qt = crate::quant::build_quant_table_sharp(120, 0);
        qt.qm_level = 6;
        qt.qmpsnr = true;
        qt.allintra = false;
        let mut qt10 = crate::quant::build_quant_table_bd_sharp(120, 10, 0);
        qt10.qm_level = 6;
        qt10.qmpsnr = true;
        qt10.allintra = false;
        let b = txt::Bd10Txb {
            src10: &src10,
            src10_stride: w,
            src10_off: 0,
            pred10: &pred10,
            qt: &qt10,
            lambda: frame.lambda,
            bd: 10,
        };
        let (out8, out10, _) = txt::txt_search(
            &src8,
            w,
            0,
            &pred8,
            w,
            h,
            (w, h),
            0,
            0,
            0,
            0,
            &qt,
            &frame,
            &rates,
            rdoq,
            frame.lambda,
            Some(&b),
            None,
            RateMode::Exact,
            txt::TxtGate {
                force_dct,
                skip_tx: false,
                n4: false,
            },
        );
        let (_, exp_d8) = indep_biased_sse_u8(&src8, &out8.recon, w, h);
        let (raw_dp8, exp_dp8) = indep_biased_sse_u8(&src8, &pred8, w, h);
        assert_ne!(exp_dp8, raw_dp8);
        assert_eq!((out8.dist, out8.dist_pred), (exp_d8, exp_dp8));

        let o10 = out10.unwrap();
        let (_, exp_d10) = indep_biased_sse_hbd(&src10, &o10.recon, w, h);
        let (raw_dp10, exp_dp10) = indep_biased_sse_hbd(&src10, &pred10, w, h);
        assert_ne!(exp_dp10, raw_dp10);
        assert_eq!((o10.dist, o10.dist_pred), (exp_d10, exp_dp10));
    }
}
