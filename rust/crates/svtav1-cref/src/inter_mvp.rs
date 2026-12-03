//! FFI bindings for the INTER MVP oracle (inter campaign chunk C2,
//! `rust/docs/INTER-ENCODE-PLAN.md` §2).
//!
//! Backed by `shims/inter_mvp_shims.c`, which drives the REAL exported C
//! symbols `setup_ref_mv_list`, `svt_aom_gm_get_motion_vector_enc`,
//! `svt_aom_get_av1_mv_pred_drl` and `svt_av1_find_best_ref_mvs_from_stack` — evidence tier 1
//! (`docs/WORKING-ON-THIS.md` §4).
//!
//! Kept in its own module (and its own C translation unit) so this lane
//! never shares an editable file with the concurrent chunk-C3 lane.

unsafe extern "C" {
    #[allow(clippy::too_many_arguments)]
    fn ref_setup_ref_mv_list_inter(
        cells: *const i32,
        grid_rows: i32,
        grid_cols: i32,
        mi_row: i32,
        mi_col: i32,
        bsize_cur: i32,
        mi_rows: i32,
        mi_cols: i32,
        tile_row_start: i32,
        tile_row_end: i32,
        tile_col_start: i32,
        tile_col_end: i32,
        sb_size_is_128: i32,
        ref_frame: i32,
        gm_wmtype: *const i32,
        gm_wmmat: *const i32,
        sign_bias: *const i32,
        allow_high_precision_mv: i32,
        force_integer_mv: i32,
        use_ref_frame_mvs: i32,
        enable_order_hint: i32,
        order_hint_bits: i32,
        cur_order_hint: i32,
        ref_order_hint: *const i32,
        tpl_cells: *const i32,
        tpl_n: i32,
        mi_stride_full: i32,
        sb64_sq_no4xn_geom: i32,
        symmetric_refs: i32,
        stack_out: *mut i32,
        mode_ctx_out: *mut i32,
        nearest_out: *mut u32,
        near_out: *mut u32,
        mv_ref0_out: *mut u32,
    ) -> i32;

    #[allow(clippy::too_many_arguments)]
    fn ref_setup_ref_mv_list_inter_multi(
        cells: *const i32,
        grid_rows: i32,
        grid_cols: i32,
        mi_row: i32,
        mi_col: i32,
        bsize_cur: i32,
        mi_rows: i32,
        mi_cols: i32,
        tile_row_start: i32,
        tile_row_end: i32,
        tile_col_start: i32,
        tile_col_end: i32,
        sb_size_is_128: i32,
        ref_frames: *const i32,
        tot_refs: i32,
        gm_wmtype: *const i32,
        gm_wmmat: *const i32,
        sign_bias: *const i32,
        allow_high_precision_mv: i32,
        force_integer_mv: i32,
        use_ref_frame_mvs: i32,
        enable_order_hint: i32,
        order_hint_bits: i32,
        cur_order_hint: i32,
        ref_order_hint: *const i32,
        tpl_cells: *const i32,
        tpl_n: i32,
        mi_stride_full: i32,
        sb64_sq_no4xn_geom: i32,
        symmetric_refs: i32,
        counts_out: *mut u8,
        stacks_out: *mut i32,
        mode_ctxs_out: *mut i32,
    ) -> i32;

    fn ref_gm_get_motion_vector_enc(
        wmtype: i32,
        wmmat: *const i32,
        allow_hp: i32,
        bsize: i32,
        mi_col: i32,
        mi_row: i32,
        is_integer: i32,
    ) -> u32;

    fn ref_get_av1_mv_pred_drl(
        stack_in: *const i32,
        refmv_count: i32,
        ref_frame: i32,
        is_compound: i32,
        mode: i32,
        drl_index: i32,
        io: *mut u32,
    );
}

/// One packed mode-info grid cell for the inter oracle:
/// `(bsize, mode, use_intrabc, ref_frame0, ref_frame1, mv0_as_int,
/// mv1_as_int, partition)`.
pub type InterMvpCell = (u8, u8, bool, i8, i8, u32, u32, u8);

/// One packed temporal-MV-field cell: `(mfmv0_as_int, ref_frame_offset)`.
pub type TplCell = (u32, u8);

/// Frame-level knobs the inter MVP path reads (mirrors
/// `svtav1_encoder::inter_mvp::InterMvpEnv`).
#[derive(Debug, Clone)]
pub struct InterMvpEnvC {
    /// `wmtype` per ref frame (0=IDENTITY, 1=TRANSLATION, 2=ROTZOOM, 3=AFFINE).
    pub gm_wmtype: [i32; 8],
    /// `wmmat[6]` per ref frame, row-major `[ref][coeff]`.
    pub gm_wmmat: [[i32; 6]; 8],
    pub ref_frame_sign_bias: [i32; 8],
    pub allow_high_precision_mv: bool,
    pub force_integer_mv: bool,
    pub use_ref_frame_mvs: bool,
    pub enable_order_hint: bool,
    pub order_hint_bits: i32,
    pub cur_order_hint: i32,
    pub ref_order_hint: [i32; 8],
    pub mi_stride_full: i32,
    pub sb64_sq_no4xn_geom: bool,
    pub symmetric_refs: bool,
}

