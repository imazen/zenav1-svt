//! TIER 4 vectors for the `static` temporal-filtering helpers that no exported
//! C symbol reaches (`docs/WORKING-ON-THIS.md` §4: "hand-derived vectors traced
//! against the C source. The weakest tier. Use only when the C function is
//! `static` with no exported symbol, and say so.").
//!
//! Saying so, precisely. These three are `static` in
//! `Source/Lib/Codec/temporal_filtering.c` with no symbol in
//! `libSvtAv1Enc.a` (checked with `nm -g`, not inferred from a header), and
//! their only caller is `produce_temporally_filtered_pic`, which takes a
//! `PictureParentControlSet**` list plus `MotionEstimationContext_t` and
//! segment state — not something a facade shim can stand up:
//!
//! * `svt_av1_calculate_decay_factor`  (temporal_filtering.c:589)
//! * `calculate_tf_shift_factor`       (temporal_filtering.c:610)
//! * `derive_tf_32x32_block_split_flag`(temporal_filtering.c:152)
//! * `convert_64x64_info_to_32x32_info`(temporal_filtering.c:2509), MV half
//!
//! Everything else in `port_temporal_filtering` IS tier 1 — see
//! `c_parity_temporal_filtering.rs`. In particular `sqrt_fast`,
//! `calculate_squared_errors_sum` and `calculate_squared_errors_sum_highbd`
//! are also `static` but ARE reached at tier 1, through the exported
//! `svt_av1_apply_temporal_filter_planewise_medium_c` which computes every
//! distance term and window error through them.
//!
//! Every expected value below is annotated with the arithmetic it was traced
//! from, so a reader can check it against the C line rather than against this
//! file.

use svtav1_encoder::port_temporal_filtering as port;

/// `calculate_tf_shift_factor` (temporal_filtering.c:610) — TIER 4.
///
/// ```c
/// const uint64_t block_err = ctx->tf_64x64_block_error >> 12;
/// if (block_err < LOW_ERROR_THRESHOLD) return 14;      // 200
/// else if (block_err < MED_ERROR_THRESHOLD) return 13; // 2000
/// return 12;
/// ```
#[test]
fn tier4_calculate_tf_shift_factor_boundaries() {
    // block_err = err >> 12, so the boundaries in `err` are 200 << 12 and
    // 2000 << 12.
    assert_eq!(port::calculate_tf_shift_factor(0), 14);
    assert_eq!(port::calculate_tf_shift_factor(4095), 14); // >> 12 == 0
    assert_eq!(port::calculate_tf_shift_factor((200 << 12) - 1), 14); // 199
    assert_eq!(port::calculate_tf_shift_factor(200 << 12), 13); // 200
    assert_eq!(port::calculate_tf_shift_factor((2000 << 12) - 1), 13); // 1999
    assert_eq!(port::calculate_tf_shift_factor(2000 << 12), 12); // 2000
    assert_eq!(port::calculate_tf_shift_factor(u64::MAX), 12);
}

/// `svt_av1_calculate_decay_factor` (`temporal_filtering.c:601`) — TIER 4
/// (backed at tier 1 via `svt_aom_tf_n_decay_fp10`).
///
/// ```c
/// tf_decay_factor_fp16[Y] = (uint32_t)((((int64_t)n * (int64_t)n) * q_decay_fp8) >> shift_factor);
/// if (tf_chroma) {
///   n = svt_aom_tf_n_decay_fp10(decay_control_cu, noise[U]);
///   tf_decay_factor_fp16[U] = ... same shape ...
///   n = svt_aom_tf_n_decay_fp10(decay_control_cv, noise[V]);
///   tf_decay_factor_fp16[V] = ...
/// }
/// ```
#[test]
fn tier4_calculate_decay_factor_traced() {
    // Y only: n = 1000, q = 256, shift = 12.
    //   (1000 * 1000 * 256) >> 12 = 256_000_000 >> 12 = 62_500
    let mut dec = [0u32; 3];
    let mut n = 1000i32;
    let noise = [0i32, 0, 0];
    port::calculate_decay_factor(&mut dec, &mut n, 256, 0, 0, &noise, 12, false);
    assert_eq!(dec[0], 62_500);
    assert_eq!(dec[1], 0, "chroma untouched when tf_chroma is false");
    assert_eq!(dec[2], 0);
    assert_eq!(n, 1000, "n_decay is not rewritten when tf_chroma is false");

    // With chroma. noise[U] = 65536, noise[V] = -32768 (clamped to 0 by tf_n_decay_fp10),
    // decay_control_cu = 3, decay_control_cv = 5.
    //   n_u = (3 * (45875 + 65536)) / 64 = 334233 / 64 = 5222   (C integer div)
    //   dec[U] = (5222 * 5222 * 256) >> 12 = 6_980_936_704 >> 12 = 1_704_330
    //   n_v = (5 * (45875 + 0)) / 64 = 229375 / 64 = 3583
    //   dec[V] = (3583 * 3583 * 256) >> 12 = 3_286_499_584 >> 12 = 802_368
    let mut dec = [0u32; 3];
    let mut n = 1000i32;
    let noise = [0i32, 65536, -32768];
    port::calculate_decay_factor(&mut dec, &mut n, 256, 3, 5, &noise, 12, true);
    assert_eq!(dec[0], 62_500, "Y still uses the caller's incoming n_decay");
    assert_eq!(dec[1], 1_704_330);
    assert_eq!(dec[2], 802_368);
    assert_eq!(n, 3583, "n_decay is left holding the V value");
}

/// `derive_tf_32x32_block_split_flag` (temporal_filtering.c:152) — TIER 4.
#[test]
fn tier4_derive_tf_32x32_block_split_flag_traced() {
    // The INT_MAX sentinel arm: block_error == INT_MAX means the block was
    // never motion-searched, so nothing splits.
    let mut ctx = port::TfSplitCtx {
        idx_32x32: 2,
        tf_32x32_block_split_flag: [1, 1, 1, 1],
        tf_16x16_block_split_flag: [[1; 4]; 4],
        ..Default::default()
    };
    ctx.tf_32x32_block_error[2] = i32::MAX as u64;
    port::derive_tf_32x32_block_split_flag(&mut ctx);
    assert_eq!(ctx.tf_32x32_block_split_flag, [1, 1, 0, 1]);
    assert_eq!(ctx.tf_16x16_block_split_flag[2], [0; 4]);
    assert_eq!(
        ctx.tf_16x16_block_split_flag[0], [1; 4],
        "other rows untouched"
    );

    // No-split: `block_error * 14 < sum_subblock_error * 16`.
    // sum = 4 * 1000 = 4000; 4000 * 16 = 64000; block_error * 14 < 64000
    // holds for block_error <= 4571 (4571*14 = 63994).
    let mut ctx = port::TfSplitCtx {
        idx_32x32: 0,
        ..Default::default()
    };
    ctx.tf_32x32_block_error[0] = 4571;
    for i in 0..4 {
        ctx.tf_16x16_block_error[i] = 1000;
    }
    port::derive_tf_32x32_block_split_flag(&mut ctx);
    assert_eq!(
        ctx.tf_32x32_block_split_flag[0], 0,
        "4571*14 = 63994 < 64000"
    );

    // Do split: 4572 * 14 = 64008 >= 64000.
    ctx.tf_32x32_block_error[0] = 4572;
    port::derive_tf_32x32_block_split_flag(&mut ctx);
    assert_eq!(ctx.tf_32x32_block_split_flag[0], 1);

    // The 8x8 branch. enable_8x8_pred on, idx 0, sub-block 1:
    //   error_8x8 = 100 + 100 + 100 + 100 = 400
    //   subblock_errors[1] = 1000; 1000 * 8 = 8000 < 400 * 16 = 6400? NO
    //   -> split, and tf_16x16_block_error[1] is OVERWRITTEN with 400.
    let mut ctx = port::TfSplitCtx {
        idx_32x32: 0,
        enable_8x8_pred: true,
        ..Default::default()
    };
    ctx.tf_32x32_block_error[0] = 1;
    for i in 0..4 {
        ctx.tf_16x16_block_error[i] = 1000;
    }
    for i in 0..16 {
        ctx.tf_8x8_block_error[i] = 100;
    }
    port::derive_tf_32x32_block_split_flag(&mut ctx);
    assert_eq!(ctx.tf_16x16_block_split_flag[0], [1, 1, 1, 1]);
    assert_eq!(
        &ctx.tf_16x16_block_error[..4],
        &[400u64; 4],
        "the 8x8 branch overwrites the 16x16 error the filter later weights on"
    );
    // sum_subblock_error is now 4 * 400 = 1600; 1 * 14 < 1600 * 16 -> no split.
    assert_eq!(ctx.tf_32x32_block_split_flag[0], 0);

    // And the 16x16 no-split side: error_8x8 = 4 * 100 = 400,
    // subblock_errors = 100; 100 * 8 = 800 < 400 * 16 = 6400 -> no split, and
    // the 16x16 error is NOT overwritten.
    let mut ctx = port::TfSplitCtx {
        idx_32x32: 0,
        enable_8x8_pred: true,
        ..Default::default()
    };
    ctx.tf_32x32_block_error[0] = 1;
    for i in 0..4 {
        ctx.tf_16x16_block_error[i] = 100;
    }
    for i in 0..16 {
        ctx.tf_8x8_block_error[i] = 100;
    }
    port::derive_tf_32x32_block_split_flag(&mut ctx);
    assert_eq!(ctx.tf_16x16_block_split_flag[0], [0, 0, 0, 0]);
    assert_eq!(&ctx.tf_16x16_block_error[..4], &[100u64; 4]);
}

/// `convert_64x64_info_to_32x32_info` (temporal_filtering.c:2509), MV half —
/// TIER 4.
#[test]
fn tier4_convert_64x64_info_to_32x32_info_mvs() {
    let mut mv_x = [7i16; 4];
    let mut mv_y = [-9i16; 4];
    let mut split32 = [1i32; 4];
    let mut split16 = [[1i32; 4]; 4];
    port::convert_64x64_info_to_32x32_info_mvs(
        -12,
        34,
        &mut mv_x,
        &mut mv_y,
        &mut split32,
        &mut split16,
    );
    assert_eq!(mv_x, [-12i16; 4]);
    assert_eq!(mv_y, [34i16; 4]);
    assert_eq!(split32, [0i32; 4]);
    // C memsets sizeof(flag[0][0]) * 4 * 4 bytes — the WHOLE 4x4 array, not
    // one row.
    assert_eq!(split16, [[0i32; 4]; 4]);
}

/// `sqrt_fast` (temporal_filtering.c:655) is `static`, but the medium-kernel
/// differential in `c_parity_temporal_filtering.rs` drives it at TIER 1
/// through every distance term. This test is documentation of the shape, not
/// the gate: it pins the deliberate 10%-error behaviour so a future "fix" to a
/// correct `isqrt` fails loudly here as well as in the parity test.
#[test]
fn sqrt_fast_is_deliberately_approximate() {
    // x <= 15 takes the table arm directly: sqrt_array_fp16[x] >> 16.
    assert_eq!(port::sqrt_fast(0), 0);
    assert_eq!(port::sqrt_fast(1), 1); // 65536 >> 16
    assert_eq!(port::sqrt_fast(4), 2); // 131072 >> 16
    assert_eq!(port::sqrt_fast(15), 3); // 253819 >> 16 == 3, not 3.87
    // x = 16: log2_half = 4 >> 1 = 2, mul2 = 4, base = 16 >> 2 = 4,
    //   sqrt_array_fp16[4] >> (17 - 2) = 131072 >> 15 = 4. Exact here.
    assert_eq!(port::sqrt_fast(16), 4);
    // x = 100: log2f(100) = 6, log2_half = 3, mul2 = 6, base = 100 >> 4 = 6,
    //   sqrt_array_fp16[6] >> (17 - 3) = 160529 >> 14 = 9. True sqrt is 10 —
    //   this is the documented 10% error, and it must NOT be "fixed".
    assert_eq!(port::sqrt_fast(100), 9);
}