/// One per-reference entry returned by [`InterMvpMultiFixture::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterMvpTableEntry {
    pub count: u8,
    /// All 8 raw stack slots `(this_mv_as_int, comp_mv_as_int, weight)`.
    pub stack: [(u32, u32, i32); 8],
    pub mode_context: i16,
}

const BLOCK_SIZES_ALL: usize = 22;
const MB_MODE_COUNT: u8 = 25;
const PARTITION_TYPES: u8 = 10;
const MODE_CTX_REF_FRAMES: usize = 29;
const MAX_MI_DIM: i32 = 16384; // AV1 65,536-px max dimension (prevents mb_to_*_edge * 32 overflow)
const INVALID_MV_INT: u32 = 0x8000_8000;
const WARPEDMODEL_PREC_BITS: u32 = 16;
const GM_TRANS_ONLY_PREC_DIFF: u32 = WARPEDMODEL_PREC_BITS - 3;
// Exact C `mi_size_wide` / `mi_size_high` (`common_utils.c:292-293`).
const MI_SIZE_WIDE: [i32; BLOCK_SIZES_ALL] = [
    1, 1, 2, 2, 2, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 1, 4, 2, 8, 4, 16,
];
const MI_SIZE_HIGH: [i32; BLOCK_SIZES_ALL] = [
    1, 2, 1, 2, 4, 2, 4, 8, 4, 8, 16, 8, 16, 32, 16, 32, 4, 1, 8, 2, 16, 4,
];
// Exact C `div_mult[32]` (`inter_prediction.c:32-34`).
const DIV_MULT: [i64; 32] = [
    0, 16384, 8192, 5461, 4096, 3276, 2730, 2340, 2048, 1820, 1638, 1489, 1365, 1260, 1170, 1092,
    1024, 963, 910, 862, 819, 780, 744, 712, 682, 655, 630, 606, 585, 564, 546, 528,
];
// Exact C `ref_frame_map` for compound ref IDs `8..29` (`inter_prediction.h:461-485`).
const COMPOUND_REF_MAP: [[usize; 2]; 21] = [
    [1, 5],
    [2, 5],
    [3, 5],
    [4, 5],
    [1, 6],
    [2, 6],
    [3, 6],
    [4, 6],
    [1, 7],
    [2, 7],
    [3, 7],
    [4, 7],
    [1, 2],
    [1, 3],
    [1, 4],
    [5, 7],
    [2, 3],
    [2, 4],
    [3, 4],
    [5, 6],
    [6, 7],
];

fn active_ref_mask(ref_frames: &[i8]) -> u8 {
    let mut mask = 0u8;
    for &rf in ref_frames {
        if (1..=7).contains(&rf) {
            mask |= 1u8 << (rf as u32);
        } else if (8..29).contains(&rf) {
            let [r0, r1] = COMPOUND_REF_MAP[(rf - 8) as usize];
            mask |= (1u8 << r0) | (1u8 << r1);
        }
    }
    mask
}

fn round_pow2_signed_i32(val: i32, bits: u32) -> i32 {
    let bias = 1i32 << (bits - 1);
    if val >= 0 {
        val.checked_add(bias)
            .expect("ROUND_POWER_OF_TWO_SIGNED overflow")
            >> bits
    } else {
        let neg = val
            .checked_neg()
            .expect("ROUND_POWER_OF_TWO_SIGNED neg overflow");
        -(neg
            .checked_add(bias)
            .expect("ROUND_POWER_OF_TWO_SIGNED overflow")
            >> bits)
    }
}

fn relative_dist_c(bits: i32, a: i32, b: i32) -> i32 {
    let diff = a - b;
    let m = 1i32 << (bits - 1);
    (diff & (m - 1)) - (diff & m)
}

fn validate_gm_for_block(
    rt: usize,
    wmtype: i32,
    mat: &[i32; 6],
    allow_hp: bool,
    bx: i32,
    by: i32,
    is_active: bool,
) {
    assert!(
        (0..=3).contains(&wmtype),
        "invalid gm_wmtype[{rt}]={wmtype}"
    );
    if !is_active || wmtype == 0 {
        return;
    }
    if wmtype == 1 {
        let ry = mat[0] >> GM_TRANS_ONLY_PREC_DIFF;
        let rx = mat[1] >> GM_TRANS_ONLY_PREC_DIFF;
        assert!(
            i16::try_from(ry).is_ok() && i16::try_from(rx).is_ok(),
            "gm_wmmat[{rt}] translation out of i16 MV range: ({rx}, {ry})"
        );
        if !allow_hp {
            assert_eq!(
                (ry | rx) & 1,
                0,
                "gm_wmmat[{rt}] non-even translation ({rx}, {ry}) with allow_high_precision_mv=false"
            );
        }
        return;
    }
    if wmtype == 2 {
        assert_eq!(
            mat[5], mat[2],
            "ROTZOOM gm_wmmat[{rt}]: mat[5] ({}) != mat[2] ({})",
            mat[5], mat[2]
        );
        assert_eq!(
            Some(mat[4]),
            mat[3].checked_neg(),
            "ROTZOOM gm_wmmat[{rt}]: mat[4] ({}) != -mat[3] ({})",
            mat[4],
            mat[3]
        );
    }
    let unity = 1i32 << WARPEDMODEL_PREC_BITS;
    let d2 = mat[2]
        .checked_sub(unity)
        .expect("gm_wmmat mat[2] - unity overflow");
    let d5 = mat[5]
        .checked_sub(unity)
        .expect("gm_wmmat mat[5] - unity overflow");
    let xc = d2
        .checked_mul(bx)
        .and_then(|v| v.checked_add(mat[3].checked_mul(by)?))
        .and_then(|v| v.checked_add(mat[0]))
        .expect("gm xc signed overflow");
    let yc = mat[4]
        .checked_mul(bx)
        .and_then(|v| v.checked_add(d5.checked_mul(by)?))
        .and_then(|v| v.checked_add(mat[1]))
        .expect("gm yc signed overflow");
    let shift = if allow_hp {
        WARPEDMODEL_PREC_BITS - 3
    } else {
        WARPEDMODEL_PREC_BITS - 2
    };
    let tx_half = round_pow2_signed_i32(xc, shift);
    let ty_half = round_pow2_signed_i32(yc, shift);
    let (tx, ty) = if allow_hp {
        (tx_half, ty_half)
    } else {
        (
            tx_half.checked_mul(2).expect("gm tx overflow"),
            ty_half.checked_mul(2).expect("gm ty overflow"),
        )
    };
    assert!(
        i16::try_from(tx).is_ok() && i16::try_from(ty).is_ok(),
        "gm projected MV ({tx}, {ty}) out of i16 range for ref {rt}"
    );
}

/// Validated fixture for invoking C `setup_ref_mv_list` over a multi-reference
/// slice (`ref_frames`). Enforces all C geometry, enum/index, reference-list,
/// neighbor padding, arithmetic, and TPL buffer preconditions in safe Rust
/// before crossing FFI.
pub struct InterMvpMultiFixture<'a> {
    cells: &'a [InterMvpCell],
    grid_rows: usize,
    grid_cols: usize,
    mi_pos: (i32, i32),
    bsize_cur: usize,
    mi_dims: (i32, i32),
    tile: (i32, i32, i32, i32),
    sb_size_is_128: bool,
    ref_frames: &'a [i8],
    tpl: &'a [TplCell],
    env: &'a InterMvpEnvC,
}

impl<'a> InterMvpMultiFixture<'a> {
    /// Construct a validated fixture for `setup_ref_mv_list`, panicking if any
    /// grid dimension, tile/block coordinate, enum/reference index, or TPL
    /// buffer bound violates C preconditions.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cells: &'a [InterMvpCell],
        grid_rows: usize,
        grid_cols: usize,
        mi_pos: (i32, i32),
        bsize_cur: usize,
        mi_dims: (i32, i32),
        tile: (i32, i32, i32, i32),
        sb_size_is_128: bool,
        ref_frames: &'a [i8],
        tpl: &'a [TplCell],
        env: &'a InterMvpEnvC,
    ) -> Self {
        assert!(
            grid_rows > 0 && grid_rows <= i32::MAX as usize,
            "invalid grid_rows: {grid_rows}"
        );
        assert!(
            grid_cols > 0 && grid_cols <= i32::MAX as usize,
            "invalid grid_cols: {grid_cols}"
        );
        let expected_cells = grid_rows
            .checked_mul(grid_cols)
            .expect("grid_rows * grid_cols overflow");
        assert!(
            expected_cells <= (i32::MAX as usize) / 8,
            "packed grid cell count exceeds i32::MAX: {expected_cells}"
        );
        assert_eq!(cells.len(), expected_cells, "cells length mismatch");

        assert!(
            bsize_cur < BLOCK_SIZES_ALL,
            "bsize_cur {bsize_cur} >= BLOCK_SIZES_ALL"
        );
        let bw = MI_SIZE_WIDE[bsize_cur];
        let bh = MI_SIZE_HIGH[bsize_cur];
        let sb_mi = if sb_size_is_128 { 32 } else { 16 };
        assert!(
            bw <= sb_mi && bh <= sb_mi,
            "block ({bw}x{bh} MI) exceeds superblock ({sb_mi})"
        );
        if env.sb64_sq_no4xn_geom {
            assert!(
                !sb_size_is_128 && bw <= 16 && bh <= 16,
                "sb64_sq_no4xn_geom requires <=64x64 SB and block (got sb128={sb_size_is_128}, {bw}x{bh})"
            );
        }

        let (mi_rows, mi_cols) = mi_dims;
        assert!(
            mi_rows > 0 && mi_rows <= MAX_MI_DIM && mi_cols > 0 && mi_cols <= MAX_MI_DIM,
            "invalid mi_dims={mi_dims:?} (must be in 1..={MAX_MI_DIM})"
        );
        // SVT-AV1's outer neighbor scans (`scan_row_mbmi_all` / `scan_col_mbmi_all`)
        // add +1 col/row offset past edge blocks, so the backing grid requires at
        // least 1 sentinel row and 1 sentinel column beyond (mi_rows, mi_cols).
        let req_grid_rows = (mi_rows as usize)
            .checked_add(1)
            .expect("mi_rows + 1 overflow");
        let req_grid_cols = (mi_cols as usize)
            .checked_add(1)
            .expect("mi_cols + 1 overflow");
        assert!(
            grid_rows >= req_grid_rows,
            "grid_rows={grid_rows} must be >= mi_rows+1 ({req_grid_rows}) for C neighbor scans"
        );
        assert!(
            grid_cols >= req_grid_cols,
            "grid_cols={grid_cols} must be >= mi_cols+1 ({req_grid_cols}) for C neighbor scans"
        );

        let (trs, tre, tcs, tce) = tile;
        assert!(
            0 <= trs && trs < tre && tre <= mi_rows,
            "invalid tile row bounds {tile:?} for mi_rows={mi_rows}"
        );
        assert!(
            0 <= tcs && tcs < tce && tce <= mi_cols,
            "invalid tile col bounds {tile:?} for mi_cols={mi_cols}"
        );

        let (mi_row, mi_col) = mi_pos;
        let mi_row_end = mi_row.checked_add(bh).expect("mi_row + bh overflow");
        let mi_col_end = mi_col.checked_add(bw).expect("mi_col + bw overflow");
        assert!(
            trs <= mi_row && mi_row_end <= tre,
            "mi_row={mi_row} + bh={bh} outside tile rows ({trs}..{tre})"
        );
        assert!(
            tcs <= mi_col && mi_col_end <= tce,
            "mi_col={mi_col} + bw={bw} outside tile cols ({tcs}..{tce})"
        );
        let bx = mi_col
            .checked_mul(4)
            .and_then(|v| v.checked_add(bw * 2 - 1))
            .expect("block_center_x overflow");
        let by = mi_row
            .checked_mul(4)
            .and_then(|v| v.checked_add(bh * 2 - 1))
            .expect("block_center_y overflow");

        for (idx, &(cbsize, cmode, _ibc, r0, r1, _mv0, _mv1, part)) in cells.iter().enumerate() {
            assert!(
                usize::from(cbsize) < BLOCK_SIZES_ALL,
                "cell[{idx}] invalid bsize {cbsize}"
            );
            assert!(cmode < MB_MODE_COUNT, "cell[{idx}] invalid mode {cmode}");
            assert!(
                (-1..8).contains(&r0),
                "cell[{idx}] invalid ref_frame[0] {r0}"
            );
            assert!(
                (-1..8).contains(&r1),
                "cell[{idx}] invalid ref_frame[1] {r1}"
            );
            assert!(
                part < PARTITION_TYPES,
                "cell[{idx}] invalid partition {part}"
            );
        }

        assert!(!ref_frames.is_empty(), "ref_frames must not be empty");
        assert!(
            ref_frames.len() <= MODE_CTX_REF_FRAMES,
            "tot_refs {} exceeds MODE_CTX_REF_FRAMES",
            ref_frames.len()
        );
        let mut seen_refs = 0u32;
        for &rf in ref_frames {
            if env.use_ref_frame_mvs {
                assert!(
                    (1..MODE_CTX_REF_FRAMES as i8).contains(&rf),
                    "invalid inter ref_frame {rf} for MFMV"
                );
            } else {
                assert!(
                    (0..MODE_CTX_REF_FRAMES as i8).contains(&rf),
                    "invalid ref_frame {rf}"
                );
            }
            let bit = 1u32 << (rf as u32);
            assert_eq!(seen_refs & bit, 0, "duplicate ref_frame {rf}");
            seen_refs |= bit;
        }
        if env.symmetric_refs && env.use_ref_frame_mvs {
            assert_eq!(
                ref_frames,
                &[1, 5, 8],
                "symmetric_refs requires [LAST_FRAME, BWDREF_FRAME, LAST_BWD_FRAME]"
            );
        }

        let active_refs = active_ref_mask(ref_frames);
        for (rt, &wm) in env.gm_wmtype.iter().enumerate() {
            let is_active = rt > 0 && (active_refs & (1u8 << (rt as u32))) != 0;
            validate_gm_for_block(
                rt,
                wm,
                &env.gm_wmmat[rt],
                env.allow_high_precision_mv,
                bx,
                by,
                is_active,
            );
        }
        if env.enable_order_hint {
            assert!(
                (1..=8).contains(&env.order_hint_bits),
                "invalid order_hint_bits={} with order hints enabled",
                env.order_hint_bits
            );
            let limit = 1i32 << env.order_hint_bits;
            assert!(
                (0..limit).contains(&env.cur_order_hint),
                "cur_order_hint={} outside 0..{limit}",
                env.cur_order_hint
            );
            for rt in 1..=7usize {
                assert!(
                    (0..limit).contains(&env.ref_order_hint[rt]),
                    "ref_order_hint[{rt}]={} outside 0..{limit}",
                    env.ref_order_hint[rt]
                );
            }
        } else {
            assert!(
                (0..=8).contains(&env.order_hint_bits),
                "invalid order_hint_bits={}",
                env.order_hint_bits
            );
        }

        assert!(
            tpl.len() <= (i32::MAX as usize) / 2,
            "packed tpl len exceeds i32::MAX: {}",
            tpl.len()
        );
        if env.use_ref_frame_mvs {
            assert!(
                env.mi_stride_full >= 2 && env.mi_stride_full >= tce,
                "invalid mi_stride_full={} for tce={tce}",
                env.mi_stride_full
            );
            let tpl_stride = (env.mi_stride_full >> 1) as usize;
            let max_r = ((tre - 1) >> 1) as usize;
            let max_c = ((tce - 1) >> 1) as usize;
            let required = max_r
                .checked_mul(tpl_stride)
                .and_then(|v| v.checked_add(max_c + 1))
                .expect("tpl len overflow");
            assert!(
                tpl.len() >= required,
                "tpl len {} < required {} for tile ({trs},{tre},{tcs},{tce}) stride={tpl_stride}",
                tpl.len(),
                required
            );
            let max_abs_num = if env.enable_order_hint {
                (1..=7usize)
                    .filter(|&rt| (active_refs & (1u8 << (rt as u32))) != 0)
                    .map(|rt| {
                        i64::from(relative_dist_c(
                            env.order_hint_bits,
                            env.cur_order_hint,
                            env.ref_order_hint[rt],
                        ))
                        .abs()
                        .min(31)
                    })
                    .max()
                    .unwrap_or(0)
            } else {
                0
            };
            if max_abs_num > 0 {
                let bound = i64::from(i32::MAX) - 8192;
                for (idx, &(mfmv0_as_int, off)) in tpl.iter().enumerate() {
                    if mfmv0_as_int == INVALID_MV_INT {
                        continue;
                    }
                    let mv_x = i64::from((mfmv0_as_int as u16) as i16);
                    let mv_y = i64::from(((mfmv0_as_int >> 16) as u16) as i16);
                    let den = usize::from(off).min(31);
                    let scale = max_abs_num * DIV_MULT[den];
                    assert!(
                        (mv_x * scale).abs() <= bound && (mv_y * scale).abs() <= bound,
                        "tpl[{idx}] mv=({mv_x},{mv_y}) off={off} max_num={max_abs_num} overflows C get_mv_projection"
                    );
                }
            }
        }

        Self {
            cells,
            grid_rows,
            grid_cols,
            mi_pos,
            bsize_cur,
            mi_dims,
            tile,
            sb_size_is_128,
            ref_frames,
            tpl,
            env,
        }
    }

    /// Invoke C `setup_ref_mv_list` over the validated fixture and return one
    /// entry per reference in `ref_frames`.
    pub fn run(&self) -> Vec<InterMvpTableEntry> {
        let packed = pack_inter_cells(self.cells);
        let ref_frames_i32: Vec<i32> = self.ref_frames.iter().map(|&rf| i32::from(rf)).collect();
        let tpl_packed: Vec<i32> = self
            .tpl
            .iter()
            .flat_map(|&(mfmv0, off)| [mfmv0 as i32, i32::from(off)])
            .collect();
        let gm_wmmat_flat: Vec<i32> = self.env.gm_wmmat.iter().flat_map(|r| *r).collect();

        let n = self.ref_frames.len();
        let mut counts_out = vec![0u8; n];
        let mut stacks_out = vec![0i32; n * 24];
        let mut mode_ctxs_out = vec![0i32; n];
        let rc = unsafe {
            ref_setup_ref_mv_list_inter_multi(
                packed.as_ptr(),
                self.grid_rows as i32,
                self.grid_cols as i32,
                self.mi_pos.0,
                self.mi_pos.1,
                self.bsize_cur as i32,
                self.mi_dims.0,
                self.mi_dims.1,
                self.tile.0,
                self.tile.1,
                self.tile.2,
                self.tile.3,
                i32::from(self.sb_size_is_128),
                ref_frames_i32.as_ptr(),
                n as i32,
                self.env.gm_wmtype.as_ptr(),
                gm_wmmat_flat.as_ptr(),
                self.env.ref_frame_sign_bias.as_ptr(),
                i32::from(self.env.allow_high_precision_mv),
                i32::from(self.env.force_integer_mv),
                i32::from(self.env.use_ref_frame_mvs),
                i32::from(self.env.enable_order_hint),
                self.env.order_hint_bits,
                self.env.cur_order_hint,
                self.env.ref_order_hint.as_ptr(),
                tpl_packed.as_ptr(),
                self.tpl.len() as i32,
                self.env.mi_stride_full,
                i32::from(self.env.sb64_sq_no4xn_geom),
                i32::from(self.env.symmetric_refs),
                counts_out.as_mut_ptr(),
                stacks_out.as_mut_ptr(),
                mode_ctxs_out.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0, "ref_setup_ref_mv_list_inter_multi failed: rc={rc}");
        (0..n)
            .map(|r| InterMvpTableEntry {
                count: counts_out[r],
                stack: unpack_stack(&stacks_out[r * 24..(r + 1) * 24]),
                mode_context: mode_ctxs_out[r] as i16,
            })
            .collect()
    }
}