// ---------------------------------------------------------------------------
// The sub-pel search chain — TIER 4, and here is exactly why
// ---------------------------------------------------------------------------
//
// `svt_check_position`, `tf_subpel_search` and the four
// `tf_<size>_sub_pel_search` wrappers are `static` in temporal_filtering.c and
// take `PictureParentControlSet*` + `MeContext*` + `BlkStruct*` +
// `EbPictureBufferDesc*`, and they call `svt_aom_simple_luma_unipred` (the
// motion compensator) and `svt_aom_mefn_ptr[bsize].vf` (the variance kernel).
// A facade shim would have to stand up the whole MC path, which is chunk C4's
// surface, not this lane's.
//
// So the port splits them: the CONTROL FLOW — candidate order, early-outs,
// diagonal skip, re-centring, and the strict-improvement tie rule — is ported
// and tested here against vectors traced from the C source, with the
// compensate-and-score step INJECTED. That injection point is the seam where
// the port's own MC and variance kernels (already C-parity gated in
// svtav1-dsp: c_parity_inter_pred.rs, c_parity_variance.rs) plug in.

use std::cell::RefCell;

/// Record every candidate the search asks to score, so the scan ORDER can be
/// asserted, not just the winner.
fn recording_search(
    ctrls: &port::TfSearchCtrls,
    early_exit_th: u32,
    start_mv: (i16, i16),
    start_dist: u64,
    costs: impl Fn(i16, i16) -> u64 + 'static,
) -> (Vec<(i16, i16, u8)>, u64, i16, i16) {
    let seen = RefCell::new(Vec::new());
    let mut p = port::subpel_params_for_block(64, 0, 0, 0, 0, ctrls, 0, 8);
    let mut best_dist = start_dist;
    let mut best_x = start_mv.0;
    let mut best_y = start_mv.1;
    let mut score = |x: i16, y: i16, shift: u8| -> u64 {
        seen.borrow_mut().push((x, y, shift));
        costs(x, y)
    };
    port::subpel_search(
        &mut p,
        ctrls,
        early_exit_th,
        &mut best_dist,
        &mut best_x,
        &mut best_y,
        &mut score,
    );
    (seen.into_inner(), best_dist, best_x, best_y)
}

/// `tf_subpel_search` (temporal_filtering.c:1536) — TIER 4.
///
/// At tf_level 5 the live controls are half_pel_mode = 2, quarter_pel_mode = 1,
/// eight_pel_mode = 0. mode 2 makes `svt_check_position` skip every DIAGONAL
/// candidate, so the half-pel level offers only the four axis-aligned points.
#[test]
fn tier4_subpel_search_candidate_order_at_tf_level5() {
    let ctrls = port::TfSearchCtrls {
        half_pel_mode: 2,
        quarter_pel_mode: 1,
        eight_pel_mode: 0,
        ..Default::default()
    };
    // Constant cost: nothing ever improves on the centre, so the scan runs to
    // completion and the incumbent MV survives (strict-improvement rule).
    let (seen, dist, bx, by) = recording_search(&ctrls, 0, (0, 0), u64::MAX, |_, _| 1000);

    // Centre first, with the subsampling shift; then half-pel axis-aligned
    // only (mode 2 skips diagonals); then quarter-pel, all eight (mode 1).
    // C's loops are `for i in -step..=step` OUTER (x) and `j` INNER (y).
    let expected: Vec<(i16, i16, u8)> = vec![
        (0, 0, 0),
        // half-pel, step 4: i = -4 -> (xd,yd) = (-4,-4) skipped (diagonal),
        // (-4,0) kept, (-4,4) skipped; i = 0 -> (0,-4), (0,0) skipped as the
        // already-searched centre, (0,4); i = 4 -> (4,0) only.
        (-4, 0, 0),
        (0, -4, 0),
        (0, 4, 0),
        (4, 0, 0),
        // quarter-pel, step 2, mode 1: all eight offsets, diagonals included.
        (-2, -2, 0),
        (-2, 0, 0),
        (-2, 2, 0),
        (0, -2, 0),
        (0, 2, 0),
        (2, -2, 0),
        (2, 0, 0),
        (2, 2, 0),
    ];
    assert_eq!(seen, expected, "candidate order or diagonal skip is wrong");
    assert_eq!(dist, 1000);
    assert_eq!((bx, by), (0, 0), "a tie must NOT replace the incumbent");
}

/// The strict-improvement rule and the per-level RE-CENTRING — TIER 4.
#[test]
fn tier4_subpel_search_recentres_each_level_on_the_running_best() {
    let ctrls = port::TfSearchCtrls {
        half_pel_mode: 1,
        quarter_pel_mode: 1,
        eight_pel_mode: 1,
        ..Default::default()
    };
    // Make (4, 0) the unique half-pel winner. The quarter-pel level must then
    // be centred on (4, 0), so it should probe (4 + {-2,0,2}, 0 + {-2,0,2}).
    let (seen, _dist, bx, by) = recording_search(&ctrls, 0, (0, 0), u64::MAX, |x, y| {
        if (x, y) == (4, 0) { 1 } else { 500 }
    });
    assert_eq!((bx, by), (4, 0));
    assert!(
        seen.contains(&(6, 0, 0)) && seen.contains(&(2, 0, 0)),
        "quarter-pel level did not re-centre on the half-pel winner: {seen:?}"
    );
    // And the eighth-pel level re-centres again, on (4, 0).
    assert!(
        seen.contains(&(5, 1, 0)),
        "eighth-pel level did not re-centre: {seen:?}"
    );
}