fn pack_inter_cells(cells: &[InterMvpCell]) -> Vec<i32> {
    cells
        .iter()
        .flat_map(|&(bsize, mode, ibc, r0, r1, mv0, mv1, part)| {
            [
                i32::from(bsize),
                i32::from(mode),
                i32::from(ibc),
                i32::from(r0),
                i32::from(r1),
                mv0 as i32,
                mv1 as i32,
                i32::from(part),
            ]
        })
        .collect()
}

fn unpack_stack(raw: &[i32]) -> [(u32, u32, i32); 8] {
    let mut stack = [(0u32, 0u32, 0i32); 8];
    for (i, slot) in stack.iter_mut().enumerate() {
        *slot = (raw[i * 3] as u32, raw[i * 3 + 1] as u32, raw[i * 3 + 2]);
    }
    stack
}

/// The result of the C `setup_ref_mv_list` (general ref frame) +
/// `svt_av1_find_best_ref_mvs_from_stack` chain.
pub struct InterMvpResult {
    pub count: u8,
    /// All 8 raw stack slots `(this_mv_as_int, comp_mv_as_int, weight)`.
    pub stack: [(u32, u32, i32); 8],
    pub mode_context: i16,
    pub nearest: u32,
    pub near: u32,
    /// C's `Mv mv_ref0[64]` scratch after the MFMV walk.
    pub mv_ref0: [u32; 64],
}

/// Reference `setup_ref_mv_list` (adaptive_mv_pred.c:651, EXPORTED) for an
/// arbitrary `ref_frame` type on a packed inter mode-info grid, with the
/// temporal-MVP block live when `env.use_ref_frame_mvs`.
#[allow(clippy::too_many_arguments)]
pub fn setup_ref_mv_list_inter(
    cells: &[InterMvpCell],
    grid_rows: usize,
    grid_cols: usize,
    mi_pos: (i32, i32),
    bsize_cur: usize,
    mi_dims: (i32, i32),
    tile: (i32, i32, i32, i32),
    sb_size_is_128: bool,
    ref_frame: i8,
    tpl: &[TplCell],
    env: &InterMvpEnvC,
) -> InterMvpResult {
    let mut scratch = [0u32; 64];
    setup_ref_mv_list_inter_seeded(
        cells,
        grid_rows,
        grid_cols,
        mi_pos,
        bsize_cur,
        mi_dims,
        tile,
        sb_size_is_128,
        ref_frame,
        tpl,
        env,
        &mut scratch,
    )
}

/// [`setup_ref_mv_list_inter`] with C's `Mv mv_ref0[64]` scratch passed IN
/// and OUT.
///
/// `svt_aom_generate_av1_mvp_table` keeps ONE such array across its whole
/// `ref_frames` loop (adaptive_mv_pred.c:1336) and the `symteric_refs`
/// shortcut reads back what an earlier ref's pass stored there, so driving
/// the refs one at a time with a fresh scratch is a DIFFERENT computation.
/// This entry point is what lets a test reproduce the loop faithfully.
#[allow(clippy::too_many_arguments)]
pub fn setup_ref_mv_list_inter_seeded(
    cells: &[InterMvpCell],
    grid_rows: usize,
    grid_cols: usize,
    mi_pos: (i32, i32),
    bsize_cur: usize,
    mi_dims: (i32, i32),
    tile: (i32, i32, i32, i32),
    sb_size_is_128: bool,
    ref_frame: i8,
    tpl: &[TplCell],
    env: &InterMvpEnvC,
    mv_ref0: &mut [u32; 64],
) -> InterMvpResult {
    assert_eq!(cells.len(), grid_rows * grid_cols);
    let packed = pack_inter_cells(cells);
    let tpl_packed: Vec<i32> = tpl
        .iter()
        .flat_map(|&(mfmv0, off)| [mfmv0 as i32, i32::from(off)])
        .collect();
    let gm_wmmat_flat: Vec<i32> = env.gm_wmmat.iter().flat_map(|r| *r).collect();

    let mut stack_out = [0i32; 24];
    let mut mode_ctx = 0i32;
    let (mut nearest, mut near) = (0u32, 0u32);
    let count = unsafe {
        ref_setup_ref_mv_list_inter(
            packed.as_ptr(),
            grid_rows as i32,
            grid_cols as i32,
            mi_pos.0,
            mi_pos.1,
            bsize_cur as i32,
            mi_dims.0,
            mi_dims.1,
            tile.0,
            tile.1,
            tile.2,
            tile.3,
            i32::from(sb_size_is_128),
            i32::from(ref_frame),
            env.gm_wmtype.as_ptr(),
            gm_wmmat_flat.as_ptr(),
            env.ref_frame_sign_bias.as_ptr(),
            i32::from(env.allow_high_precision_mv),
            i32::from(env.force_integer_mv),
            i32::from(env.use_ref_frame_mvs),
            i32::from(env.enable_order_hint),
            env.order_hint_bits,
            env.cur_order_hint,
            env.ref_order_hint.as_ptr(),
            tpl_packed.as_ptr(),
            tpl.len() as i32,
            env.mi_stride_full,
            i32::from(env.sb64_sq_no4xn_geom),
            i32::from(env.symmetric_refs),
            stack_out.as_mut_ptr(),
            &mut mode_ctx,
            &mut nearest,
            &mut near,
            mv_ref0.as_mut_ptr(),
        )
    };
    InterMvpResult {
        count: count as u8,
        stack: unpack_stack(&stack_out),
        mode_context: mode_ctx as i16,
        nearest,
        near,
        mv_ref0: *mv_ref0,
    }
}