/// The three early-outs in `svt_check_position` — TIER 4.
#[test]
fn tier4_check_position_early_outs() {
    let ctrls = port::TfSearchCtrls {
        half_pel_mode: 1,
        quarter_pel_mode: 0,
        eight_pel_mode: 0,
        ..Default::default()
    };

    // best_dist == 0: nothing can beat it, so not even the centre is scored.
    let (seen, dist, ..) = recording_search(&ctrls, 0, (3, -5), 0, |_, _| 0);
    assert!(
        seen.is_empty(),
        "a zero incumbent must short-circuit every candidate"
    );
    assert_eq!(dist, 0);

    // tf_subpel_early_exit_th: the threshold is
    // (bsize * bsize * th) << is_highbd = 64 * 64 * 2 = 8192 for bsize 64,
    // 8-bit. An incumbent below it stops the search before scoring.
    let (seen, ..) = recording_search(&ctrls, 2, (0, 0), 8191, |_, _| 1);
    assert!(seen.is_empty(), "8191 < 8192 must early-exit");
    let (seen, ..) = recording_search(&ctrls, 2, (0, 0), 8192, |_, _| 1);
    assert!(
        !seen.is_empty(),
        "8192 is NOT below the threshold and must be searched"
    );
}

/// The block-index derivations — TIER 4. Traced from
/// temporal_filtering.c:1826-1827 / :1935-1938 / :2044-2047 plus the
/// `subblock_xy_*` and `idx_32x32_to_idx_*` tables at :46/:62/:65/:75.
///
/// The tables yield (ROW, COLUMN) and C assigns `idx_y` from index 0 and
/// `idx_x` from index 1; reading them as (x, y) transposes every block origin.
#[test]
fn tier4_subpel_block_index_derivations() {
    // 32x32: idx_x = idx & 1, idx_y = idx >> 1.
    assert_eq!(port::subpel_idx_32x32(0), (0, 0));
    assert_eq!(port::subpel_idx_32x32(1), (1, 0));
    assert_eq!(port::subpel_idx_32x32(2), (0, 1));
    assert_eq!(port::subpel_idx_32x32(3), (1, 1));

    // 16x16, 32x32 quadrant 0: pu indices {0, 1, 4, 5}, whose (row, col) are
    // (0,0) (0,1) (1,0) (1,1) -> (idx_x, idx_y) = (0,0) (1,0) (0,1) (1,1).
    assert_eq!(port::subpel_idx_16x16(0, 0), (0, 0));
    assert_eq!(port::subpel_idx_16x16(0, 1), (1, 0));
    assert_eq!(port::subpel_idx_16x16(0, 2), (0, 1));
    assert_eq!(port::subpel_idx_16x16(0, 3), (1, 1));
    // Quadrant 3: pu indices {10, 11, 14, 15} -> rows 2,2,3,3 cols 2,3,2,3.
    assert_eq!(port::subpel_idx_16x16(3, 0), (2, 2));
    assert_eq!(port::subpel_idx_16x16(3, 3), (3, 3));

    // 8x8, quadrant 0 / 16x16 0: pu indices {0, 1, 8, 9}; subblock_xy_8x8 is
    // 8 wide, so pu 8 is (row 1, col 0) and pu 9 is (row 1, col 1).
    assert_eq!(port::subpel_idx_8x8(0, 0, 0), (0, 0));
    assert_eq!(port::subpel_idx_8x8(0, 0, 1), (1, 0));
    assert_eq!(port::subpel_idx_8x8(0, 0, 2), (0, 1));
    assert_eq!(port::subpel_idx_8x8(0, 0, 3), (1, 1));
    // Quadrant 3 / 16x16 3: {54, 55, 62, 63} -> rows 6,6,7,7 cols 6,7,6,7.
    assert_eq!(port::subpel_idx_8x8(3, 3, 0), (6, 6));
    assert_eq!(port::subpel_idx_8x8(3, 3, 3), (7, 7));
}

/// `apply_filtering_block_plane_wise` offsets (temporal_filtering.c:1289) —
/// TIER 4.
#[test]
fn tier4_apply_filtering_block_plane_wise_offsets() {
    // 4:2:0, a 32x32 block at (block_row 1, block_col 1), source strides
    // distinct from prediction strides so a mixed-up pair shows.
    let stride = [100usize, 50, 51];
    let stride_pred = [64usize, 32, 33];
    let o =
        port::apply_filtering_block_plane_wise_offsets(1, 1, &stride, &stride_pred, 32, 32, 1, 1);
    // src Y   = 1 * 32 * 100 + 1 * 32       = 3232
    // src U   = 1 * 16 * 50  + 1 * 16       = 816
    // src V   = 1 * 16 * 51  + 1 * 16       = 832
    assert_eq!(o.src, [3232, 816, 832]);
    // block Y = 1 * 32 * 64  + 1 * 32       = 2080
    // block U = 1 * 16 * 32  + 1 * 16       = 528
    // block V = 1 * 16 * 33  + 1 * 16       = 544
    assert_eq!(o.block, [2080, 528, 544]);

    // Block (0, 0) is the origin on every plane.
    let o =
        port::apply_filtering_block_plane_wise_offsets(0, 0, &stride, &stride_pred, 64, 64, 1, 1);
    assert_eq!(o.src, [0, 0, 0]);
    assert_eq!(o.block, [0, 0, 0]);
}

/// `set_hme_search_params_mctf` (temporal_filtering.c:2571) — TIER 4.
#[test]
fn tier4_set_hme_search_params_mctf() {
    let default_tf = port::SearchAreaMinMax {
        sa_min: port::SearchArea {
            width: 8,
            height: 6,
        },
        sa_max: port::SearchArea {
            width: 64,
            height: 32,
        },
    };
    assert_eq!(
        port::set_hme_search_params_mctf(default_tf, 0),
        Some(default_tf)
    );
    // Level 1: sa_min DOUBLES, sa_max QUADRUPLES — not the same shift.
    assert_eq!(
        port::set_hme_search_params_mctf(default_tf, 1),
        Some(port::SearchAreaMinMax {
            sa_min: port::SearchArea {
                width: 16,
                height: 12
            },
            sa_max: port::SearchArea {
                width: 256,
                height: 128
            },
        })
    );
    // C asserts on anything else; the port refuses instead of guessing.
    assert_eq!(port::set_hme_search_params_mctf(default_tf, 2), None);
}

/// `filt_unfilt_dist` (temporal_filtering.c:3922) — TIER 4.
#[test]
fn tier4_filt_unfilt_dist_tiling_and_division() {
    // 130x70 aligned, b64_size 64 -> 3 x 2 = 6 b64 tiles, with the last
    // column 2 px wide and the last row 6 px tall.
    let dims: RefCell<Vec<(u32, u32)>> = RefCell::new(Vec::new());
    let offsets: RefCell<Vec<(usize, usize)>> = RefCell::new(Vec::new());
    let d = port::filt_unfilt_dist(130, 70, 64, 200, 300, |fo, _fs, uo, _us, w, h| {
        dims.borrow_mut().push((w, h));
        offsets.borrow_mut().push((fo, uo));
        // 60 per tile -> total 360, divided by the TILE COUNT 6 -> 60.
        60
    });
    assert_eq!(d, 60, "the divisor is the b64 COUNT, not the pixel count");
    assert_eq!(
        dims.into_inner(),
        vec![(64, 64), (64, 64), (2, 64), (64, 6), (64, 6), (2, 6)],
        "partial b64 clamping against the ALIGNED dimensions is wrong"
    );
    // Tile (row 1, col 2): filt offset = 64 * 200 + 128 = 12928;
    // unfilt offset = 64 * 300 + 128 = 19328.
    assert_eq!(offsets.into_inner()[5], (12928, 19328));
}

// ---------------------------------------------------------------------------
// Motion-compensated prediction dispatch and source-buffer saves — TIER 4
// ---------------------------------------------------------------------------
//
// `tf_64x64_inter_prediction`, `tf_32x32_inter_prediction`,
// `save_src_pic_buffers` and `save_y_src_pic_buffers` are `static` in
// temporal_filtering.c. The first two end in `svt_aom_inter_prediction` (the
// MC), the last two in `svt_picture_buffer_desc_ctor` + `svt_av1_copy_wxh_8bit`
// (allocation + copy). The port carries the DECISIONS — which block sizes get
// predicted at which MVs and origins, and which planes get saved at which
// dimensions — and leaves the MC and the allocation to their owners.

#[test]
fn tier4_mb_edges_signs_and_scale() {
    // MI_SIZE_LOG2 == 2, MI_SIZE == 4. pu (64, 32) in a 40x30 MI frame,
    // 64x64 block (mi_size 16):
    //   mirow = 32 >> 2 = 8, micol = 64 >> 2 = 16
    //   top    = -((8 * 4) * 8)                = -256
    //   bottom = ((30 - 16 - 8) * 4) * 8       = 192
    //   left   = -((16 * 4) * 8)               = -512
    //   right  = ((40 - 16 - 16) * 4) * 8      = 256
    let e = port::mb_edges(64, 32, 16, 16, 40, 30);
    assert_eq!(
        e,
        port::MbEdges {
            top: -256,
            bottom: 192,
            left: -512,
            right: 256
        }
    );
    // Top/left are NEGATED; a sign flip silently disables the MC edge clamp.
    assert!(e.top <= 0 && e.left <= 0);
    // Past the right/bottom edge the values go negative, which is how the MC
    // learns the block overhangs.
    let e = port::mb_edges(160, 120, 16, 16, 40, 30);
    assert!(e.right < 0 && e.bottom < 0);
}

#[test]
fn tier4_tf_64x64_inter_prediction_request() {
    let r = port::tf_64x64_inter_prediction_request(128, 64, -7, 13);
    assert_eq!(
        r,
        port::TfPredictionRequest {
            bsize: 64,
            pu_origin_x: 128,
            pu_origin_y: 64,
            local_origin_x: 0,
            local_origin_y: 0,
            mv_x: -7,
            mv_y: 13,
            mi_size: 16,
        }
    );
}