/// Reference `svt_aom_gm_get_motion_vector_enc` (adaptive_mv_pred.c:983,
/// EXPORTED). Returns the MV packed as `as_int`.
pub fn gm_get_motion_vector_enc(
    wmtype: i32,
    wmmat: &[i32; 6],
    allow_hp: bool,
    bsize: usize,
    mi_col: i32,
    mi_row: i32,
    is_integer: bool,
) -> u32 {
    unsafe {
        ref_gm_get_motion_vector_enc(
            wmtype,
            wmmat.as_ptr(),
            i32::from(allow_hp),
            bsize as i32,
            mi_col,
            mi_row,
            i32::from(is_integer),
        )
    }
}

/// Reference `svt_aom_get_av1_mv_pred_drl` (adaptive_mv_pred.c:1407,
/// EXPORTED).
///
/// `io` is `[nearest0, nearest1, near0, near1, ref_mv0, ref_mv1]` as
/// `as_int`, in AND out — C leaves some of them untouched on some
/// branches, so the caller's incoming values are load-bearing.
pub fn get_av1_mv_pred_drl(
    stack: &[(u32, u32, i32); 8],
    refmv_count: u8,
    ref_frame: i8,
    is_compound: bool,
    mode: u8,
    drl_index: u8,
    io: &mut [u32; 6],
) {
    let mut packed = [0i32; 24];
    for (i, &(this, comp, w)) in stack.iter().enumerate() {
        packed[i * 3] = this as i32;
        packed[i * 3 + 1] = comp as i32;
        packed[i * 3 + 2] = w;
    }
    unsafe {
        ref_get_av1_mv_pred_drl(
            packed.as_ptr(),
            i32::from(refmv_count),
            i32::from(ref_frame),
            i32::from(is_compound),
            i32::from(mode),
            i32::from(drl_index),
            io.as_mut_ptr(),
        );
    }
}