#[test]
fn tier4_tf_32x32_inter_prediction_descends_by_split_flags() {
    let mut ctx = port::TfKernelCtx::default();
    for i in 0..4 {
        ctx.tf_32x32_mv_x[i] = 100 + i as i16;
        ctx.tf_32x32_mv_y[i] = 200 + i as i16;
    }
    for i in 0..16 {
        ctx.tf_16x16_mv_x[i] = 300 + i as i16;
        ctx.tf_16x16_mv_y[i] = 400 + i as i16;
    }
    let mut mv8x = [0i16; 64];
    let mut mv8y = [0i16; 64];
    for i in 0..64 {
        mv8x[i] = 500 + i as i16;
        mv8y[i] = 600 + i as i16;
    }

    // Not split: ONE 32x32 at the quadrant's own MV and origin.
    let split16 = [[0i32; 4]; 4];
    let reqs = port::tf_32x32_inter_prediction_requests(&ctx, &split16, &mv8x, &mv8y, 3, 0, 0);
    assert_eq!(reqs.len(), 1);
    // idx 3 -> idx_x = 1, idx_y = 1 -> local origin (32, 32).
    assert_eq!(reqs[0].bsize, 32);
    assert_eq!((reqs[0].local_origin_x, reqs[0].local_origin_y), (32, 32));
    assert_eq!((reqs[0].mv_x, reqs[0].mv_y), (103, 203));
    assert_eq!(reqs[0].mi_size, 8);

    // Split at 32x32 only: FOUR 16x16, each at its own tf_16x16 MV slot
    // (idx_32x32 * 4 + idx_16x16).
    ctx.tf_32x32_block_split_flag[1] = 1;
    let reqs = port::tf_32x32_inter_prediction_requests(&ctx, &split16, &mv8x, &mv8y, 1, 64, 0);
    assert_eq!(reqs.len(), 4);
    assert!(reqs.iter().all(|r| r.bsize == 16 && r.mi_size == 4));
    assert_eq!((reqs[0].mv_x, reqs[0].mv_y), (304, 404)); // slot 1*4 + 0
    assert_eq!((reqs[3].mv_x, reqs[3].mv_y), (307, 407)); // slot 1*4 + 3
    // idx_32x32 == 1 -> pu indices {2, 3, 6, 7} -> (row,col) (0,2)(0,3)(1,2)(1,3)
    // -> (idx_x, idx_y) (2,0)(3,0)(2,1)(3,1) -> local origins at bsize 16.
    assert_eq!((reqs[0].local_origin_x, reqs[0].local_origin_y), (32, 0));
    assert_eq!((reqs[3].local_origin_x, reqs[3].local_origin_y), (48, 16));
    // sb_origin_x is added on top.
    assert_eq!(reqs[0].pu_origin_x, 64 + 32);

    // Split at 32x32 AND at one 16x16: that 16x16 becomes four 8x8, the other
    // three stay 16x16 -> 3 + 4 = 7 requests.
    let mut split16 = [[0i32; 4]; 4];
    split16[1][2] = 1;
    let reqs = port::tf_32x32_inter_prediction_requests(&ctx, &split16, &mv8x, &mv8y, 1, 0, 0);
    assert_eq!(reqs.len(), 7);
    assert_eq!(reqs.iter().filter(|r| r.bsize == 8).count(), 4);
    assert_eq!(reqs.iter().filter(|r| r.bsize == 16).count(), 3);
    // The 8x8 MVs come from tf_8x8_mv_*[idx_32x32 * 16 + 4 * idx_16x16 + idx_8x8]
    // = 1*16 + 4*2 + {0..3} = 24..27.
    let eights: Vec<i16> = reqs
        .iter()
        .filter(|r| r.bsize == 8)
        .map(|r| r.mv_x)
        .collect();
    assert_eq!(eights, vec![524, 525, 526, 527]);
}

#[test]
fn tier4_plan_saved_src_pic() {
    // 4:2:0 (EB_YUV420 == 1), 8-bit, luma only — the default configuration's
    // branch at temporal_filtering.c:4018.
    let p = port::plan_saved_src_pic(false, 640, 480, 1, 8);
    assert_eq!(
        p,
        port::SavedSrcPicPlan {
            copy_luma: true,
            copy_chroma: false,
            width_y: 640,
            height_y: 480,
            width_uv: 320,
            height_uv: 240,
            dest_border: 0,
            dest_split_mode: false,
        }
    );
    // All planes, 10-bit: split_mode flips.
    let p = port::plan_saved_src_pic(true, 640, 480, 1, 10);
    assert!(p.copy_chroma && p.dest_split_mode);
    // 4:4:4 (EB_YUV444 == 3): ss_x and ss_y are both 0.
    let p = port::plan_saved_src_pic(true, 640, 480, 3, 8);
    assert_eq!((p.width_uv, p.height_uv), (640, 480));
    // 4:2:2 (EB_YUV422 == 2): ss_x 1, ss_y 0.
    let p = port::plan_saved_src_pic(true, 640, 480, 2, 8);
    assert_eq!((p.width_uv, p.height_uv), (320, 480));
}

// ---------------------------------------------------------------------------
// The driver's decision layer — TIER 4
// ---------------------------------------------------------------------------
//
// `svt_av1_init_temporal_filtering` (temporal_filtering.c:3951) IS exported,
// but it is NOT gated at tier 1 here and here is why, stated plainly rather
// than left implied: it takes a `PictureParentControlSet**` list of up to
// ALTREF_MAX_NFRAMES real PCSs, takes `centre_pcs->temp_filt_mutex`, posts
// `temp_filt_done_semaphore`, allocates and frees per-reference highbd
// buffers, and then runs the entire filter over the picture. A facade shim
// would have to stand up the whole picture pipeline, and every value it
// produced would come back through PCS fields a facade owns rather than
// through a return value. The DECISIONS it makes are ported and traced here;
// the machinery it drives is ported and tier-1 gated elsewhere in this module.
//
// `produce_temporally_filtered_pic` (temporal_filtering.c:2594) is `static`
// with the same shape, so tier 4 is the strongest tier available for it too.

#[test]
fn tier4_init_tf_chroma() {
    // chroma_lvl 1 -> always on, regardless of noise.
    assert!(port::init_tf_chroma(1, &[100, 0, 0]));
    // chroma_lvl 2 -> on only when EITHER chroma plane is noisier than luma.
    assert!(!port::init_tf_chroma(2, &[100, 50, 50]));
    assert!(port::init_tf_chroma(2, &[100, 101, 50]));
    assert!(port::init_tf_chroma(2, &[100, 50, 101]));
    // Strictly greater: equal noise is NOT "high chroma noise".
    assert!(!port::init_tf_chroma(2, &[100, 100, 100]));
    // Anything else is off.
    assert!(!port::init_tf_chroma(0, &[0, 999, 999]));
    assert!(!port::init_tf_chroma(3, &[0, 999, 999]));
}

#[test]
fn tier4_init_tf_mv_dist_th() {
    // CLIP3(64, 450, MIN(h, w) - 150).
    assert_eq!(port::init_tf_mv_dist_th(1920, 1080), 450); // 1080-150 = 930 -> 450
    assert_eq!(port::init_tf_mv_dist_th(640, 480), 330);
    assert_eq!(port::init_tf_mv_dist_th(256, 200), 64); // 200-150 = 50 -> 64
    // Smaller than 150 on the short axis: the subtraction is SIGNED, so it
    // clamps up rather than wrapping to a huge unsigned value.
    assert_eq!(port::init_tf_mv_dist_th(64, 64), 64);
    // The MIN is over both axes.
    assert_eq!(port::init_tf_mv_dist_th(300, 4000), 150);
}

#[test]
fn tier4_choose_src_save() {
    use port::SrcSaveChoice::*;
    // The default configuration on an I slice: luma only.
    assert_eq!(
        port::choose_src_save(false, false, false, false, false, true),
        LumaOnly
    );
    // Not an I slice and nothing else set: no save at all.
    assert_eq!(
        port::choose_src_save(false, false, false, false, false, false),
        None
    );
    // PSNR or SSIM forces the all-planes save, even on a non-I slice.
    assert_eq!(
        port::choose_src_save(true, false, false, false, false, false),
        AllPlanes
    );
    assert_eq!(
        port::choose_src_save(false, true, false, false, false, false),
        AllPlanes
    );
    // Superres recode needs ALL THREE of auto mode, dual/all search, and a
    // KF/ARF update — any one missing falls through.
    assert_eq!(
        port::choose_src_save(false, false, true, true, true, false),
        AllPlanes
    );
    assert_eq!(
        port::choose_src_save(false, false, true, true, false, false),
        None
    );
    assert_eq!(
        port::choose_src_save(false, false, true, false, true, false),
        None
    );
    assert_eq!(
        port::choose_src_save(false, false, false, true, true, false),
        None
    );
}

#[test]
fn tier4_derive_decay_control() {
    // The VQ arm needs all four conditions.
    assert_eq!(
        port::derive_decay_control(true, true, true, 999, true, 0, &[0; 3]),
        [1, 1, 1]
    );
    // pic_avg_variance == VQ_PIC_AVG_VARIANCE_TH (1000) is NOT below it.
    assert_eq!(
        port::derive_decay_control(true, true, true, 1000, true, 0, &[0; 3]),
        [3, 6, 6]
    );
    // Default on an I slice: no ratio bump (the bump is non-I only).
    assert_eq!(
        port::derive_decay_control(false, false, false, 0, true, 1_000_000, &[1, 0, 0]),
        [3, 6, 6]
    );
    // Non-I with ratio > 150 bumps LUMA only.
    //   ratio = (filt_to_unfilt_diff * 100) / noise[Y] = (302 * 100) / 200 = 151
    assert_eq!(
        port::derive_decay_control(false, false, false, 0, false, 302, &[200, 0, 0]),
        [4, 6, 6]
    );
    //   (300 * 100) / 200 = 150, which is NOT > 150.
    assert_eq!(
        port::derive_decay_control(false, false, false, 0, false, 300, &[200, 0, 0]),
        [3, 6, 6]
    );
    // A zero luma noise level yields ratio 0 rather than dividing.
    assert_eq!(
        port::derive_decay_control(false, false, false, 0, false, 999_999, &[0, 0, 0]),
        [3, 6, 6]
    );
}

#[test]
fn tier4_tf_qp_offset_idx_and_target() {
    // Non-reference: -1, which means "no offset at all" — a DIFFERENT outcome
    // from slot 0.
    assert_eq!(port::tf_qp_offset_idx(false, false, 3), -1);
    assert_eq!(port::tf_qp_offset_idx(false, true, 3), -1);
    // IDR: slot 0.
    assert_eq!(port::tf_qp_offset_idx(true, true, 3), 0);
    // Otherwise temporal_layer_index + 1, capped at FIXED_QP_OFFSET_COUNT - 1.
    assert_eq!(port::tf_qp_offset_idx(true, false, 0), 1);
    assert_eq!(port::tf_qp_offset_idx(true, false, 3), 4);
    assert_eq!(port::tf_qp_offset_idx(true, false, 4), 5);
    assert_eq!(port::tf_qp_offset_idx(true, false, 99), 5);

    // offset_idx == -1 leaves q alone.
    assert_eq!(port::tf_q_val_target_fp8(10_000, -1, 5), 10_000);
    // THE BOOLEAN-INDEX TRAP: percents[hierarchical_levels <= 4][idx].
    // hier 5 -> row 0 -> percents[0][0] = 75 -> 10000 - 7500 = 2500.
    assert_eq!(port::tf_q_val_target_fp8(10_000, 0, 5), 2_500);
    // hier 4 -> row 1 -> percents[1][0] = 76 -> 10000 - 7600 = 2400.
    assert_eq!(port::tf_q_val_target_fp8(10_000, 0, 4), 2_400);
    // hier 0 also selects row 1 (0 <= 4). Indexing by the LEVEL instead of the
    // predicate would read row 0 here and be wrong.
    assert_eq!(port::tf_q_val_target_fp8(10_000, 0, 0), 2_400);
    // Slot 5, row 0 is 0% -> unchanged; row 1 is 4%.
    assert_eq!(port::tf_q_val_target_fp8(10_000, 5, 8), 10_000);
    assert_eq!(port::tf_q_val_target_fp8(10_000, 5, 2), 9_600);
    // Floored at 0.
    assert_eq!(port::tf_q_val_target_fp8(0, 0, 4), 0);
}