unsafe extern "C" {
    fn ref_mode_context_analyzer(mode_context: i32, rf0: i32, rf1: i32) -> i32;
    fn ref_count_overlappable_neighbors(
        cells: *const i32,
        grid_rows: i32,
        grid_cols: i32,
        mi_row: i32,
        mi_col: i32,
        bsize_cur: i32,
        mi_rows: i32,
        mi_cols: i32,
        tile_row_start: i32,
        tile_row_end: i32,
        tile_col_start: i32,
        tile_col_end: i32,
    ) -> i32;
}

/// Reference `svt_aom_mode_context_analyzer` (inter_prediction.c:2565,
/// EXPORTED).
pub fn mode_context_analyzer(mode_context: i16, rf: [i8; 2]) -> i16 {
    unsafe {
        ref_mode_context_analyzer(i32::from(mode_context), i32::from(rf[0]), i32::from(rf[1]))
            as i16
    }
}

/// Reference `svt_av1_count_overlappable_neighbors` (adaptive_mv_pred.c:1893,
/// EXPORTED). Returns `blk_ptr->overlappable_neighbors`.
#[allow(clippy::too_many_arguments)]
pub fn count_overlappable_neighbors(
    cells: &[InterMvpCell],
    grid_rows: usize,
    grid_cols: usize,
    mi_pos: (i32, i32),
    bsize_cur: usize,
    mi_dims: (i32, i32),
    tile: (i32, i32, i32, i32),
) -> u32 {
    assert_eq!(cells.len(), grid_rows * grid_cols);
    let packed = pack_inter_cells(cells);
    let out = unsafe {
        ref_count_overlappable_neighbors(
            packed.as_ptr(),
            grid_rows as i32,
            grid_cols as i32,
            mi_pos.0,
            mi_pos.1,
            bsize_cur as i32,
            mi_dims.0,
            mi_dims.1,
            tile.0,
            tile.1,
            tile.2,
            tile.3,
        )
    };
    out as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_env() -> InterMvpEnvC {
        InterMvpEnvC {
            gm_wmtype: [0; 8],
            gm_wmmat: [[0; 6]; 8],
            ref_frame_sign_bias: [0; 8],
            allow_high_precision_mv: false,
            force_integer_mv: false,
            use_ref_frame_mvs: true,
            enable_order_hint: true,
            order_hint_bits: 5,
            cur_order_hint: 17,
            ref_order_hint: [0; 8],
            mi_stride_full: 16,
            sb64_sq_no4xn_geom: false,
            symmetric_refs: true,
        }
    }

    fn valid_grid() -> (Vec<InterMvpCell>, Vec<TplCell>) {
        // 17x17 backing grid provides +1 sentinel row/col beyond (16, 16) mi_dims.
        let cells = vec![(0, 13, false, 1, -1, 0, 0, 0); 17 * 17];
        let tpl = vec![(0u32, 1u8); 8 * 8];
        (cells, tpl)
    }

    #[test]
    fn multi_fixture_accepts_valid_inputs() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let res = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        )
        .run();
        assert_eq!(res.len(), 3);
    }

    #[test]
    fn multi_fixture_concurrent_runs_are_race_free() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let barrier = std::sync::Barrier::new(4);
        let results: Vec<Vec<InterMvpTableEntry>> = std::thread::scope(|s| {
            (0..4)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        InterMvpMultiFixture::new(
                            &cells,
                            17,
                            17,
                            (4, 4),
                            3,
                            (16, 16),
                            (0, 16, 0, 16),
                            false,
                            &[1, 5, 8],
                            &tpl,
                            &env,
                        )
                        .run()
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });
        assert_eq!(results[0].len(), 3);
        for res in &results[1..] {
            assert_eq!(res, &results[0]);
        }
    }

    #[test]
    fn multi_fixture_accepts_compound_ids_24_to_28() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.symmetric_refs = false;
        let res = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (4, 4),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[24, 25, 26, 27, 28],
            &tpl,
            &env,
        )
        .run();
        assert_eq!(res.len(), 5);
    }

    #[test]
    #[should_panic(expected = "ROTZOOM")]
    fn multi_fixture_validates_compound_id_24_gm() {
        // ID 24 maps to [LAST2_FRAME (2), LAST3_FRAME (3)].
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.symmetric_refs = false;
        env.gm_wmtype[3] = 2;
        env.gm_wmmat[3][2] = 1 << 16;
        env.gm_wmmat[3][5] = (1 << 16) + 1;
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (4, 4),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[24],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "overflows C get_mv_projection")]
    fn multi_fixture_validates_compound_id_28_tpl_projection() {
        // ID 28 maps to [ALTREF2_FRAME (6), ALTREF_FRAME (7)] (not old [3, 4]).
        let (cells, mut tpl) = valid_grid();
        let mut env = valid_env();
        env.symmetric_refs = false;
        env.cur_order_hint = 17;
        env.ref_order_hint = [17; 8];
        env.ref_order_hint[6] = 0; // active component: distance 15 -> overflow (ref 3/4 stay distance 0)
        let huge_mv = ((i16::MAX as u16 as u32) << 16) | (i16::MAX as u16 as u32);
        tpl[0] = (huge_mv, 1);
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (4, 4),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[28],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "bsize_cur")]
    fn multi_fixture_rejects_invalid_bsize() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            BLOCK_SIZES_ALL,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "for C neighbor scans")]
    fn multi_fixture_rejects_unpadded_grid() {
        let cells = vec![(0, 13, false, 1, -1, 0, 0, 0); 15 * 16];
        let tpl = vec![(0u32, 1u8); 8 * 8];
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            15,
            16,
            (14, 0),
            2, // 8x4 block on odd height without bottom/right sentinel
            (15, 16),
            (0, 15, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "mi_row + bh overflow")]
    fn multi_fixture_rejects_wrapping_mi_pos() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (i32::MAX - 1, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "outside tile")]
    fn multi_fixture_rejects_oob_mi_pos() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (15, 0),
            3, // 8x8 = 2x2 MI
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "invalid bsize")]
    fn multi_fixture_rejects_invalid_cell_bsize() {
        let (mut cells, tpl) = valid_grid();
        cells[0].0 = 22;
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "invalid ref_frame[0]")]
    fn multi_fixture_rejects_invalid_cell_ref() {
        let (mut cells, tpl) = valid_grid();
        cells[0].3 = 8;
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "duplicate ref_frame")]
    fn multi_fixture_rejects_duplicate_ref() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.symmetric_refs = false;
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 1],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "symmetric_refs requires")]
    fn multi_fixture_rejects_invalid_symmetric_refs() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 2],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "sb64_sq_no4xn_geom requires")]
    fn multi_fixture_rejects_sb64_geom_on_sb128() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.sb64_sq_no4xn_geom = true;
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            true,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "cur_order_hint")]
    fn multi_fixture_rejects_oob_order_hint() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.cur_order_hint = 32; // >= 1 << 5
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "non-even translation")]
    fn multi_fixture_rejects_odd_translation_without_hp() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.allow_high_precision_mv = false;
        env.gm_wmtype[1] = 1;
        env.gm_wmmat[1][0] = 1 << 13; // 1 HP unit
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "ROTZOOM")]
    fn multi_fixture_rejects_invalid_rotzoom() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.gm_wmtype[1] = 2;
        env.gm_wmmat[1][2] = 1 << 16;
        env.gm_wmmat[1][5] = (1 << 16) + 1;
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "gm xc signed overflow")]
    fn multi_fixture_rejects_gm_affine_overflow() {
        let (cells, tpl) = valid_grid();
        let mut env = valid_env();
        env.gm_wmtype[1] = 3;
        env.gm_wmmat[1][0] = i32::MAX;
        env.gm_wmmat[1][2] = 1 << 17;
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (4, 4),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "tpl len")]
    fn multi_fixture_rejects_undersized_tpl() {
        let (cells, _tpl) = valid_grid();
        let env = valid_env();
        let short_tpl = vec![(0u32, 1u8); 10];
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &short_tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "overflows C get_mv_projection")]
    fn multi_fixture_rejects_overflowing_tpl_mv() {
        let (cells, mut tpl) = valid_grid();
        let env = valid_env(); // cur_order_hint = 17, ref_order_hint[1] = 0 => max_num = 15
        let huge_mv = ((i16::MAX as u16 as u32) << 16) | (i16::MAX as u16 as u32);
        tpl[0] = (huge_mv, 1); // den=1 -> div_mult[1]=16384 -> > i32::MAX
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (16, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }

    #[test]
    #[should_panic(expected = "invalid mi_dims")]
    fn multi_fixture_rejects_oversized_mi_dims() {
        let (cells, tpl) = valid_grid();
        let env = valid_env();
        let _ = InterMvpMultiFixture::new(
            &cells,
            17,
            17,
            (0, 0),
            3,
            (MAX_MI_DIM + 1, 16),
            (0, 16, 0, 16),
            false,
            &[1, 5, 8],
            &tpl,
            &env,
        );
    }
}