#[test]
fn tier4_tf_q_decay_fp8() {
    // Below TF_QINDEX_CUTOFF (128): max(q << 2, 1).
    assert_eq!(port::tf_q_decay_fp8(0), 1);
    assert_eq!(port::tf_q_decay_fp8(1), 4);
    assert_eq!(port::tf_q_decay_fp8(127), 508);
    // At and above: (q * q) >> 5. The curve is deliberately DISCONTINUOUS —
    // 127 gives 508 and 128 gives 512.
    assert_eq!(port::tf_q_decay_fp8(128), 512);
    assert_eq!(port::tf_q_decay_fp8(255), 2_032);
}

#[test]
fn tier4_derive_tf_shift_mainline_arm() {
    // enable_tf <= 1: shift = 10 + (4 - tf_strength). The default is 3 -> 11.
    let d = port::derive_tf_shift(1, 3, false, false, 0, None);
    assert_eq!(d.shift_factor, 11);
    assert_eq!(d.kf_shift_factor, 11, "MAINLINE: kf shift == tf shift");
    assert!(!d.disable_on_this_frame);

    // tf_strength 0 -> 14, and on a KEY frame 14 DISABLES TF. This is the
    // switch the measured SVT_FORK_TF_STRENGTH=0 run flipped (frame 0 496 B
    // vs 495 B at RANDOM_ACCESS 2f).
    let d = port::derive_tf_shift(1, 0, false, true, 0, None);
    assert_eq!((d.shift_factor, d.kf_shift_factor), (14, 14));
    assert!(d.disable_on_this_frame);
    // The same shift on a NON-key frame does not disable anything.
    let d = port::derive_tf_shift(1, 0, false, false, 0, None);
    assert!(!d.disable_on_this_frame);

    // Tune VQ raises the KEY-frame shift by one, capped at 14 — and NOT the
    // per-frame one.
    let d = port::derive_tf_shift(1, 3, true, false, 0, None);
    assert_eq!((d.shift_factor, d.kf_shift_factor), (11, 12));
    let d = port::derive_tf_shift(1, 0, true, true, 0, None);
    assert_eq!(d.kf_shift_factor, 14, "capped at 14, not 15");

    // enable_tf > 1 takes the ADAPTIVE arm off the 64x64 block error:
    // calculate_tf_shift_factor(0) == 14, so kf is CLIP3(0, 14, 15) == 14 and
    // a key frame is disabled.
    let d = port::derive_tf_shift(2, 3, false, true, 0, None);
    assert_eq!((d.shift_factor, d.kf_shift_factor), (14, 14));
    assert!(d.disable_on_this_frame);
    // block_err = (2000 << 12) >> 12 = 2000 -> 12; kf = 13.
    let d = port::derive_tf_shift(2, 3, false, true, 2000 << 12, None);
    assert_eq!((d.shift_factor, d.kf_shift_factor), (12, 13));
    assert!(!d.disable_on_this_frame);
}

#[test]
fn tier4_derive_tf_shift_fork_arm() {
    // SVT_HDR_MODE (temporal_filtering.c:2785/3320): `Some(kf_tf_strength)`
    // selects the fork arm — `kf = 10 + (4 - s)` — replacing the mainline
    // `tf_shift_factor [+1 under vq_sharpness_tf]` formula ENTIRELY. The
    // per-frame shift_factor still comes from tf_strength.
    let d = port::derive_tf_shift(1, 3, false, false, 0, Some(1));
    assert_eq!(
        (d.shift_factor, d.kf_shift_factor),
        (11, 13),
        "fork default 1 = 4x weaker on key frames"
    );
    // The fork arm ignores vq_sharpness_tf — no +1.
    let d = port::derive_tf_shift(1, 3, true, false, 0, Some(1));
    assert_eq!((d.shift_factor, d.kf_shift_factor), (11, 13));
    // s=0 -> 14 -> DISABLED on a key frame; s=4 -> 10 (2x stronger).
    let d = port::derive_tf_shift(1, 3, false, true, 0, Some(0));
    assert_eq!(d.kf_shift_factor, 14);
    assert!(d.disable_on_this_frame);
    let d = port::derive_tf_shift(1, 3, false, true, 0, Some(4));
    assert_eq!(d.kf_shift_factor, 10);
    assert!(!d.disable_on_this_frame);
    // The adaptive arm is identical under both modes — kf_tf_strength has
    // no reach there (C applies CLIP3(0, 14, adaptive + 1) unconditionally).
    let d = port::derive_tf_shift(2, 3, false, true, 2000 << 12, Some(4));
    assert_eq!((d.shift_factor, d.kf_shift_factor), (12, 13));
}

#[test]
fn tier4_tf_block_grid() {
    // ceil over TF_BW/TF_BH (64), on the CENTRAL INPUT dimensions.
    let g = port::tf_block_grid(1920, 1080, 1, 1);
    assert_eq!((g.blk_cols, g.blk_rows), (30, 17));
    assert_eq!((g.blk_width_ch, g.blk_height_ch), (32, 32));
    // Both chroma prediction strides use ss_x, matching the central-filter
    // kernel's src_stride_ch = src_stride_y >> ss_x.
    assert_eq!(g.stride_pred, [64, 32, 32]);
    // 4:2:2 (ss_x 1, ss_y 0): the chroma HEIGHT stays full.
    let g = port::tf_block_grid(64, 64, 1, 0);
    assert_eq!((g.blk_cols, g.blk_rows), (1, 1));
    assert_eq!((g.blk_width_ch, g.blk_height_ch), (32, 64));
    // A partial trailing block still counts.
    let g = port::tf_block_grid(65, 1, 1, 1);
    assert_eq!((g.blk_cols, g.blk_rows), (2, 1));
}
