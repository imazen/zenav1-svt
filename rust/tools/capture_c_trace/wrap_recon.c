/*
 * wrap_recon.c — ld --wrap interceptor that dumps C's PRE-DEBLOCK recon
 * distortion, so a real-content divergence can be attributed to the right
 * side of the encoder.
 *
 * WHY THIS EXISTS
 * ---------------
 * On real content the frame header's `loop_filter_level` diverges from C on
 * most M2/M3 cells, and the tile's first divergence is a Wiener-tap bit in
 * SB0's loop-restoration syntax. Both are POST-recon searches, and the
 * encoder's chain is
 *
 *   mode decision -> recon -> LF search -> CDEF search -> LR search
 *
 * so a divergence at LF/CDEF/LR is consistent with EITHER a bug in those
 * searches OR a recon that already differs (which would mean the real root is
 * mode decision). Reading the bitstream cannot separate the two: the per-SB LR
 * syntax is written BEFORE the partition symbol, so a mode-decision divergence
 * and a filter-search divergence BOTH surface first as a low tile-op flip.
 * Source-to-source inspection has shown `search_filter_level` is faithful to
 * C line-for-line, which makes its INPUT the open question.
 *
 * `ss_err[0]` is the discriminator. The search always evaluates it (filt_mid
 * starts at 0 for a KEY frame, so the first `try_filter_frame` runs at level
 * 0), and at level 0 the deblocker is a no-op — so ss_err[0] is exactly
 * SSE(source, UNFILTERED recon), with no filtering and no geometry involved.
 *   * C's ss_err[0] != the port's  => the recon already differs => the root is
 *     mode decision, and the LF/LR divergences are downstream symptoms.
 *   * They match                   => the recon agrees and the root is in the
 *     filter searches themselves.
 *
 * NOTE (evidence tier): equal SSE is strong evidence of an equal recon, not
 * proof — SSE is a summary statistic and two different planes can share one.
 * A MISMATCH, however, is proof of a differing recon. This tool is built to
 * answer the mismatch direction decisively; treat a match as "consistent with
 * identical" and confirm any recon-identity claim per-plane before relying on
 * it.
 *
 * WHY WRAP `svt_av1_loop_filter_init`
 * -----------------------------------
 * dlf_process.c:99-102 runs
 *     svt_aom_get_recon_pic(pcs, &recon_buffer, is_16bit);
 *     svt_av1_loop_filter_init(pcs);
 *     svt_av1_pick_filter_level(..., LPF_PICK_FROM_FULL_IMAGE);
 * so at loop_filter_init the recon is final and NOT yet deblocked — precisely
 * the state whose SSE the search's first trial measures. It is a cross-TU call
 * (declared deblocking_filter.h:40, defined deblocking_filter.c:84), which is
 * what makes it reachable by --wrap at all: `try_filter_frame` calls
 * `picture_sse_calculations` INSIDE deblocking_filter.c, and an intra-TU call
 * is bound direct by the compiler and cannot be wrapped.
 *
 * We report by calling C's own `picture_sse_calculations` (deblocking_filter.h
 * :53) rather than reimplementing it, so the number is definitionally the one
 * the search uses (same aligned dims, same distortion kernel, same source pic).
 *
 * The C tree stays PRISTINE: this is a link-time interposer in the harness, not
 * an edit to Source/.
 *
 * Output (appended to $SVT_RECON_OUT; pure pass-through when unset):
 *   RECON_SSE call=<n> plane=<p> sse=<v>
 * `call` distinguishes the dlf_process invocation from enc_dec_process.c:3401,
 * which also calls loop_filter_init on the sb_based_dlf path.
 *
 * Additionally, if $SVT_RECON_BIN is set, call 0's planes are written raw to
 * <$SVT_RECON_BIN>.p<plane> as tightly-packed rows (stride removed). That is
 * the SSE probe's strict superset: it localizes the FIRST DIFFERING PIXEL, and
 * hence the first divergent superblock/block, instead of only proving that
 * some pixel differs. Safe because `buffer[plane]` already points at the
 * picture origin (pic_buffer_desc.h:37: "Buffer Ptrs point to the start of the
 * picture. If there are borders, the left and above borders will be accessed
 * using a negative offset"), so a row is buffer[p] + r*stride[p] and maps
 * directly onto the port's tightly-packed recon[r*w + c].
 */
#include "wrap_fired.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "common_utils.h"
#include "deblocking_filter.h"
#include "enc_inter_prediction.h"
#include "pcs.h"

#include "coding_loop.h"
#include "inv_transforms.h"
#include "md_process.h"

/* ---- per-oracle C API bridges (rust/oracles/oracles.tsv `driver_defs`) ----
 * ZEN_ORACLE_NO_MDS0_DIST_TYPE: `Mds0Ctrls.mds0_dist_type` is an svt-av1-hdr
 *   field (absent from pristine v4.2.0); the dump prints -1 there.
 * ZEN_ORACLE_MV_BY_VALUE: Ghost Robot's `svt_aom_mv_err_cost` takes `Mv` by
 *   value and `MV_COST_PARAMS.ref_mv` is an `Mv`, not a pointer. */
#ifdef ZEN_ORACLE_NO_MDS0_DIST_TYPE
#define ZEN_MDS0_DIST_TYPE(ctx) (-1)
#else
#define ZEN_MDS0_DIST_TYPE(ctx) ((int)(ctx)->mds0_ctrls.mds0_dist_type)
#endif
#ifdef ZEN_ORACLE_MV_BY_VALUE
#define ZEN_MV_ARG(mv) (mv)
#define ZEN_MV_FIELD(mv, f) ((mv).f)
#else
#define ZEN_MV_ARG(mv) (&(mv))
#define ZEN_MV_FIELD(mv, f) ((mv)->f)
#endif
#include "me_context.h"
#include "motion_estimation.h"
#include "mcomp.h"
#include "rc_process.h"
#include "global_me.h"
#include "global_me_cost.h"
#include "enc_warped_motion.h"
#include "inter_prediction.h"

/* `svt_aom_get_comp_group_idx_context_enc` (entropy_coding.c:80) is
 * non-static but has no header declaration — the IFCOST compound-fields
 * dump needs the same ctx C's get_compound_mode_rate just used. */
int svt_aom_get_comp_group_idx_context_enc(const MacroBlockD* xd);

void __real_svt_av1_loop_filter_init(PictureControlSet* pcs);
void __real_svt_av1_loop_filter_frame(EbPictureBufferDesc* frame_buffer, PictureControlSet* pcs, int32_t plane_start,
                                      int32_t plane_end);

/* ---- partition-tree interposer -----------------------------------------
 * svt_aom_pick_partition (coding_loop.h:34, defined product_coding_loop.c:11549)
 * is the depth-recursion entry, but it recurses via test_split_partition ->
 * svt_aom_pick_partition INTRA-TU (product_coding_loop.c:11362), so --wrap only
 * catches the CROSS-TU top-level SB-root call from enc_dec_process.c:3239/3342.
 * That is enough: after the root returns, the ENTIRE pc_tree is populated with
 * each node's CHOSEN partition and winning rd_cost, so we walk it here. This is
 * the C-side analogue of the port's SVTAV1_NSQDBG "TS ... chose=parent/split"
 * dump: it reveals whether C keeps a block (partition != SPLIT) where the port
 * splits it, i.e. the first partition-structure flip. Env: SVT_PICKPART_OUT.
 * Recurses only into the winning SPLIT path (the fully-searched, populated one).
 */
bool __real_svt_aom_pick_partition(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx,
                                   MdScan* mds, PC_TREE* pc_tree, int mi_row, int mi_col);

/* Final blocks per shape (Part enum order: N,H,V,H4,V4,HA,HB,VA,VB). */
static const int shape_nblk[PART_S] = {1, 2, 2, 4, 4, 3, 3, 3, 3};

static void dump_pc_tree(FILE* f, const PC_TREE* t) {
    if (!t)
        return;
    fprintf(f, "PICKPART mi=(%d,%d) bsize=%d partition=%d rd=%lld valid=%d\n", t->mi_row, t->mi_col, (int)t->bsize,
            (int)t->partition, (long long)t->rdc.rd_cost, (int)t->rdc.valid);
    /* The PART_N (square NONE) evaluation exists for every TESTED node even
     * when SPLIT wins — it feeds the skip-sub-depth cond1 gate (quad-dist
     * std-dev + nz%), so dump it for direct comparison with the port's BLK
     * records at non-chosen nodes too. */
    if (t->tested_blk[PART_N][0] && t->block_data[PART_N][0]) {
        const BlkStruct* n = t->block_data[PART_N][0];
        fprintf(f,
                "CSQ mi=(%d,%d) bsize=%d cost=%llu mode=%d uv=%d txd=%d nz=%u mv=[%d,%d|%d,%d] rf=[%d,%d] ye=[%u,%u,%u,%u] dcq=[%u,%u,%u,%u]"
                " ady=%d aduv=%d rate=%llu dist=%llu\n",
                t->mi_row, t->mi_col, (int)t->bsize, (unsigned long long)n->cost, (int)n->block_mi.mode,
                (int)n->block_mi.uv_mode, (int)n->block_mi.tx_depth, (unsigned)n->cnt_nz_coeff,
                (int)n->block_mi.mv[0].y, (int)n->block_mi.mv[0].x,
                (int)n->block_mi.mv[1].y, (int)n->block_mi.mv[1].x,
                (int)n->block_mi.ref_frame[0], (int)n->block_mi.ref_frame[1], n->eob.y[0],
                n->eob.y[1], n->eob.y[2], n->eob.y[3], (unsigned)n->quant_dc.y[0], (unsigned)n->quant_dc.y[1],
                (unsigned)n->quant_dc.y[2], (unsigned)n->quant_dc.y[3], (int)n->block_mi.angle_delta[0],
                (int)n->block_mi.angle_delta[1], (unsigned long long)n->total_rate, (unsigned long long)n->full_dist);
    }
    /* All TESTED NSQ shapes at this node (bd10 partition-flip drill): the
     * chosen-path dump only shows the winner, but a partition flip needs the
     * cost C assigned to the REJECTED shapes too (e.g. VERT when C keeps NONE).
     * Dump each tested shape's per-sub-block cost/mode + its cost sum. */
    for (int sh = 1; sh < PART_S; ++sh) {
        if (!t->tested_blk[sh][0] || !t->block_data[sh][0])
            continue;
        unsigned long long csum = 0;
        int                nb = shape_nblk[sh], ok = 1;
        for (int nsi = 0; nsi < nb; ++nsi) {
            const BlkStruct* b = t->block_data[sh][nsi];
            if (!b) {
                ok = 0;
                break;
            }
            csum += (unsigned long long)b->cost;
            fprintf(f, "CNSQ mi=(%d,%d) bsize=%d shape=%d nsi=%d cost=%llu mode=%d uv=%d txd=%d rate=%llu dist=%llu\n",
                    t->mi_row, t->mi_col, (int)t->bsize, sh, nsi, (unsigned long long)b->cost, (int)b->block_mi.mode,
                    (int)b->block_mi.uv_mode, (int)b->block_mi.tx_depth, (unsigned long long)b->total_rate,
                    (unsigned long long)b->full_dist);
        }
        if (ok)
            fprintf(f, "CNSQSUM mi=(%d,%d) bsize=%d shape=%d nblk=%d costsum=%llu\n", t->mi_row, t->mi_col,
                    (int)t->bsize, sh, nb, csum);
    }
    if (t->partition == PARTITION_SPLIT) {
        for (int i = 0; i < 4; ++i)
            dump_pc_tree(f, t->split[i]);
        return;
    }
    /* Chosen non-split shape: dump each final block's decided modes so a mode/
     * tx flip is visible without extra instrumentation. Geometry via C's own
     * partition_mi_offset (common_utils.h:239). */
    const Part shape = from_part_to_shape[t->partition];
    for (int nsi = 0; nsi < shape_nblk[shape]; ++nsi) {
        int              mi_row = t->mi_row, mi_col = t->mi_col;
        const BlockSize  sb     = partition_mi_offset(t->bsize, shape, nsi, &mi_row, &mi_col);
        const BlkStruct* b      = t->block_data[shape][nsi];
        if (!b)
            continue;
        fprintf(f,
                "CLEAF mi=(%d,%d) bsize=%d shape=%d nsi=%d mode=%d uv=%d txd=%d ady=%d aduv=%d"
                " txt=[%d,%d,%d,%d] ye=[%u,%u,%u,%u] ue=%u ve=%u\n",
                mi_row, mi_col, (int)sb, (int)shape, nsi, (int)b->block_mi.mode, (int)b->block_mi.uv_mode,
                (int)b->block_mi.tx_depth, (int)b->block_mi.angle_delta[0], (int)b->block_mi.angle_delta[1],
                (int)b->tx_type[0], (int)b->tx_type[1], (int)b->tx_type[2], (int)b->tx_type[3], b->eob.y[0],
                b->eob.y[1], b->eob.y[2], b->eob.y[3], b->eob.u[0], b->eob.v[0]);
    }
}

/* ---- PD0 partition-tree interposer (2026-09-02) --------------------------
 * `svt_aom_pick_partition_pd0` is PD0's depth recursion and, like its PD1
 * sibling above, recurses INTRA-TU through `test_split_partition_pd0` — so
 * `--wrap` catches only the cross-TU SB-ROOT call from
 * enc_dec_process.c:2989. That is enough, because after the root returns the
 * whole `pc_tree` carries each node's chosen partition and, crucially,
 * `rdc.valid`.
 *
 * `rdc.valid` is the thing this dump exists for. C keeps two states apart that
 * a port can easily merge: a node with no d1 shape to cost
 * (`set_blocks_to_test` zeroes `tot_shapes`) is INVALID when it also cannot
 * split (`init_md_scan`'s `split_flag = sq_size > min_sq_size`), and an
 * invalid child makes its PARENT's split unavailable
 * (product_coding_loop.c:10481) rather than making the parent split. There is
 * no other way to observe that from outside: the final bitstream is PD1's
 * tree, and a byte comparison on a cell whose payload is still open cannot
 * separate the two.
 *
 * Env: SVT_PICKPART0_OUT (file). Pure pass-through when unset.
 * Output, one line per node on the WINNING path:
 *   PICKPART0 poc=<n> islice=<0|1> mi=(row,col) bsize=<n> partition=<n> valid=<0|1> rd=<cost>
 * `partition` is meaningful only when `valid=1`; an invalid node never had one
 * assigned and holds whatever `svt_aom_init_sb_data` left.
 */
bool __real_svt_aom_pick_partition_pd0(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx,
                                       MdScan* mds, PC_TREE* pc_tree, int mi_row, int mi_col);

static void dump_pd0_tree(FILE* f, const PC_TREE* t, unsigned poc, int islice) {
    if (!t) {
        return;
    }
    fprintf(f, "PICKPART0 poc=%u islice=%d mi=(%d,%d) bsize=%d partition=%d valid=%d rd=%lld\n", poc, islice,
            t->mi_row, t->mi_col, (int)t->bsize, (int)t->partition, (int)t->rdc.valid, (long long)t->rdc.rd_cost);
    if (t->rdc.valid && t->partition == PARTITION_SPLIT) {
        for (int i = 0; i < 4; i++) {
            dump_pd0_tree(f, t->split[i], poc, islice);
        }
    }
}

static void dump_pd0_costs(FILE* f, const PC_TREE* t, unsigned poc) {
    if (!t)
        return;
    if (t->tested_blk[PART_N][0] && t->block_data[PART_N][0])
        fprintf(f, "PD0SQ poc=%u mi=(%d,%d) bsize=%d cost=%llu\n", poc, t->mi_row, t->mi_col,
                (int)t->bsize, (unsigned long long)t->block_data[PART_N][0]->cost);
    if (block_size_wide[t->bsize] > 4)
        for (int i = 0; i < 4; ++i)
            dump_pd0_costs(f, t->split[i], poc);
}

int svt_wrap_in_pd0 = 0;
bool __wrap_svt_aom_pick_partition_pd0(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx,
                                       MdScan* mds, PC_TREE* pc_tree, int mi_row, int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_pick_partition_pd0);
    svt_wrap_in_pd0++;
    const bool  r    = __real_svt_aom_pick_partition_pd0(scs, pcs, ctx, mds, pc_tree, mi_row, mi_col);
    svt_wrap_in_pd0--;
    const char* all_path = getenv("SVT_PD0_ALL_OUT");
    if (all_path && *all_path) {
        FILE* all_file = fopen(all_path, "a");
        if (all_file) {
            dump_pd0_costs(all_file, pc_tree, (unsigned)pcs->picture_number);
            fclose(all_file);
        }
    }
    const char* path = getenv("SVT_PICKPART0_OUT");
    if (!path || !*path) {
        return r;
    }
    static FILE* f = NULL;
    if (!f) {
        f = fopen(path, "a");
    }
    if (f) {
        dump_pd0_tree(f, pc_tree, (unsigned)pcs->picture_number, (int)(pcs->slice_type == I_SLICE));
        fflush(f);
    }
    return r;
}

bool __wrap_svt_aom_pick_partition(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx,
                                   MdScan* mds, PC_TREE* pc_tree, int mi_row, int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_pick_partition);
    bool r = __real_svt_aom_pick_partition(scs, pcs, ctx, mds, pc_tree, mi_row, mi_col);
    const char* path = getenv("SVT_PICKPART_OUT");
    /* Dump every SB-root's chosen tree (the cross-TU top-level call fires once
     * per SB). Each node prints its mi, so grep the SB of interest. An optional
     * SVT_PICKPART_MIROW/MICOL pair narrows the dump to one SB root. */
    if (path && *path) {
        const char* mr = getenv("SVT_PICKPART_MIROW");
        const char* mc = getenv("SVT_PICKPART_MICOL");
        if (!mr || !mc || (mi_row == atoi(mr) && mi_col == atoi(mc))) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                dump_pc_tree(f, pc_tree);
                fflush(f);
            }
        }
    }
    return r;
}

/* ---- coeff-rate estimator interposer -----------------------------------
 * svt_av1_cost_coeffs_txb (rd_cost.c:355) is what the port's cost_coeffs_txb
 * transcribes, but it is called ONLY from within rd_cost.c (intra-TU), so the
 * compiler binds it direct and --wrap cannot reach it. Its cross-TU wrapper is
 * svt_aom_txb_estimate_coeff_bits (entropy_coding.h:47, defined rd_cost.c,
 * called from full_loop.c / product_coding_loop.c), which stores the very
 * value cost_coeffs_txb returns into *y_txb_coeff_bits (rd_cost.c:1214). So we
 * wrap THAT and log the per-txb luma coeff RATE.
 *
 * The port dumps its cost_coeffs_txb return per txb (SVTAV1_CCOSTDBG). On the
 * first coding block (0,0) both encoders feed identical qcoeff (no neighbours
 * => flat 128 pred => same residual => quant proven faithful), so calls
 * matched by (eob, txsize, tx_type) MUST return the same rate unless the
 * estimator diverges. This decides whether the M2/M3 partition near-tie flips
 * on RATE (this estimator) or on DISTORTION (the recon). Env: SVT_CCOST_OUT.
 */
EbErrorType __real_svt_aom_txb_estimate_coeff_bits(
    ModeDecisionContext* ctx, uint8_t allow_update_cdf, FRAME_CONTEXT* ec_ctx, PictureControlSet* pcs,
    ModeDecisionCandidateBuffer* cand_bf, uint32_t txb_origin_index, uint32_t txb_chroma_origin_index,
    EbPictureBufferDesc* coeff_buffer_sb, uint32_t y_eob, uint32_t cb_eob, uint32_t cr_eob,
    uint64_t* y_txb_coeff_bits, uint64_t* cb_txb_coeff_bits, uint64_t* cr_txb_coeff_bits, TxSize txsize,
    TxSize txsize_uv, TxType tx_type, TxType tx_type_uv, COMPONENT_TYPE component_type);

EbErrorType __wrap_svt_aom_txb_estimate_coeff_bits(
    ModeDecisionContext* ctx, uint8_t allow_update_cdf, FRAME_CONTEXT* ec_ctx, PictureControlSet* pcs,
    ModeDecisionCandidateBuffer* cand_bf, uint32_t txb_origin_index, uint32_t txb_chroma_origin_index,
    EbPictureBufferDesc* coeff_buffer_sb, uint32_t y_eob, uint32_t cb_eob, uint32_t cr_eob,
    uint64_t* y_txb_coeff_bits, uint64_t* cb_txb_coeff_bits, uint64_t* cr_txb_coeff_bits, TxSize txsize,
    TxSize txsize_uv, TxType tx_type, TxType tx_type_uv, COMPONENT_TYPE component_type) {
    ZEN_WRAP_FIRED(svt_aom_txb_estimate_coeff_bits);
    EbErrorType ret = __real_svt_aom_txb_estimate_coeff_bits(
        ctx, allow_update_cdf, ec_ctx, pcs, cand_bf, txb_origin_index, txb_chroma_origin_index, coeff_buffer_sb, y_eob,
        cb_eob, cr_eob, y_txb_coeff_bits, cb_txb_coeff_bits, cr_txb_coeff_bits, txsize, txsize_uv, tx_type, tx_type_uv,
        component_type);
    /* SVT_CCOEF_OUT + SVT_CCOEF_XY="x,y": dump the FINAL coded coefficient
     * LEVELS at a pinned block. allow_update_cdf==1 marks the encdec
     * CDF-update pass (update_coeff_cdf, coding_loop.c:1543 — reading the
     * final quantized_coeff buffer at coded_area offsets), i.e. exactly
     * the coeffs the pack writes; MD candidate calls pass 0. update_coeff_
     * cdf itself is same-TU with its caller and cannot be --wrap'd — this
     * cross-TU callee sees the same buffer+offsets. Answers "same eob,
     * which LEVELS differ?" (the 1624307 class). One line per txb. */
    const char* cpath = getenv("SVT_CCOEF_OUT");
    const char* cxy   = getenv("SVT_CCOEF_XY");
    if (cpath && *cpath && allow_update_cdf) {
        /* SVT_CCOEF_XY pins ONE block; UNSET dumps EVERY coded txb of the
         * frame in coding order, which is what a whole-frame join against the
         * port's SVTAV1_PACKTREE_COEFF `PCOEF` dump needs. The pinned mode
         * was the only one until 2026-09-01, and it cannot answer "which of
         * the frame's blocks diverges" without knowing the answer first.
         *
         * BEFORE READING A ZERO HERE, GET A POSITIVE CONTROL. This dump's call
         * site is `update_coeff_cdf` (coding_loop.c:1674), gated on
         * `pcs->cdf_ctrl.update_coef`. On the VIDEO arm
         * `svt_aom_get_update_cdf_level_default` returns 0 above M8
         * (enc_mode_config.c:8517-8519) and `set_cdf_controls` case 0 clears
         * `update_coef`, so at preset >= 9 the file comes out EMPTY — which is
         * a silent probe, not "C coded no coefficients". Preset 6 (level 1,
         * nonzero rdoq_level) is the control that shows it fires. */
        int px = -1, py = -1;
        if (cxy && *cxy)
            sscanf(cxy, "%d,%d", &px, &py);
        if (!(cxy && *cxy) || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py)) {
            static FILE* qf = NULL;
            if (!qf)
                qf = fopen(cpath, "w");
            if (qf) {
                const int32_t* qy = ((const int32_t*)coeff_buffer_sb->y_buffer) + txb_origin_index;
                const int32_t* qu = ((const int32_t*)coeff_buffer_sb->u_buffer) + txb_chroma_origin_index;
                const int32_t* qv = ((const int32_t*)coeff_buffer_sb->v_buffer) + txb_chroma_origin_index;
                const int      ny = tx_size_wide[txsize] * tx_size_high[txsize];
                const int      nc = tx_size_wide[txsize_uv] * tx_size_high[txsize_uv];
                fprintf(qf, "CCOEF org=(%u,%u) yeob=%u cbeob=%u creob=%u txt=%d txtuv=%d ynz=[", (unsigned)ctx->blk_org_x,
                        (unsigned)ctx->blk_org_y, y_eob, cb_eob, cr_eob, (int)tx_type, (int)tx_type_uv);
                /* All nonzero (raster_idx:level) pairs, capped — the full
                 * symbol content of the txb in a bounded line. */
                int emitted = 0;
                for (int i = 0; i < ny && emitted < 256; ++i)
                    if (qy[i]) fprintf(qf, "%s%d:%d", emitted++ ? "," : "", i, qy[i]);
                fprintf(qf, "] unz=[");
                emitted = 0;
                for (int i = 0; i < nc && emitted < 64; ++i)
                    if (qu[i]) fprintf(qf, "%s%d:%d", emitted++ ? "," : "", i, qu[i]);
                fprintf(qf, "] vnz=[");
                emitted = 0;
                for (int i = 0; i < nc && emitted < 64; ++i)
                    if (qv[i]) fprintf(qf, "%s%d:%d", emitted++ ? "," : "", i, qv[i]);
                fprintf(qf, "]\n");
                fflush(qf);
            }
        }
    }
    /* SVT_TXBSIM_OUT: per-txb contexts + eobs in coding order — the C-side
     * twin of the port's SVTAV1_TXBSIM lines. */
    const char* tpath = getenv("SVT_TXBSIM_OUT");
    if (tpath && allow_update_cdf) {
        static FILE* tf = NULL;
        if (!tf)
            tf = fopen(tpath, "w");
        if (tf) {
            fprintf(tf,
                    "CTBX sb=%u org=(%u,%u) txs=%d txs_uv=%d y_ctx=%d y_eob=%u cb_ctx=%d cb_eob=%u cr_ctx=%d cr_eob=%u comp=%d\n",
                    (unsigned)ctx->sb_index, (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, (int)txsize,
                    (int)txsize_uv, (int)ctx->luma_txb_skip_context, y_eob, (int)ctx->cb_txb_skip_context, cb_eob,
                    (int)ctx->cr_txb_skip_context, cr_eob, (int)component_type);
            fflush(tf);
        }
    }

    const char* path = getenv("SVT_CCOST_OUT");
    if (!path || !*path || allow_update_cdf)
        return ret;
    /* SVT_CCOST_XY="x,y" pins the dump to ONE block origin (pixels) and lifts
     * the 300-call cap for it, so a block deep in the frame is reachable — the
     * unpinned form caps at 300 calls, which is the first few superblocks
     * (2026-09-05: a depth-1-vs-2 IBC tx-depth flip at (32,368) of a 512x512
     * screenshot was unreachable without it). Pinned lines carry C's
     * `ctx->tx_depth` / `ctx->txb_itr`, which join against the port's
     * SVTAV1_TXT_XY `PTXT ... d=<depth> tx=(x,y)` lines. */
    const char* cost_xy = getenv("SVT_CCOST_XY");
    int         cost_px = -1, cost_py = -1, cost_pinned = 0;
    if (cost_xy && *cost_xy) {
        sscanf(cost_xy, "%d,%d", &cost_px, &cost_py);
        cost_pinned = 1;
        if ((int)ctx->blk_org_x != cost_px || (int)ctx->blk_org_y != cost_py)
            return ret;
    }
    static int   nlog = 0;
    static FILE* cf   = NULL;
    if (nlog == 0)
        cf = fopen(path, "w");
    if (cf && (cost_pinned || nlog < 300)) {
        if (y_eob > 0 && y_txb_coeff_bits)
            fprintf(cf, "CCOST i=%d plane=0 txs=%d txt=%d eob=%u cost=%llu d=%d txb=%d\n", nlog, (int)txsize,
                    (int)tx_type, y_eob, (unsigned long long)*y_txb_coeff_bits, (int)ctx->tx_depth,
                    (int)ctx->txb_itr);
        if (cb_eob > 0 && cb_txb_coeff_bits)
            fprintf(cf, "CCOST i=%d plane=1 txs=%d txt=%d eob=%u cost=%llu\n", nlog, (int)txsize_uv, (int)tx_type_uv,
                    cb_eob, (unsigned long long)*cb_txb_coeff_bits);
        if (cr_eob > 0 && cr_txb_coeff_bits)
            fprintf(cf, "CCOST i=%d plane=2 txs=%d txt=%d eob=%u cost=%llu\n", nlog, (int)txsize_uv, (int)tx_type_uv,
                    cr_eob, (unsigned long long)*cr_txb_coeff_bits);
        fflush(cf);
        nlog++;
    }
    return ret;
}

/* ---- partition-search interposer ---------------------------------------
 * svt_aom_partition_rate_cost (rd_cost.h:106, defined rd_cost.c, called
 * cross-TU from the partition search) is invoked per candidate partition of
 * each block C evaluates. Logging (bsize, mi_row, mi_col, partition_type)
 * reveals the SET of block sizes + partitions C's partition search visits at
 * a given SB — which the port's SVTAV1_NSQDBG dump can be diffed against. The
 * port's NSQDBG for SB(0,0) started at bsize 16x16 (not 64/32); if C visits
 * 64x64/32x32 there, the depth-refinement predicted a different depth range
 * (a partition-structure divergence upstream of the tx search). Env:
 * SVT_PART_OUT. Rate-only (no winner), but the visited-set alone localizes a
 * depth-range or shape-set divergence.
 */
int64_t __real_svt_aom_partition_rate_cost(PictureParentControlSet* pcs, const BlockSize bsize, const int mi_row,
                                           const int mi_col, MdRateEstimationContext* md_rate_est_ctx, PartitionType p,
                                           const PartitionContextType left_ctx, const PartitionContextType above_ctx);

int64_t __wrap_svt_aom_partition_rate_cost(PictureParentControlSet* pcs, const BlockSize bsize, const int mi_row,
                                           const int mi_col, MdRateEstimationContext* md_rate_est_ctx, PartitionType p,
                                           const PartitionContextType left_ctx, const PartitionContextType above_ctx) {
    ZEN_WRAP_FIRED(svt_aom_partition_rate_cost);
    int64_t ret = __real_svt_aom_partition_rate_cost(
        pcs, bsize, mi_row, mi_col, md_rate_est_ctx, p, left_ctx, above_ctx);
    const char* path = getenv("SVT_PART_OUT");
    if (path && *path) {
        static FILE* pf = NULL;
        static int   opened = 0;
        if (!opened) {
            pf     = fopen(path, "w");
            opened = 1;
        }
        /* Window filter: SVT_PART_MI="rowmin,rowmax,colmin,colmax" (mi units,
         * inclusive). Default = the original behaviour (top-left 64x64, mi<16). */
        int rmin = 0, rmax = 15, cmin = 0, cmax = 15;
        const char* win = getenv("SVT_PART_MI");
        if (win && *win)
            sscanf(win, "%d,%d,%d,%d", &rmin, &rmax, &cmin, &cmax);
        if (pf && mi_row >= rmin && mi_row <= rmax && mi_col >= cmin && mi_col <= cmax) {
            /* Full derived row for direct comparison with the port's
             * NSQDBG PCTX `row=[...]`. The context index mirrors
             * rd_cost.c:1841-1842. */
            const int hbs      = mi_size_wide[bsize] >> 1;
            const int has_rows = (mi_row + hbs) < pcs->av1_cm->mi_rows;
            const int has_cols = (mi_col + hbs) < pcs->av1_cm->mi_cols;
            const int bsl      = mi_size_wide_log2[bsize] - mi_size_wide_log2[BLOCK_8X8];
            const int above = (above_ctx >> bsl) & 1, left = (left_ctx >> bsl) & 1;
            const int ci = (left * 2 + above) + bsl * PARTITION_PLOFFSET;
            fprintf(pf, "PART poc=%u bsize=%d mi=(%d,%d) part=%d rate=%lld lctx=%d actx=%d ci=%d",
                    (unsigned)pcs->picture_number, (int)bsize, mi_row, mi_col, (int)p, (long long)ret,
                    (int)left_ctx, (int)above_ctx, ci);
            if (has_rows && has_cols) {
                fprintf(pf, " row=[");
                for (int s = 0; s < 10; s++)
                    fprintf(pf, "%s%d", s ? "," : "", md_rate_est_ctx->partition_fac_bits[ci][s]);
                fprintf(pf, "]");
            }
            fprintf(pf, "\n");
        }
    }
    return ret;
}

/* ---- final quantized-LEVEL interposer (task #94 bd10 coeff-level diag) ---
 * svt_aom_quantize_inv_quantize (transforms.h:97, defined full_loop.c:1649) is
 * the FULL MD quant+RDOQ entry. At eff-M9 a tx_depth-0 luma leaf's FINAL coded
 * coefficients come from perform_dct_dct_tx -> this fn (product_coding_loop.c
 * :5478, COMPONENT_LUMA), and — because bypass_encdec is on at M4+ and there is
 * NO update_coeff_cdf pass at M9 — the existing CCOEF wrap (gated on
 * allow_update_cdf) NEVER fires there. This wrap dumps `quant_coeff` (the post-
 * quant/post-RDOQ levels) directly after the real call, so C's per-leaf levels
 * are visible at ANY preset. It is cross-TU (called from product_coding_loop.c /
 * coding_loop.c), so --wrap reaches it. Env: SVT_QLEVELS_OUT (file), optional
 * SVT_QLEVELS_XY="x,y" (pin to a block origin in pixels), optional
 * SVT_QLEVELS_COMP (only that component_type; default all). One line per call:
 *   QLEV org=(x,y) comp=<c> txs=<t> txt=<T> eob=<e> enc=<b> bd=<d> qidx=<q> nz=[i:lvl,...]
 * Levels are RASTER order (quant_coeff[raster_idx]), matching the port's
 * SVTAV1_PACKTREE_COEFF dump. Pure pass-through when SVT_QLEVELS_OUT is unset —
 * the C tree stays PRISTINE (link interposer, no Source/ edit). */
uint8_t __real_svt_aom_quantize_inv_quantize(PictureControlSet* pcs, ModeDecisionContext* ctx, int32_t* coeff,
                                             int32_t* quant_coeff, int32_t* recon_coeff, uint32_t qindex,
                                             int32_t segmentation_qp_offset, TxSize txsize, uint16_t* eob,
                                             uint32_t component_type, uint32_t bit_depth, TxType tx_type,
                                             int16_t txb_skip_context, int16_t dc_sign_context,
                                             PredictionMode pred_mode, uint32_t lambda, bool is_encode_pass);

uint8_t __wrap_svt_aom_quantize_inv_quantize(PictureControlSet* pcs, ModeDecisionContext* ctx, int32_t* coeff,
                                             int32_t* quant_coeff, int32_t* recon_coeff, uint32_t qindex,
                                             int32_t segmentation_qp_offset, TxSize txsize, uint16_t* eob,
                                             uint32_t component_type, uint32_t bit_depth, TxType tx_type,
                                             int16_t txb_skip_context, int16_t dc_sign_context,
                                             PredictionMode pred_mode, uint32_t lambda, bool is_encode_pass) {
    ZEN_WRAP_FIRED(svt_aom_quantize_inv_quantize);
    uint8_t ret = __real_svt_aom_quantize_inv_quantize(
        pcs, ctx, coeff, quant_coeff, recon_coeff, qindex, segmentation_qp_offset, txsize, eob, component_type,
        bit_depth, tx_type, txb_skip_context, dc_sign_context, pred_mode, lambda, is_encode_pass);
    const char* path = getenv("SVT_QLEVELS_OUT");
    if (!path || !*path)
        return ret;
    const char* xy   = getenv("SVT_QLEVELS_XY");
    const char* comp = getenv("SVT_QLEVELS_COMP");
    if (xy && *xy) {
        int px = -1, py = -1;
        sscanf(xy, "%d,%d", &px, &py);
        if ((int)ctx->blk_org_x != px || (int)ctx->blk_org_y != py)
            return ret;
    }
    if (comp && *comp && atoi(comp) != (int)component_type)
        return ret;
    static FILE* f = NULL;
    if (!f)
        f = fopen(path, "w");
    if (f) {
        const int n = av1_get_max_eob(txsize);
        /* TEMPORARY: expose the q_index derivation inputs —
         * delta_q_present / base_q_idx / seg_qp decide which quantizer C
         * actually applies (full_loop.c:1668-1676). */
        fprintf(f, "QLEV poc=%u org=(%u,%u) comp=%u txs=%d txt=%d eob=%u enc=%d bd=%u qidx=%u dqp=%d bq=%u sqp=%d nz=[",
                (unsigned)pcs->picture_number, (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                component_type, (int)txsize, (int)tx_type,
                (unsigned)*eob, (int)is_encode_pass, (unsigned)bit_depth, (unsigned)qindex,
                (int)pcs->ppcs->frm_hdr.delta_q_params.delta_q_present,
                (unsigned)pcs->ppcs->frm_hdr.quantization_params.base_q_idx,
                (int)segmentation_qp_offset);
        int emitted = 0;
        for (int i = 0; i < n && emitted < 1024; ++i)
            if (quant_coeff[i])
                fprintf(f, "%s%d:%d", emitted++ ? "," : "", i, quant_coeff[i]);
        /* task #94 bd10 recon-drift: also dump recon_coeff (the DEQUANTIZED
         * coeffs that feed svt_aom_inv_transform_recon_wrapper) so the port's
         * dqcoeff can be compared directly — isolates dequant from inv-tx. */
        fprintf(f, "] dq=[");
        emitted = 0;
        for (int i = 0; i < n && emitted < 1024; ++i)
            if (recon_coeff[i])
                fprintf(f, "%s%d:%d", emitted++ ? "," : "", i, recon_coeff[i]);
        /* The PRE-quant transform coefficients. Without these a levels-only
         * dump cannot separate "the residual/transform differs" from "the
         * quantizer decision differs" — the exact split the chroma
         * divergence on the video-mode reference cell turns on. */
        fprintf(f, "] co=[");
        emitted = 0;
        for (int i = 0; i < n && emitted < 1024; ++i)
            if (coeff[i])
                fprintf(f, "%s%d:%d", emitted++ ? "," : "", i, coeff[i]);
        fprintf(f, "]\n");
        fflush(f);
    }
    return ret;
}

/* Actual MD adaptation input, distinct from the final selected PC_TREE.
 * SVT_MDSTATS_OUT records the MbModeInfo that update_stats consumes. This
 * exposes stale/reused geometry or mode records without changing C behavior. */
void __real_svt_aom_update_stats(PictureControlSet* pcs, BlkStruct* blk, int mi_row, int mi_col);
void __wrap_svt_aom_update_stats(PictureControlSet* pcs, BlkStruct* blk, int mi_row, int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_update_stats);
    const char* path = getenv("SVT_MDSTATS_OUT");
    if (path && *path) {
        static FILE* f = NULL;
        if (!f) f = fopen(path, "w");
        if (f) {
            const MbModeInfo* mb = blk->av1xd->mi[0];
            const BlockModeInfo* m = &mb->block_mi;
            fprintf(f, "MDSTATS mi=(%d,%d) bsize=%d mode=%d uv=%d fi=%d ady=%d aduv=%d txd=%d skip=%d ibc=%d dvr=%d dvc=%d\n",
                    mi_row, mi_col, (int)mb->bsize, (int)m->mode, (int)m->uv_mode,
                    (int)m->filter_intra_mode, (int)m->angle_delta[0], (int)m->angle_delta[1],
                    (int)m->tx_depth, (int)m->skip, (int)m->use_intrabc, (int)m->mv[0].y, (int)m->mv[0].x);
            fflush(f);
        }
    }
    __real_svt_aom_update_stats(pcs, blk, mi_row, mi_col);
}

/* ---- per-SB syntax-rate SEED interposer --------------------------------
 * svt_aom_estimate_syntax_rate (md_rate_estimation.h:175) is called once per
 * SB from enc_dec_process.c:2933/3026 with the averaged FRAME_CONTEXT that
 * seeds ALL of MD's syntax rate tables for that SB. Dumping a few salient CDF
 * rows per call (call index == SB raster index on a single-tile frame) and
 * diffing against the port's SVTAV1_CHAIN_DUMP SEED lines pins the FIRST SB
 * whose rate seed diverges — the "every leaf cost in the SB shifted" class.
 * Env: SVT_SEED_OUT. */
void __real_svt_aom_estimate_syntax_rate(MdRateEstimationContext* r, bool is_i_slice, uint8_t pic_filter_intra_level,
                                         uint8_t allow_screen_content_tools, uint8_t enable_restoration,
                                         uint8_t allow_intrabc, FRAME_CONTEXT* fc);

void __wrap_svt_aom_estimate_syntax_rate(MdRateEstimationContext* r, bool is_i_slice, uint8_t pic_filter_intra_level,
                                         uint8_t allow_screen_content_tools, uint8_t enable_restoration,
                                         uint8_t allow_intrabc, FRAME_CONTEXT* fc) {
    ZEN_WRAP_FIRED(svt_aom_estimate_syntax_rate);
    __real_svt_aom_estimate_syntax_rate(r, is_i_slice, pic_filter_intra_level, allow_screen_content_tools,
                                        enable_restoration, allow_intrabc, fc);
    const char* path = getenv("SVT_SEED_OUT");
    if (!path || !*path)
        return;
    static FILE* sf = NULL;
    static int   call = 0;
    if (!sf)
        sf = fopen(path, "w");
    if (!sf)
        return;
    fprintf(sf,
            "SEED sb=%d part0=%u,%u,%u kf00=%u,%u,%u txs00=%u,%u skip0=%u ang0=%u,%u,%u"
            " cfls=%u,%u,%u cfla0=%u,%u,%u xtx=%u,%u,%u\n",
            call++, fc->partition_cdf[0][0], fc->partition_cdf[0][1], fc->partition_cdf[0][2], fc->kf_y_cdf[0][0][0],
            fc->kf_y_cdf[0][0][1], fc->kf_y_cdf[0][0][2], fc->tx_size_cdf[0][0][0], fc->tx_size_cdf[1][0][0],
            fc->skip_cdfs[0][0], fc->angle_delta_cdf[0][0], fc->angle_delta_cdf[0][1], fc->angle_delta_cdf[0][2],
            fc->cfl_sign_cdf[0], fc->cfl_sign_cdf[1], fc->cfl_sign_cdf[2], fc->cfl_alpha_cdf[0][0],
            fc->cfl_alpha_cdf[0][1], fc->cfl_alpha_cdf[0][2], fc->intra_ext_tx_cdf[1][0][0][0],
            fc->intra_ext_tx_cdf[1][0][0][1], fc->intra_ext_tx_cdf[1][0][0][2]);
    /* SEED2 (2026-09-05): the rows the screen-content residuals turned on —
     * the full kf y_mode row for the (DC above, DC left) context, the 8x8
     * filter-intra flag + the filter-intra mode CDF, every txfm_partition
     * context's split probability, and the inter ext-tx set-1 8x8 row.
     * Joins line-for-line against the port's SVTAV1_SEED_DUMP `SEED2`. */
    fprintf(sf, "SEED2 sb=%d kfy00=[", call - 1);
    for (int i = 0; i < INTRA_MODES; ++i) fprintf(sf, "%s%u", i ? "," : "", fc->kf_y_cdf[0][0][i]);
    fprintf(sf, "] fi8=[%u,%u] fim=[", fc->filter_intra_cdfs[BLOCK_8X8][0], fc->filter_intra_cdfs[BLOCK_8X8][1]);
    for (int i = 0; i < FILTER_INTRA_MODES; ++i) fprintf(sf, "%s%u", i ? "," : "", fc->filter_intra_mode_cdf[i]);
    fprintf(sf, "] txfmp=[");
    for (int i = 0; i < TXFM_PARTITION_CONTEXTS; ++i) fprintf(sf, "%s%u", i ? "," : "", fc->txfm_partition_cdf[i][0]);
    fprintf(sf, "] iext11=[");
    for (int i = 0; i < TX_TYPES; ++i) fprintf(sf, "%s%u", i ? "," : "", fc->inter_ext_tx_cdf[1][1][i]);
    fprintf(sf, "] paly0=[%u,%u,%u]\n", fc->palette_y_mode_cdf[0][0][0], fc->palette_y_mode_cdf[0][1][0],
            fc->palette_y_mode_cdf[0][2][0]);
    /* SEED4 (2026-09-29): the inter rows the video-arm compound-rate probe
     * turned on — intra_inter (the flag every inter block adapts), the
     * compound index/group rows, comp-inter and the reference cdfs whose
     * refpair estimate feeds `estimate_ref_frames_num_bits`. */
    fprintf(sf,
            "SEED4 sb=%d ii=[%u,%u] cidx=[%u,%u] cg=[%u,%u] compi=[%u,%u] sref=[%u,%u] cref=[%u,%u]\n",
            call - 1, fc->intra_inter_cdf[0][0], fc->intra_inter_cdf[0][1],
            fc->compound_index_cdf[0][0], fc->compound_index_cdf[0][1],
            fc->comp_group_idx_cdf[0][0], fc->comp_group_idx_cdf[0][1],
            fc->comp_inter_cdf[0][0], fc->comp_inter_cdf[0][1],
            fc->single_ref_cdf[0][0][0], fc->single_ref_cdf[0][0][1],
            fc->comp_ref_cdf[0][0][0], fc->comp_ref_cdf[0][0][1]);
    /* TEMPORARY: full partition/skip/txsize ctx rows — the CDF drift on the
     * video key-frame cell is confined to NA-derived contexts. */
    fprintf(sf, "SEED3 sb=%d part=[", call - 1);
    for (int c = 0; c < 20; ++c)
        fprintf(sf, "%s%u", c ? "," : "", fc->partition_cdf[c][0]);
    fprintf(sf, "] skip=[");
    for (int c = 0; c < 7; ++c)
        fprintf(sf, "%s%u", c ? "," : "", fc->skip_cdfs[c][0]);
    fprintf(sf, "] txs=[");
    for (int c = 0; c < 12; ++c)
        fprintf(sf, "%s%u", c ? "," : "", fc->tx_size_cdf[c / 3][c % 3][0]);
    fprintf(sf, "]\n");
    fflush(sf);
}

/* ---- per-node partition-symbol stream interposer (TEMPORARY) ------------
 * svt_aom_update_part_stats fires once per partition-tree node during the
 * sb encode walk. Dumping (sb, mi, bsize, partition, ctx, above/left bytes)
 * pins exactly where the port's chain sim diverges from C's walk.
 * Env: SVT_PARTSYM_OUT. */
void __real_svt_aom_update_part_stats(PictureControlSet* pcs, const PartitionType partition,
                                      const BlockSize bsize, const uint16_t tile_idx,
                                      const uint32_t sb_index, const int mi_row, const int mi_col);

void __wrap_svt_aom_update_part_stats(PictureControlSet* pcs, const PartitionType partition,
                                      const BlockSize bsize, const uint16_t tile_idx,
                                      const uint32_t sb_index, const int mi_row, const int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_update_part_stats);
    const char* path = getenv("SVT_PARTSYM_OUT");
    if (path && *path) {
        static FILE* pf = NULL;
        if (!pf)
            pf = fopen(path, "w");
        if (pf) {
            const Av1Common* const cm  = pcs->ppcs->av1_cm;
            const int hbs              = mi_size_wide[bsize] >> 1;
            const int has_rows         = (mi_row + hbs) < cm->mi_rows;
            const int has_cols         = (mi_col + hbs) < cm->mi_cols;
            NeighborArrayUnit* na      = pcs->ep_partition_context_na[tile_idx];
            const uint8_t above_byte   = *svt_aom_na_top_ptr_pu(na, (mi_col << MI_SIZE_LOG2));
            const uint8_t left_byte    = *svt_aom_na_left_ptr_pu(na, (mi_row << MI_SIZE_LOG2));
            const int above_ctx        = (above_byte == INVALID_NEIGHBOR_DATA) ? 0 : above_byte;
            const int left_ctx         = (left_byte == INVALID_NEIGHBOR_DATA) ? 0 : left_byte;
            const int bsl              = mi_size_wide_log2[bsize] - mi_size_wide_log2[BLOCK_8X8];
            const int above            = (above_ctx >> bsl) & 1;
            const int left             = (left_ctx >> bsl) & 1;
            const int ctx              = (left * 2 + above) + bsl * PARTITION_PLOFFSET;
            fprintf(pf,
                    "PSYM pic=%u sb=%u mi=(%d,%d) bsize=%d part=%d ctx=%d ab=%02x lb=%02x hr=%d hc=%d upd=%d\n",
                    (unsigned)pcs->picture_number, sb_index, mi_row, mi_col, bsize, partition, ctx,
                    above_byte, left_byte, has_rows, has_cols,
                    has_rows && has_cols && bsize >= BLOCK_8X8);
            fflush(pf);
        }
    }
    __real_svt_aom_update_part_stats(pcs, partition, bsize, tile_idx, sb_index, mi_row, mi_col);
}

/* ---- committed-tree DFS stream interposer (TEMPORARY) -------------------
 * svt_aom_write_modes_sb (entropy_coding.c) recurses over the COMMITTED
 * PARTITION_TREE on EVERY frame (unlike update_part_stats, which
 * `update_se` gates off on inter). One line per node == the exact symbol
 * stream the port's SVTAV1_PSYM dump emits. Env: SVT_PARTSYM_OUT (shared
 * with the update_part_stats wrap — different tag: WMSB vs PSYM). */
void __real_svt_aom_write_modes_sb(struct EntropyCodingContext* ec_ctx, SuperBlock* sb_ptr,
                                   PictureControlSet* pcs, uint16_t tile_idx, struct EntropyCoder* ec,
                                   EbPictureBufferDesc* coeff_ptr, int mi_row, int mi_col);
static void wmsb_dump_ptree(FILE* wf, unsigned pic, const Av1Common* cm,
                            const PARTITION_TREE* ptree, int mi_row, int mi_col) {
    int stack_row[3 * (MAX_SB_SIZE_LOG2 - 2) + 1];
    int stack_col[3 * (MAX_SB_SIZE_LOG2 - 2) + 1];
    int n_pending = 1;
    stack_row[0] = mi_row;
    stack_col[0] = mi_col;
    do {
        --n_pending;
        mi_row = stack_row[n_pending];
        mi_col = stack_col[n_pending];
        const BlockSize     bsize     = ptree->bsize;
        const int           hbs       = mi_size_wide[bsize] >> 1;
        const PartitionType partition = ptree->partition;
        ++ptree;
        fprintf(wf,
                "WMSB pic=%u mi=(%d,%d) bsize=%d part=%d\n",
                pic, mi_row, mi_col, (int)bsize, (int)partition);
        if (partition == PARTITION_SPLIT) {
            for (int i = SUB_PARTITIONS_SPLIT - 1; i >= 0; --i) {
                const int x_idx = (i & 1) * hbs;
                const int y_idx = (i >> 1) * hbs;
                if (mi_row + y_idx >= cm->mi_rows || mi_col + x_idx >= cm->mi_cols)
                    continue;
                stack_row[n_pending] = mi_row + y_idx;
                stack_col[n_pending] = mi_col + x_idx;
                ++n_pending;
            }
        }
    } while (n_pending);
}

void __wrap_svt_aom_write_modes_sb(struct EntropyCodingContext* ec_ctx, SuperBlock* sb_ptr,
                                   PictureControlSet* pcs, uint16_t tile_idx, struct EntropyCoder* ec,
                                   EbPictureBufferDesc* coeff_ptr, int mi_row, int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_write_modes_sb);
    const char* path = getenv("SVT_PARTSYM_OUT");
    if (path && *path) {
        static FILE* wf = NULL;
        if (!wf)
            wf = fopen(path, "w");
        if (wf) {
            wmsb_dump_ptree(wf, (unsigned)pcs->picture_number, pcs->ppcs->av1_cm,
                            sb_ptr->ptree, mi_row, mi_col);
            fflush(wf);
        }
    }
    __real_svt_aom_write_modes_sb(
        ec_ctx, sb_ptr, pcs, tile_idx, ec, coeff_ptr, mi_row, mi_col);
}

/* ---- ref-mv stack interposer (TEMPORARY) ---------------------------------
 * svt_aom_generate_av1_mvp_table (adaptive_mv_pred.c, EXPORTED) builds
 * ctx->ref_mv_stack[ref] per candidate ref for one block. Dumping each
 * stack after the call localizes refmv divergence (NEAREST/NEAR pick
 * stack[0]/stack[1] verbatim). Env: SVT_MVP_OUT + SVT_MVP_XY="x,y". */
void __real_svt_aom_generate_av1_mvp_table(struct ModeDecisionContext* ctx, BlkStruct* blk_ptr,
                                           const BlockGeom* blk_geom, uint16_t blk_org_x,
                                           uint16_t blk_org_y, MvReferenceFrame* ref_frames,
                                           uint32_t tot_refs, PictureControlSet* pcs);

void __wrap_svt_aom_generate_av1_mvp_table(struct ModeDecisionContext* ctx, BlkStruct* blk_ptr,
                                           const BlockGeom* blk_geom, uint16_t blk_org_x,
                                           uint16_t blk_org_y, MvReferenceFrame* ref_frames,
                                           uint32_t tot_refs, PictureControlSet* pcs) {
    ZEN_WRAP_FIRED(svt_aom_generate_av1_mvp_table);
    __real_svt_aom_generate_av1_mvp_table(
        ctx, blk_ptr, blk_geom, blk_org_x, blk_org_y, ref_frames, tot_refs, pcs);
    const char* path = getenv("SVT_MVP_OUT");
    const char* xy   = getenv("SVT_MVP_XY");
    if (!path || !*path || !xy)
        return;
    int px = -1, py = -1;
    sscanf(xy, "%d,%d", &px, &py);
    if ((int)blk_org_x != px || (int)blk_org_y != py)
        return;
    static FILE* f = NULL;
    if (!f)
        f = fopen(path, "w");
    if (!f)
        return;
    for (uint32_t i = 0; i < tot_refs; ++i) {
        const int rf = (int)ref_frames[i];
        fprintf(f,
                "MVP poc=%u org=(%u,%u) %ux%u ref=%d cnt=%u imc=%d stack=",
                (unsigned)pcs->picture_number, (unsigned)blk_org_x, (unsigned)blk_org_y,
                (unsigned)blk_geom->bwidth, (unsigned)blk_geom->bheight, rf,
                (unsigned)blk_ptr->av1xd->ref_mv_count[rf], (int)ctx->inter_mode_ctx[rf]);
        const int n = blk_ptr->av1xd->ref_mv_count[rf];
        for (int k = 0; k < n && k < 8; ++k) {
            const CandidateMv* e = &ctx->ref_mv_stack[rf][k];
            fprintf(f, "(%d,%d|%d,%d|w%d)", (int)e->this_mv.y, (int)e->this_mv.x,
                    (int)e->comp_mv.y, (int)e->comp_mv.x, (int)e->weight);
        }
        fprintf(f, "\n");
    }
    fflush(f);
}

/* ---- per-candidate intra fast-cost interposer ---------------------------
 * svt_aom_intra_fast_cost (rd_cost.h, cross-TU from mode_decision.c's MDS0)
 * prices each intra candidate's SIGNALING (luma mode + fi + angle + uv).
 * Logging (block org/dims, mode, fi, angle, uv, returned cost) at a pinned
 * block quantifies C's candidate rates for direct comparison with the port's
 * SVTAV1_CANDDBG flr/fcr dump. Env: SVT_FASTCOST_OUT + SVT_FASTCOST_XY="x,y"
 * (block origin in pixels). */
uint64_t __real_svt_aom_intra_fast_cost(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                        ModeDecisionCandidateBuffer* cand_bf, uint64_t lambda,
                                        uint64_t luma_distortion);

uint64_t __wrap_svt_aom_intra_fast_cost(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                        ModeDecisionCandidateBuffer* cand_bf, uint64_t lambda,
                                        uint64_t luma_distortion) {
    ZEN_WRAP_FIRED(svt_aom_intra_fast_cost);
    uint64_t    ret  = __real_svt_aom_intra_fast_cost(pcs, ctx, cand_bf, lambda, luma_distortion);
    const char* path = getenv("SVT_FASTCOST_OUT");
    const char* xy   = getenv("SVT_FASTCOST_XY");
    if (path && *path && xy) {
        int px = -1, py = -1;
        sscanf(xy, "%d,%d", &px, &py);
        if ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                /* task #94 bd10: also report the CANDIDATE PREDICTION this cost
                 * was computed from (pred[0], pred[1], pred[stride]) and its
                 * block mean, so the port's predict_unit_hbd output can be
                 * compared directly. hbd_md => pred buffer is uint16_t. */
                const int      bw = block_size_wide[ctx->blk_geom->bsize];
                const int      bh = block_size_high[ctx->blk_geom->bsize];
                const uint32_t ps = cand_bf->pred->y_stride;
                double         pmean = 0.0;
                int            p0 = -1, p1 = -1, pS = -1;
                if (ctx->hbd_md) {
                    const uint16_t* p = (const uint16_t*)cand_bf->pred->y_buffer;
                    p0 = p[0];
                    p1 = p[1];
                    pS = p[ps];
                    for (int r = 0; r < bh; ++r)
                        for (int c = 0; c < bw; ++c) pmean += p[r * ps + c];
                } else {
                    const uint8_t* p = cand_bf->pred->y_buffer;
                    p0 = p[0];
                    p1 = p[1];
                    pS = p[ps];
                    for (int r = 0; r < bh; ++r)
                        for (int c = 0; c < bw; ++c) pmean += p[r * ps + c];
                }
                pmean /= (double)(bw * bh);
                /* C's ACTUAL residual: hadamard_path just wrote it into
                 * cand_bf->residual->y_buffer (int16) before calling us. */
                const int16_t* rs  = (const int16_t*)cand_bf->residual->y_buffer;
                const uint32_t rst = cand_bf->residual->y_stride;
                double         rmean = 0.0;
                int            rmin = 1 << 30, rmax = -(1 << 30);
                for (int r = 0; r < bh; ++r)
                    for (int c = 0; c < bw; ++c) {
                        const int v = rs[r * rst + c];
                        rmean += v;
                        if (v < rmin) rmin = v;
                        if (v > rmax) rmax = v;
                    }
                rmean /= (double)(bw * bh);
                fprintf(f,
                        "CFAST org=(%u,%u) %ux%u mode=%d fi=%d ang=%d uv=%d uvang=%d dist=%llu lam=%llu cost=%llu "
                        "hbd=%d pred0=%d pred1=%d predS=%d predmean=%.2f dtype=%d hadblk=%d subres=%d "
                        "rawsatd=%llu res0=%d res1=%d resmean=%.2f resmin=%d resmax=%d rstride=%u\n",
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, block_size_wide[ctx->blk_geom->bsize],
                        block_size_high[ctx->blk_geom->bsize], (int)cand_bf->cand->block_mi.mode,
                        (int)cand_bf->cand->block_mi.filter_intra_mode, (int)cand_bf->cand->block_mi.angle_delta[0],
                        (int)cand_bf->cand->block_mi.uv_mode, (int)cand_bf->cand->block_mi.angle_delta[1],
                        (unsigned long long)luma_distortion, (unsigned long long)lambda, (unsigned long long)ret,
                        (int)ctx->hbd_md, p0, p1, pS, pmean, ZEN_MDS0_DIST_TYPE(ctx),
                        (int)ctx->mds0_use_hadamard_blk, (int)ctx->mds_subres_step,
                        (unsigned long long)cand_bf->luma_fast_dist, (int)rs[0], (int)rs[1], rmean, rmin, rmax,
                        (unsigned)rst);
                fflush(f);
            }
        }
    }
    return ret;
}

/* ---- per-candidate full-cost interposer ---------------------------------
 * svt_aom_full_cost (rd_cost.h, cross-TU from full_loop.c) writes the
 * candidate's full cost at MDS1/MDS3. Logging (block org/dims, md_stage,
 * mode/fi/delta, resulting *cand_bf->full_cost) at a pinned block quantifies
 * C's per-candidate MDS1 costs for comparison with the port's PMDS1 dump.
 * Env: SVT_FULLCOST_OUT + SVT_FULLCOST_XY="x,y". */
void __real_svt_aom_full_cost(PictureControlSet* pcs, ModeDecisionContext* ctx, ModeDecisionCandidateBuffer* cand_bf,
                              uint64_t lambda, uint64_t y_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                              uint64_t cb_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                              uint64_t cr_distortion[DIST_TOTAL][DIST_CALC_TOTAL], uint64_t* y_coeff_bits,
                              uint64_t* cb_coeff_bits, uint64_t* cr_coeff_bits);

void __wrap_svt_aom_full_cost(PictureControlSet* pcs, ModeDecisionContext* ctx, ModeDecisionCandidateBuffer* cand_bf,
                              uint64_t lambda, uint64_t y_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                              uint64_t cb_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                              uint64_t cr_distortion[DIST_TOTAL][DIST_CALC_TOTAL], uint64_t* y_coeff_bits,
                              uint64_t* cb_coeff_bits, uint64_t* cr_coeff_bits) {
    ZEN_WRAP_FIRED(svt_aom_full_cost);
    __real_svt_aom_full_cost(
        pcs, ctx, cand_bf, lambda, y_distortion, cb_distortion, cr_distortion, y_coeff_bits, cb_coeff_bits,
        cr_coeff_bits);
    const char* path = getenv("SVT_FULLCOST_OUT");
    const char* xy   = getenv("SVT_FULLCOST_XY");
    if (path && *path && xy) {
        int px = -1, py = -1;
        /* SVT_FULLCOST_XY=all dumps EVERY block (the whole-frame MDS3 admission
         * join, tools/perf_profile/mds3_admission_join.py); "x,y" pins one. */
        const int all = strcmp(xy, "all") == 0;
        if (!all)
            sscanf(xy, "%d,%d", &px, &py);
        if (all || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py)) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                /* The NIC STAGING state, printed ONCE per dump: which
                 * nic_ctrls row MD is actually running and on what slice
                 * type. `mds1_class_th` / `mds2_class_th` are forced to the
                 * disabled sentinel on an I_SLICE only
                 * (product_coding_loop.c:7826 / :7897) and `mds3_class_th`
                 * gets the MAX(25, th*i_mds3_class_th_mult) re-floor on an
                 * I_SLICE only (:7978) — so slice_type is the field that
                 * decides whether three of these thresholds are live at all,
                 * and a dump without it cannot answer "why did C drop that
                 * class". */
                /* Reprinted whenever the SLICE TYPE changes, not once: the
                 * dump is pinned by block ORIGIN only, so a 2-frame cell puts
                 * frame 0's I_SLICE rows and frame 1's inter rows in the same
                 * file, and a single header would attribute both to whichever
                 * frame reached the block first. `docs/INTER-ENCODE-PLAN.md`
                 * §1z32's MDS1 table was read that way and mixed frame 0's
                 * three INTRA rows into frame 1's candidate set. */
                static int nic_hdr_slice = -1;
                if (nic_hdr_slice != (int)pcs->slice_type) {
                    const struct NicPruningCtrls* pc = &ctx->nic_ctrls.pruning_ctrls;
                    fprintf(f,
                            "CNIC slice=%d mds1_class_th=%llu m1band=%u mds2_class_th=%llu m2band=%u "
                            "mds3_class_th=%llu m3band=%u imult=%u m1ci=%llu m1ce=%llu m1rank=%u "
                            "m2c=%llu m2rank=%u m2dev=%u m3c=%llu skipmds1=%d mergemult=%u "
                            "scal=%u,%u,%u staging=%u\n",
                            (int)pcs->slice_type, (unsigned long long)pc->mds1_class_th,
                            (unsigned)pc->mds1_band_cnt, (unsigned long long)pc->mds2_class_th,
                            (unsigned)pc->mds2_band_cnt, (unsigned long long)pc->mds3_class_th,
                            (unsigned)pc->mds3_band_cnt, (unsigned)pc->i_mds3_class_th_mult,
                            (unsigned long long)pc->mds1_cand_base_th_intra,
                            (unsigned long long)pc->mds1_cand_base_th_inter,
                            (unsigned)pc->mds1_cand_th_rank_factor, (unsigned long long)pc->mds2_cand_base_th,
                            (unsigned)pc->mds2_cand_th_rank_factor, (unsigned)pc->mds2_relative_dev_th,
                            (unsigned long long)pc->mds3_cand_base_th, (int)pc->enable_skipping_mds1,
                            (unsigned)pc->merge_inter_cands_mult,
                            (unsigned)ctx->nic_ctrls.scaling_ctrls.stage1_scaling_num,
                            (unsigned)ctx->nic_ctrls.scaling_ctrls.stage2_scaling_num,
                            (unsigned)ctx->nic_ctrls.scaling_ctrls.stage3_scaling_num,
                            (unsigned)ctx->nic_ctrls.md_staging_mode);
                    nic_hdr_slice = (int)pcs->slice_type;
                }
                fprintf(f,
                        "CFULL poc=%u sl=%d org=(%u,%u) %ux%u st=%d mode=%d fi=%d ang=%d uv=%d ibc=%d ycb=%llu ydist=%llu "
                        "cost=%llu rf=%d,%d mv0=%d,%d mv1=%d,%d pmv0=%d,%d drl=%d cls=%d n0=%u,%u,%u,%u,%u n1=%u,%u,%u,%u,%u n2=%u,%u,%u,%u,%u n3=%u,%u,%u,%u,%u m1bc=%d pm1=%d sq=%u mds=%u\n",
                        (unsigned)pcs->picture_number,
                        (int)pcs->slice_type,
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, block_size_wide[ctx->blk_geom->bsize],
                        block_size_high[ctx->blk_geom->bsize], (int)ctx->md_stage, (int)cand_bf->cand->block_mi.mode,
                        (int)cand_bf->cand->block_mi.filter_intra_mode, (int)cand_bf->cand->block_mi.angle_delta[0],
                        (int)cand_bf->cand->block_mi.uv_mode, (int)cand_bf->cand->block_mi.use_intrabc,
                        (unsigned long long)*y_coeff_bits,
                        (unsigned long long)y_distortion[0][0], (unsigned long long)*(cand_bf->full_cost),
                        (int)cand_bf->cand->block_mi.ref_frame[0], (int)cand_bf->cand->block_mi.ref_frame[1],
                        (int)cand_bf->cand->block_mi.mv[0].y, (int)cand_bf->cand->block_mi.mv[0].x,
                        (int)cand_bf->cand->block_mi.mv[1].y, (int)cand_bf->cand->block_mi.mv[1].x,
                        (int)cand_bf->cand->pred_mv[0].y, (int)cand_bf->cand->pred_mv[0].x,
                        (int)cand_bf->cand->drl_index,
                        (int)cand_bf->cand->cand_class,
                        (unsigned)ctx->md_stage_0_count[0], (unsigned)ctx->md_stage_0_count[1],
                        (unsigned)ctx->md_stage_0_count[2], (unsigned)ctx->md_stage_0_count[3],
                        (unsigned)ctx->md_stage_0_count[4],
                        (unsigned)ctx->md_stage_1_count[0], (unsigned)ctx->md_stage_1_count[1],
                        (unsigned)ctx->md_stage_1_count[2], (unsigned)ctx->md_stage_1_count[3],
                        (unsigned)ctx->md_stage_1_count[4],
                        (unsigned)ctx->md_stage_2_count[0], (unsigned)ctx->md_stage_2_count[1],
                        (unsigned)ctx->md_stage_2_count[2], (unsigned)ctx->md_stage_2_count[3],
                        (unsigned)ctx->md_stage_2_count[4],
                        (unsigned)ctx->md_stage_3_count[0], (unsigned)ctx->md_stage_3_count[1],
                        (unsigned)ctx->md_stage_3_count[2], (unsigned)ctx->md_stage_3_count[3],
                        (unsigned)ctx->md_stage_3_count[4],
                        (int)ctx->mds1_best_class_it,
                        /* perform_mds1: 0 when enable_skipping_mds1 and the
                         * post-MDS0 stage-1 total is 1 (product_coding_loop.c:7879)
                         * -- C then runs NO MDS1 full loop on this block. */
                        (int)ctx->perform_mds1,
                        /* sq = the parent SQUARE size (BlockGeom.sq_size) and
                         * mds = the geometry index: an 8x8 origin is visited
                         * once as its own square (sq=8) and again as a
                         * sub-block of each HA/HB/VA/VB shape of its 16x16
                         * parent (sq=16, distinct mds) -- the join keys on
                         * these, not on origin+dims alone. */
                        (unsigned)ctx->blk_geom->sq_size, (unsigned)ctx->blk_ptr->mds_idx);
                fprintf(f,
                        "CSKM poc=%u org=(%u,%u) st=%d mode=%d skma=%d skmctx=%d smf0=%u,%u smf1=%u,%u smf2=%u,%u skm=%d\n",
                        (unsigned)pcs->picture_number, (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                        (int)ctx->md_stage, (int)cand_bf->cand->block_mi.mode,
                        (int)cand_bf->cand->skip_mode_allowed, (int)ctx->skip_mode_ctx,
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[0][0],
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[0][1],
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[1][0],
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[1][1],
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[2][0],
                        (unsigned)ctx->md_rate_est_ctx->skip_mode_fac_bits[2][1],
                        (int)cand_bf->cand->block_mi.skip_mode);
                fflush(f);
            }
        }
    }
}

/* ---- SVT_WMREF_OUT — C's MDS1 warped-motion MV refinement ---------------
 * `svt_aom_wm_motion_refinement` is EXPORTED (mode_decision.h:131). It is the
 * refine that runs inside `opt_non_translation_motion_mode`'s WARP arm
 * (product_coding_loop.c:6757-6796) at MD_STAGE_1 when
 * `wm_ctrls.refine_level == 1`, mutating cand->block_mi.mv[0] / pred_mv[0] /
 * drl_index in place. The dump records in-mv -> out-mv so a port-vs-C refine
 * divergence is visible without reading a whole predictor trace.
 *
 * Env: SVT_WMREF_OUT (file), SVT_WMREF_XY ("x,y" block origin pin). */
uint8_t __real_svt_aom_wm_motion_refinement(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                          ModeDecisionCandidate* cand, const bool shut_approx);

uint8_t __wrap_svt_aom_wm_motion_refinement(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                          ModeDecisionCandidate* cand, const bool shut_approx) {
    ZEN_WRAP_FIRED(svt_aom_wm_motion_refinement);
    const int in_mvy = cand->block_mi.mv[0].y, in_mvx = cand->block_mi.mv[0].x;
    const int in_pmy = cand->pred_mv[0].y, in_pmx = cand->pred_mv[0].x;
    const int in_drl = (int)cand->drl_index;
    const uint8_t rc = __real_svt_aom_wm_motion_refinement(pcs, ctx, cand, shut_approx);
    const char* path = getenv("SVT_WMREF_OUT");
    const char* xy   = getenv("SVT_WMREF_XY");
    if (path && *path) {
        int px = -1, py = -1;
        if (xy)
            sscanf(xy, "%d,%d", &px, &py);
        if ((!xy || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py))) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                fprintf(f,
                        "WMREF poc=%u org=(%u,%u) %ux%u st=%d mode=%d mm=%d rf=%d,%d "
                        "in=%d,%d/%d,%d drl=%d -> out=%d,%d/%d,%d drl=%d valid=%u iters=%d diag=%d lvl=%d\n",
                        (unsigned)pcs->picture_number, (unsigned)ctx->blk_org_x,
                        (unsigned)ctx->blk_org_y, (unsigned)ctx->blk_geom->bwidth,
                        (unsigned)ctx->blk_geom->bheight, (int)ctx->md_stage,
                        (int)cand->block_mi.mode, (int)cand->block_mi.motion_mode,
                        (int)cand->block_mi.ref_frame[0], (int)cand->block_mi.ref_frame[1],
                        in_mvy, in_mvx, in_pmy, in_pmx, in_drl,
                        (int)cand->block_mi.mv[0].y, (int)cand->block_mi.mv[0].x,
                        (int)cand->pred_mv[0].y, (int)cand->pred_mv[0].x,
                        (int)cand->drl_index, (unsigned)rc,
                        (int)ctx->wm_ctrls.refinement_iterations, (int)ctx->wm_ctrls.refine_diag,
                        (int)ctx->wm_ctrls.refine_level);
                fflush(f);
            }
        }
    }
    return rc;
}

/* ---- SVT_IFCOST_OUT — C's INTER fast cost, per candidate ---------------
 * `svt_aom_inter_fast_cost` is EXPORTED (rd_cost.h:47) and is the exact
 * counterpart of the port's `port_rd_cost::inter_cost::inter_fast_cost`.
 *
 * WHY IT EXISTS (docs/INTER-ENCODE-PLAN.md §1z16). On `uniform 72x72 q20 p8`
 * frame 1 the port prices the 8x8 corner block's NEARESTMV at
 * `fast_luma_rate = 3014` and codes INTRA where C codes inter, and the port's
 * INPUTS to that function join C's exactly (`NSQDBG ICAND` against
 * `SVT_CINTER_OUT`: same mode, ref, mv, pred_mv, drl, inter_mode_ctx,
 * overlappable count, reference-frame bits). `SVT_FULLCOST_OUT` shows C
 * reaching MDS3 with ONE candidate where the port reaches it with two, so the
 * divergence is in the MDS0 cost that decides which candidates survive — and
 * `cand_bf->fast_luma_rate` is that number. Without this the only observable
 * is the finished cost, which is rate and lambda and distortion collapsed
 * into one integer.
 *
 * Fires AFTER the real call, so `cand_bf->fast_luma_rate` /
 * `fast_chroma_rate` are the values C just wrote.
 *
 * Env: SVT_IFCOST_OUT (file), SVT_IFCOST_XY ("x,y" block origin pin —
 * REQUIRED, because MD calls this for every inter candidate of every block of
 * every depth and an unpinned dump is megabytes of noise). */
uint64_t __real_svt_aom_inter_fast_cost(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                        ModeDecisionCandidateBuffer* cand_bf, uint64_t lambda,
                                        uint64_t luma_distortion);

uint64_t __wrap_svt_aom_inter_fast_cost(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                        ModeDecisionCandidateBuffer* cand_bf, uint64_t lambda,
                                        uint64_t luma_distortion) {
    ZEN_WRAP_FIRED(svt_aom_inter_fast_cost);
    const uint64_t rc = __real_svt_aom_inter_fast_cost(pcs, ctx, cand_bf, lambda, luma_distortion);
    const char* path = getenv("SVT_IFCOST_OUT");
    const char* xy   = getenv("SVT_IFCOST_XY");
    if (path && *path && xy) {
        int px = -1, py = -1;
        sscanf(xy, "%d,%d", &px, &py);
        if ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                const ModeDecisionCandidate* cand = cand_bf->cand;
                /* The compound-signalling inputs + both ctx indices C just
                 * used inside get_compound_mode_rate — joins the port's
                 * RSPLIT line (nbcg/nbci are the neighbor stamps the ctx
                 * functions read). ctxj needs the same ref_order_hint pair
                 * the cost reads. */
                const int ctxg = svt_aom_get_comp_group_idx_context_enc(ctx->blk_ptr->av1xd);
                int       ctxj = -1, jrate = -1, cgrate = -1;
                if (has_second_ref(&cand->block_mi)) {
                    if (is_any_masked_compound_used(ctx->blk_geom->bsize) &&
                        pcs->scs->seq_header.enable_masked_compound)
                        cgrate = ctx->md_rate_est_ctx
                                     ->comp_group_idx_fac_bits[ctxg][cand->block_mi.comp_group_idx];
                    if (cand->block_mi.comp_group_idx == 0 &&
                        pcs->scs->seq_header.order_hint_info.enable_jnt_comp) {
                        ctxj = svt_aom_get_comp_index_context_enc(
                            pcs->ppcs, pcs->ppcs->cur_order_hint,
                            pcs->ppcs->ref_order_hint[cand->block_mi.ref_frame[0] - 1],
                            pcs->ppcs->ref_order_hint[cand->block_mi.ref_frame[1] - 1],
                            ctx->blk_ptr->av1xd);
                        jrate = ctx->md_rate_est_ctx
                                    ->comp_idx_fac_bits[ctxj][cand->block_mi.compound_idx];
                    }
                }
                /* The remaining additive terms of `luma_rate`, so the port's
                 * RSPLIT joins field-for-field: the ref-pair estimate, the
                 * mode symbol (mode_context shown), is_inter and skip_mode. */
                MvReferenceFrame  rfp[2]  = {cand->block_mi.ref_frame[0], cand->block_mi.ref_frame[1]};
                const int8_t      rftype  = av1_ref_frame_type(rfp);
                const int16_t     mctx    = svt_aom_mode_context_analyzer(
                    ctx->inter_mode_ctx[rftype], rfp);
                uint64_t refpair = 0;
                if (ctx->approx_inter_rate < 2)
                    refpair = ctx->estimate_ref_frames_num_bits[rftype];
                uint64_t moderate = 0;
                const PredictionMode im = (PredictionMode)cand->block_mi.mode;
                if (is_inter_compound_mode(im)) {
                    moderate = ctx->md_rate_est_ctx
                                   ->inter_compound_mode_fac_bits[mctx][INTER_COMPOUND_OFFSET(im)];
                } else {
                    const int16_t nctx = mctx & NEWMV_CTX_MASK;
                    moderate += ctx->md_rate_est_ctx->new_mv_mode_fac_bits[nctx][im != NEWMV];
                    if (im != NEWMV) {
                        const int16_t zctx = (mctx >> GLOBALMV_OFFSET) & GLOBALMV_CTX_MASK;
                        moderate += ctx->md_rate_est_ctx->zero_mv_mode_fac_bits[zctx][im != GLOBALMV];
                        if (im != GLOBALMV) {
                            const int16_t rctx = (mctx >> REFMV_OFFSET) & REFMV_CTX_MASK;
                            moderate += ctx->md_rate_est_ctx->ref_mv_mode_fac_bits[rctx][im != NEARESTMV];
                        }
                    }
                }
                const uint32_t isinter = ctx->md_rate_est_ctx->intra_inter_fac_bits[ctx->is_inter_ctx][1];
                const uint32_t skpm =
                    pcs->ppcs->frm_hdr.skip_mode_params.skip_mode_flag &&
                            is_comp_ref_allowed(ctx->blk_geom->bsize)
                        ? ctx->md_rate_est_ctx->skip_mode_fac_bits[ctx->skip_mode_ctx][0]
                        : 0;
                fprintf(f,
                        "IFCOST poc=%u org=(%u,%u) %ux%u st=%d mode=%d rf=%d,%d mv0=%d,%d "
                        "pmv0=%d,%d drl=%d imc=%d interp=0x%x mm=%d iiu=%d "
                        "flr=%u fcr=%u lambda=%llu dist=%llu cost=%llu "
                        "cgi=%d cidx=%d ct=%d wi=%d ctxg=%d ctxj=%d cgrate=%d jrate=%d "
                        "refpair=%llu mctx=%d moderate=%llu isinter=%u skpm=%u\n",
                        (unsigned)pcs->picture_number, (unsigned)ctx->blk_org_x,
                        (unsigned)ctx->blk_org_y, (unsigned)ctx->blk_geom->bwidth,
                        (unsigned)ctx->blk_geom->bheight, (int)ctx->md_stage,
                        (int)cand->block_mi.mode, (int)cand->block_mi.ref_frame[0],
                        (int)cand->block_mi.ref_frame[1], (int)cand->block_mi.mv[0].y,
                        (int)cand->block_mi.mv[0].x, (int)cand->pred_mv[0].y,
                        (int)cand->pred_mv[0].x, (int)cand->drl_index,
                        (int)ctx->blk_ptr->inter_mode_ctx,
                        (unsigned)cand->block_mi.interp_filters, (int)cand->block_mi.motion_mode,
                        (int)cand->block_mi.is_interintra_used,
                        (unsigned)cand_bf->fast_luma_rate, (unsigned)cand_bf->fast_chroma_rate,
                        (unsigned long long)lambda, (unsigned long long)luma_distortion,
                        (unsigned long long)rc,
                        (int)cand->block_mi.comp_group_idx, (int)cand->block_mi.compound_idx,
                        (int)cand->block_mi.interinter_comp.type,
                        (int)cand->block_mi.interinter_comp.wedge_index,
                        ctxg, ctxj, cgrate, jrate,
                        (unsigned long long)refpair, (int)mctx,
                        (unsigned long long)moderate, isinter, skpm);
                fflush(f);
            }
        }
    }
    return rc;
}

/* ---- IFS interposer (SVT_IFS_OUT) --------------------------------------
 * `svt_aom_inter_pu_prediction_av1` (enc_inter_prediction.c:3803, EXPORTED,
 * reached from product_coding_loop.c through `product_prediction_fun_table`
 * — a cross-TU call, so --wrap binds it) is the ONLY caller of the static
 * `interpolation_filter_search` (:2058). IFS runs inside it when
 * `ctx->mds_do_ifs && frm_hdr.interpolation_filter == SWITCHABLE &&
 * !use_intrabc && av1_is_interp_needed_md(..)`, and its whole visible effect
 * is `cand->block_mi.interp_filters` (written to the bitstream) plus the
 * `switchable_rate` it adds to `cand_bf->fast_luma_rate`. Logging both
 * BEFORE and AFTER the real call therefore observes the search's decision
 * per candidate without touching the static function.
 *
 * Written 2026-09-04 for docs/UNWIRED-PORTED-CODE-2026-09-04.md item 3: the
 * port codes EIGHTTAP_REGULAR for every inter block and pays no switchable
 * rate, and the question is on how many MDS3 candidates C decides otherwise.
 *
 * `fp` is C's own full-pel test (:2077): with a full-pel MV the filter is
 * chosen on rate ALONE and the prediction is not touched.
 *
 * Env: SVT_IFS_OUT (file). Unpinned on purpose — the per-frame COUNT is the
 * point; MDS3 inter candidates number in the hundreds per 128x128 frame. */
EbErrorType __real_svt_aom_inter_pu_prediction_av1(uint8_t hbd_md, ModeDecisionContext* ctx, PictureControlSet* pcs,
                                                   ModeDecisionCandidateBuffer* cand_bf);

EbErrorType __wrap_svt_aom_inter_pu_prediction_av1(uint8_t hbd_md, ModeDecisionContext* ctx, PictureControlSet* pcs,
                                                   ModeDecisionCandidateBuffer* cand_bf) {
    ZEN_WRAP_FIRED(svt_aom_inter_pu_prediction_av1);
    const char* path = getenv("SVT_IFS_OUT");
    if (!(path && *path))
        return __real_svt_aom_inter_pu_prediction_av1(hbd_md, ctx, pcs, cand_bf);
    const ModeDecisionCandidate* cand   = cand_bf->cand;
    const uint32_t               before = cand->block_mi.interp_filters;
    const uint32_t               flr0   = cand_bf->fast_luma_rate;
    const int                    sw     = pcs->ppcs->frm_hdr.interpolation_filter == SWITCHABLE;
    const int fp = (cand->block_mi.mv[0].x % 8 == 0) && (cand->block_mi.mv[0].y % 8 == 0) &&
        (cand->block_mi.ref_frame[1] <= INTRA_FRAME ||
         ((cand->block_mi.mv[1].x % 8 == 0) && (cand->block_mi.mv[1].y % 8 == 0))) &&
        pcs->ppcs->is_not_scaled;
    const EbErrorType rc = __real_svt_aom_inter_pu_prediction_av1(hbd_md, ctx, pcs, cand_bf);
    static FILE* f = NULL;
    if (!f)
        f = fopen(path, "w");
    if (f) {
        fprintf(f,
                "IFS poc=%u sl=%d st=%d doifs=%d sw=%d org=(%u,%u) %ux%u mode=%d rf=%d,%d mv0=%d,%d fp=%d "
                "mm=%d ibc=%d interp=0x%x->0x%x flr=%u->%u\n",
                (unsigned)pcs->picture_number, (int)pcs->slice_type, (int)ctx->md_stage, (int)ctx->mds_do_ifs, sw,
                (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, (unsigned)ctx->blk_geom->bwidth,
                (unsigned)ctx->blk_geom->bheight, (int)cand->block_mi.mode, (int)cand->block_mi.ref_frame[0],
                (int)cand->block_mi.ref_frame[1], (int)cand->block_mi.mv[0].y, (int)cand->block_mi.mv[0].x, fp,
                (int)cand->block_mi.motion_mode, (int)cand->block_mi.use_intrabc, (unsigned)before,
                (unsigned)cand->block_mi.interp_filters, (unsigned)flr0, (unsigned)cand_bf->fast_luma_rate);
        fflush(f);
    }
    return rc;
}

/* ---- POST-DEBLOCK recon interposer (SVT_LFRECON_BIN / SVT_LFRECON_OUT) ---
 * `svt_av1_loop_filter_frame` is declared in deblocking_filter.h:47 and called
 * from dlf_process.c:114 — a CROSS-TU call, so --wrap reaches it. The search's
 * own calls (try_filter_frame, deblocking_filter.c:824) are intra-TU and are
 * bound direct, so this fires exactly ONCE per picture: the FINAL application
 * at the picked levels, on the recon restored from `temp_lf_recon_buffer`.
 *
 * That is what makes it a usable oracle for the port's deblock KERNEL: the
 * port can be asked (SVTAV1_DLF_TRY_BIN + SVTAV1_DLF_TRY_LEVEL) to dump its
 * search trial at C's picked level, and the two planes must be byte-identical
 * given a byte-identical pre-filter recon (which SVT_RECON_BIN proves
 * separately). Without this, a level-search divergence cannot be split into
 * "the kernel differs" vs "the search control differs" — the level number
 * alone is one bit of evidence for a 64-wide landscape.
 *
 * Dumps the ALIGNED plane extent, tightly packed (stride removed), same
 * convention as SVT_RECON_BIN so the two dumps diff against each other and
 * against the port's.
 */
void __wrap_svt_av1_loop_filter_frame(EbPictureBufferDesc* frame_buffer, PictureControlSet* pcs, int32_t plane_start,
                                      int32_t plane_end) {
    ZEN_WRAP_FIRED(svt_av1_loop_filter_frame);
    __real_svt_av1_loop_filter_frame(frame_buffer, pcs, plane_start, plane_end);

    const char* binpath = getenv("SVT_LFRECON_BIN");
    const char* outpath = getenv("SVT_LFRECON_OUT");
    if ((!binpath || !*binpath) && (!outpath || !*outpath))
        return;

    static int lf_call_idx = 0;
    const int  n           = lf_call_idx++;
    /* Per-call dumps: the port's SVTAV1_RECON_BIN writes .f<call>.p<plane>;
     * dump every frame so a frame-1 recon diff is possible. */

    const bool           is_16bit = pcs->ppcs->scs->is_16bit_pipeline;
    EbPictureBufferDesc* recon    = NULL;
    svt_aom_get_recon_pic(pcs, &recon, is_16bit);
    if (!recon)
        return;

    const uint32_t ss_x    = pcs->ppcs->scs->subsampling_x;
    const uint32_t ss_y    = pcs->ppcs->scs->subsampling_y;
    FrameHeader*   frm_hdr = &pcs->ppcs->frm_hdr;
    FILE*          f       = (outpath && *outpath) ? fopen(outpath, "a") : NULL;
    if (f) {
        fprintf(f,
                "LFRECON_LEVELS y0=%d y1=%d u=%d v=%d sharpness=%d plane_start=%d plane_end=%d\n",
                (int)frm_hdr->loop_filter_params.filter_level[0], (int)frm_hdr->loop_filter_params.filter_level[1],
                (int)frm_hdr->loop_filter_params.filter_level_u, (int)frm_hdr->loop_filter_params.filter_level_v,
                (int)frm_hdr->loop_filter_params.sharpness_level, (int)plane_start, (int)plane_end);
    }
    for (int p = 0; p < 3; ++p) {
        const uint32_t pw  = p ? (pcs->ppcs->aligned_width >> ss_x) : pcs->ppcs->aligned_width;
        const uint32_t ph  = p ? (pcs->ppcs->aligned_height >> ss_y) : pcs->ppcs->aligned_height;
        const uint64_t sse = picture_sse_calculations(pcs, recon, p);
        if (f)
            fprintf(f, "LFRECON_SSE plane=%d sse=%llu w=%u h=%u\n", p, (unsigned long long)sse, pw, ph);
        if (!binpath || !*binpath)
            continue;
        char path[4096];
        /* Per-call name keeps a frame-1 diff possible; the legacy .p%d name
         * stays for call 0 so single-frame consumers (bd10 parity gate,
         * drill scripts) keep working. */
        if (n != 0)
            snprintf(path, sizeof(path), "%s.f%d.p%d", binpath, n, p);
        else
            snprintf(path, sizeof(path), "%s.p%d", binpath, p);
        FILE* bf = fopen(path, "wb");
        if (!bf)
            continue;
        for (uint32_t r = 0; r < ph; ++r) {
            if (is_16bit)
                fwrite((const uint16_t*)recon->buffer[p] + (size_t)r * recon->stride[p], sizeof(uint16_t), pw, bf);
            else
                fwrite(recon->buffer[p] + (size_t)r * recon->stride[p], 1, pw, bf);
        }
        fclose(bf);
    }
    if (f) {
        fflush(f);
        fclose(f);
    }
}

void __wrap_svt_av1_loop_filter_init(PictureControlSet* pcs) {
    ZEN_WRAP_FIRED(svt_av1_loop_filter_init);
    __real_svt_av1_loop_filter_init(pcs);

    /* Snapshot the completed grid, excluding tentative search stamps from
     * SVT_CTREE_OUT. Emit each coded block once at its top-left mi.
     * Append + poc tag so a multi-frame run keeps every picture's grid —
     * a per-frame "w" truncated everything but the last frame. */
    const char* final_path = getenv("SVT_FINAL_MI_OUT");
    if (final_path && *final_path) {
        FILE* final_file = fopen(final_path, "a");
        if (final_file) {
            const int rows = pcs->ppcs->aligned_height / 4;
            const int cols = pcs->ppcs->aligned_width / 4;
            for (int r = 0; r < rows; ++r) {
                for (int c = 0; c < cols; ++c) {
                    const int off = r * pcs->mi_stride + c;
                    const MbModeInfo* mi = pcs->mi_grid_base[off];
                    if (!mi || (c && pcs->mi_grid_base[off - 1] == mi) ||
                        (r && pcs->mi_grid_base[off - pcs->mi_stride] == mi))
                        continue;
                    const BlockModeInfo* m = &mi->block_mi;
                    fprintf(final_file,
                            "CTREE poc=%u mi=(%d,%d) bsize=%d part=%d mode=%d uv=%d fi=%d ady=%d aduv=%d txd=%d pal=%d skip=%d cflidx=%d cflsgn=%d ibc=%d\n",
                            (unsigned)pcs->picture_number, r, c, (int)mi->bsize, (int)mi->partition, (int)m->mode,
                            (int)m->uv_mode, (int)m->filter_intra_mode,
                            (int)m->angle_delta[0], (int)m->angle_delta[1],
                            (int)m->tx_depth, (int)mi->palette_mode_info.palette_size,
                            (int)m->skip, (int)m->cfl_alpha_idx,
                            (int)m->cfl_alpha_signs, (int)m->use_intrabc);
                }
            }
            fclose(final_file);
        }
    }

    const char* path = getenv("SVT_RECON_OUT");
    if (!path || !*path)
        return;
    FILE* f = fopen(path, "a");
    if (!f)
        return;

    /* Per-picture adaptivity inputs the depth refinement (and other levels)
     * key off — C selects pic_block_based_depth_refinement_level per picture
     * from coeff_lvl (+ r0), NOT per preset. One line per call. */
    fprintf(f, "PICCFG coeff_lvl=%d depth_refine_lvl=%d r0_gen=%d r0=%.4f pic_avg_variance=%u qp=%u\n",
            (int)pcs->coeff_lvl, (int)pcs->pic_block_based_depth_refinement_level, (int)pcs->ppcs->r0_gen,
            pcs->ppcs->r0, (unsigned)pcs->ppcs->pic_avg_variance, (unsigned)pcs->scs->static_config.qp);

    static int call_idx = 0;
    const int  n        = call_idx++;

    const bool           is_16bit = pcs->ppcs->scs->is_16bit_pipeline;
    EbPictureBufferDesc* recon    = NULL;
    svt_aom_get_recon_pic(pcs, &recon, is_16bit);
    if (recon) {
        for (int p = 0; p < 3; ++p) {
            const uint64_t sse = picture_sse_calculations(pcs, recon, p);
            fprintf(f, "RECON_SSE call=%d plane=%d sse=%llu\n", n, p, (unsigned long long)sse);
        }

        /* Raw planes per call — the port's SVTAV1_RECON_BIN writes
         * .f<call>.p<plane>, so name these the same way to keep a frame-1
         * diff possible. */
        const char* binpath = getenv("SVT_RECON_BIN");
        if (binpath && *binpath) {
            const uint32_t ss_x = pcs->ppcs->scs->subsampling_x;
            const uint32_t ss_y = pcs->ppcs->scs->subsampling_y;
            /* task #94 bd10: at the 16-bit pipeline the recon buffer is PLAIN
             * PACKED u16 (2 B/px), buffer[p] pre-offset to the frame origin,
             * stride[p] in SAMPLES (uint16_t units) — exactly what
             * picture_sse_calculations feeds svt_full_distortion_kernel16_bits.
             * Dump u16 LE per pixel so the file diffs the port's
             * SVTAV1_BD10_RECON dump (last_recon10_y, tightly packed u16 LE).
             * bd8 (is_16bit false) is byte-UNCHANGED (1 B/px). */
            for (int p = 0; p < 3; ++p) {
                const uint32_t pw = p ? (pcs->ppcs->aligned_width >> ss_x) : pcs->ppcs->aligned_width;
                const uint32_t ph = p ? (pcs->ppcs->aligned_height >> ss_y) : pcs->ppcs->aligned_height;
                char           path[4096];
                /* Same dual naming as the LFRECON dump: .f<n>.p<p> for
                 * every call, .p<p> kept for call 0 (bd10 parity gate). */
                if (n != 0)
                    snprintf(path, sizeof(path), "%s.f%d.p%d", binpath, n, p);
                else
                    snprintf(path, sizeof(path), "%s.p%d", binpath, p);
                FILE* bf = fopen(path, "wb");
                if (!bf)
                    continue;
                /* SELF-CHECK (added while root-causing the bd10 post-pass
                 * recon): compute the SSE from the EXACT walk this dump uses
                 * and print it beside C's own picture_sse_calculations. If the
                 * two disagree, the dumped file is garbage and any "recon
                 * divergence" read off it is an artifact of the walk, not a
                 * port defect. Without this the two failure modes are
                 * indistinguishable — which is how `4*u8+24` got recorded. */
                uint64_t walk_sse = 0;
                if (is_16bit) {
                    const uint16_t* base = (const uint16_t*)recon->buffer[p];
                    const uint16_t* sbase =
                        (const uint16_t*)pcs->input_frame16bit->buffer[p];
                    const uint32_t  sstride = pcs->input_frame16bit->stride[p];
                    for (uint32_t r = 0; r < ph; ++r) {
                        const uint16_t* row = base + (size_t)r * recon->stride[p];
                        const uint16_t* srow = sbase + (size_t)r * sstride;
                        for (uint32_t cc = 0; cc < pw; ++cc) {
                            const int64_t d = (int64_t)srow[cc] - (int64_t)row[cc];
                            walk_sse += (uint64_t)(d * d);
                        }
                        fwrite(row, sizeof(uint16_t), pw, bf);
                    }
                } else {
                    for (uint32_t r = 0; r < ph; ++r)
                        fwrite(recon->buffer[p] + (size_t)r * recon->stride[p], 1, pw, bf);
                }
                fclose(bf);
                fprintf(f, "RECON_WALKSSE plane=%d walk_sse=%llu\n", p, (unsigned long long)walk_sse);
                /* stride/geometry alongside the file: a dump whose stride does
                 * not match the buffer's is silently garbage, and the only way
                 * to tell that from a genuine recon divergence is to print the
                 * walk parameters next to the data. (Measured: at fast presets
                 * the recon desc's `width` is the ALIGNED width while `stride`
                 * carries padding, so a reader assuming stride==w is wrong.) */
                fprintf(f,
                        "RECON_BIN plane=%d w=%u h=%u b16=%d stride=%u desc_w=%u desc_h=%u "
                        "border=%u packed=%d bd=%d -> %s\n",
                        p, pw, ph, (int)is_16bit, (unsigned)recon->stride[p], (unsigned)recon->width,
                        (unsigned)recon->height, (unsigned)recon->border, (int)recon->packed_flag,
                        (int)recon->bit_depth, path);
            }
        }
    }
    fflush(f);
    fclose(f);
}

/* ---- final coded tree interposer ----------------------------------------
 * svt_aom_update_mi_map (adaptive_mv_pred.c:1541, exported T) stamps each
 * FINAL coded block's BlockModeInfo into the mi grid — called once per
 * coded block at EVERY preset (product_coding_loop.c:670 <=M5 walk, :10544
 * M6+ path). One compact line per block to $SVT_CTREE_OUT gives C's final
 * coded tree with zero stderr noise; tools/tree_diff.py joins it against
 * the port's SVTAV1_PACKTREE dump and prints only the flips. */
void __real_svt_aom_update_mi_map(PictureControlSet* pcs, ModeDecisionContext* ctx, const PartitionType part,
                                  const BlockSize bsize, const int mi_row, const int mi_col);

void __wrap_svt_aom_update_mi_map(PictureControlSet* pcs, ModeDecisionContext* ctx, const PartitionType part,
                                  const BlockSize bsize, const int mi_row, const int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_update_mi_map);
    __real_svt_aom_update_mi_map(pcs, ctx, part, bsize, mi_row, mi_col);
    const BlkStruct*     b = ctx->blk_ptr;
    const BlockModeInfo* m = &b->block_mi;
    const char*          path = getenv("SVT_CTREE_OUT");
    static FILE*         f    = NULL;
    if (path && *path && !f)
        f = fopen(path, "w");
    if (f)
        fprintf(f,
            "CTREE poc=%u mi=(%d,%d) bsize=%d part=%d mode=%d uv=%d fi=%d ady=%d aduv=%d txd=%d pal=%d skip=%d cflidx=%d "
            "cflsgn=%d ibc=%d aibc=%d\n",
            (unsigned)pcs->picture_number, mi_row, mi_col, (int)bsize, (int)part, (int)m->mode, (int)m->uv_mode,
            (int)m->filter_intra_mode, (int)m->angle_delta[0], (int)m->angle_delta[1], (int)m->tx_depth,
            (int)b->palette_size[0], (int)m->skip, (int)m->cfl_alpha_idx, (int)m->cfl_alpha_signs,
            (int)m->use_intrabc, (int)pcs->ppcs->frm_hdr.allow_intrabc);
    if (f)
        fflush(f);

    /* ---- committed per-block INTER DECISION (SVT_CINTER_OUT) -------------
     * The exact `InterModeInfo` the port's `write_inter_mode_info` takes
     * (crates/svtav1-encoder/src/port_entropy_inter/block.rs), so a byte gate
     * on the inter TILE can be built from C's measured decision before the
     * port's own inter mode decision exists. Without this, the decision would
     * have to be GUESSED from the tile bytes, and a guess that reproduces
     * three bytes is not evidence about a decision.
     *
     * `predmv` is what `svt_av1_find_best_ref_mvs_from_stack` left (already
     * lower_mv_precision-rounded), NOT a raw ref-MV-stack entry — the MV the
     * bitstream diffs against.
     *
     * Only INTER blocks are printed (`mode >= NEARESTMV`), so the dump is the
     * inter frames' decisions with no intra noise to cut out. */
    /* ---- the INJECTOR configuration + reference set (SVT_INJCFG_OUT) -----
     * `docs/INTER-ENCODE-PLAN.md` §1z13 measured that C's surviving ME
     * candidate is LIST 1's, so `inject_new_candidates` injects a
     * BWDREF_FRAME NEWMV — and `SVT_CINTER_OUT` then shows C CODING `rf=5`
     * on the 128-wide cells while it codes `rf=1` on the 64-wide ones. The
     * port's `inter_md_arm` carries `ref_frame_type_arr = [LAST_FRAME]` and
     * a doc claim that "no second reference exists in the port's
     * low-delay-P reference set", which that measurement refutes.
     *
     * This dumps the whole injector configuration so the port's `InjectCtx`
     * can be JOINED field for field instead of fitted to the coded output —
     * the method §1z13 used on `svt_aom_sig_deriv_me`.
     *
     * Env: SVT_INJCFG_OUT (file). One line per CODED BLOCK. */
    {
        const char*  jpath = getenv("SVT_INJCFG_OUT");
        static FILE* jf    = NULL;
        if (jpath && *jpath && !jf)
            jf = fopen(jpath, "w");
        if (jf) {
            fprintf(jf, "INJCFG poc=%u mi=(%d,%d) bsize=%d totrf=%u rf=[",
                    (unsigned)pcs->picture_number, mi_row, mi_col, (int)bsize,
                    (unsigned)ctx->tot_ref_frame_types);
            for (uint8_t i = 0; i < ctx->tot_ref_frame_types; i++) {
                fprintf(jf, "%s%d", i ? "," : "", (int)ctx->ref_frame_type_arr[i]);
            }
            fprintf(jf,
                    "] nn=%u nnnc=%u newme=%u gmv=%u u3x3=%u newpme=%u uepme=%u"
                    " ibord=%u pme=[",
                    (unsigned)ctx->new_nearest_injection,
                    (unsigned)ctx->new_nearest_near_comb_injection,
                    (unsigned)ctx->inject_new_me,
                    (unsigned)ctx->global_mv_injection,
                    (unsigned)ctx->unipred3x3_injection,
                    (unsigned)ctx->inject_new_pme,
                    (unsigned)ctx->updated_enable_pme,
                    (unsigned)ctx->is_intra_bordered);
            for (int li = 0; li < 2; li++) {
                for (int ri = 0; ri < 2; ri++) {
                    fprintf(jf, "%s%d:(%d,%d)", (li || ri) ? "," : "",
                            (int)ctx->valid_pme_mv[li][ri],
                            (int)ctx->best_pme_mv[li][ri].y,
                            (int)ctx->best_pme_mv[li][ri].x);
                }
            }
            fprintf(jf, "]\n");
            /* The CONTROLS and the ME/MVP state the PME + subpel drivers read
             * (`docs/INTER-ENCODE-PLAN.md` §1z14). A port wiring those drivers
             * has to JOIN these field for field; without them the only
             * observable is `best_pme_mv`, which is four exits collapsed into
             * one number. */
            fprintf(jf,
                    "PMEST poc=%u mi=(%d,%d) pme=%u/%d/%u/%u/%d/%d/%d/%d/%d/%u/%u"
                    " uepme=%u refprun=%u sfr=%u nsqme=%u sqme=%u"
                    " sme=%u/%u/%u/%u/%d/%d/%u/%u/%u/%u/%u"
                    " spme=%u/%u/%u/%u/%d/%d/%u/%u/%u/%u/%u",
                    (unsigned)pcs->picture_number, mi_row, mi_col,
                    (unsigned)ctx->md_pme_ctrls.enabled, (int)ctx->md_pme_ctrls.dist_type,
                    (unsigned)ctx->md_pme_ctrls.full_pel_search_width,
                    (unsigned)ctx->md_pme_ctrls.full_pel_search_height,
                    (int)ctx->md_pme_ctrls.early_check_mv_th_multiplier,
                    (int)ctx->md_pme_ctrls.pre_fp_pme_to_me_cost_th,
                    (int)ctx->md_pme_ctrls.pre_fp_pme_to_me_mv_th,
                    (int)ctx->md_pme_ctrls.post_fp_pme_to_me_cost_th,
                    (int)ctx->md_pme_ctrls.post_fp_pme_to_me_mv_th,
                    (unsigned)ctx->md_pme_ctrls.enable_psad,
                    (unsigned)ctx->md_pme_ctrls.sa_q_weight,
                    (unsigned)ctx->updated_enable_pme,
                    (unsigned)ctx->ref_pruning_ctrls.enabled,
                    (unsigned)ctx->shut_fast_rate,
                    (unsigned)ctx->md_nsq_me_ctrls.enabled,
                    (unsigned)ctx->md_sq_me_ctrls.enabled,
                    (unsigned)ctx->md_subpel_me_ctrls.enabled,
                    (unsigned)ctx->md_subpel_me_ctrls.subpel_search_type,
                    (unsigned)ctx->md_subpel_me_ctrls.max_precision,
                    (unsigned)ctx->md_subpel_me_ctrls.subpel_search_method,
                    (int)ctx->md_subpel_me_ctrls.subpel_iters_per_step,
                    (int)ctx->md_subpel_me_ctrls.pred_variance_th,
                    (unsigned)ctx->md_subpel_me_ctrls.abs_th_mult,
                    (unsigned)ctx->md_subpel_me_ctrls.round_dev_th,
                    (unsigned)ctx->md_subpel_me_ctrls.skip_diag_refinement,
                    (unsigned)ctx->md_subpel_me_ctrls.bias_fp,
                    (unsigned)ctx->md_subpel_me_ctrls.min_blk_sz,
                    (unsigned)ctx->md_subpel_pme_ctrls.enabled,
                    (unsigned)ctx->md_subpel_pme_ctrls.subpel_search_type,
                    (unsigned)ctx->md_subpel_pme_ctrls.max_precision,
                    (unsigned)ctx->md_subpel_pme_ctrls.subpel_search_method,
                    (int)ctx->md_subpel_pme_ctrls.subpel_iters_per_step,
                    (int)ctx->md_subpel_pme_ctrls.pred_variance_th,
                    (unsigned)ctx->md_subpel_pme_ctrls.abs_th_mult,
                    (unsigned)ctx->md_subpel_pme_ctrls.round_dev_th,
                    (unsigned)ctx->md_subpel_pme_ctrls.skip_diag_refinement,
                    (unsigned)ctx->md_subpel_pme_ctrls.bias_fp,
                    (unsigned)ctx->md_subpel_pme_ctrls.min_blk_sz);
            for (int li = 0; li < 2; li++) {
                for (int ri = 0; ri < 1; ri++) {
                    fprintf(jf,
                            " L%d%d[mvpn=%d best=%d/%u fpme=(%d,%d) subme=(%d,%d)"
                            " sbme=(%d,%d) fpdist=%u pscost=%u mvp=",
                            li, ri, (int)ctx->mvp_count[li][ri],
                            (int)ctx->best_fp_mvp_idx[li][ri],
                            (unsigned)ctx->best_fp_mvp_dist[li][ri],
                            (int)ctx->fp_me_mv[li][ri].y, (int)ctx->fp_me_mv[li][ri].x,
                            (int)ctx->sub_me_mv[li][ri].y, (int)ctx->sub_me_mv[li][ri].x,
                            (int)ctx->sb_me_mv[li][ri].y, (int)ctx->sb_me_mv[li][ri].x,
                            (unsigned)ctx->fp_me_dist[li][ri],
                            (unsigned)ctx->post_subpel_me_mv_cost[li][ri]);
                    for (int k = 0; k < ctx->mvp_count[li][ri]; k++) {
                        fprintf(jf, "%s(%d,%d)", k ? "," : "",
                                (int)ctx->mvp_array[li][ri][k].y, (int)ctx->mvp_array[li][ri][k].x);
                    }
                    fprintf(jf, "]");
                }
            }
            fprintf(jf, "\n");
            fflush(jf);
        }
    }

    /* SVT_INJCANDS_OUT — the block's injected fast_cand_array as it stood at
     * commit, one line per candidate, so the injected set can be compared
     * against the port's ICAND lines field-for-field. */
    {
        const char*  cpath = getenv("SVT_INJCANDS_OUT");
        static FILE* cf    = NULL;
        if (cpath && *cpath && !cf)
            cf = fopen(cpath, "w");
        if (cf) {
            uint32_t inj_n = ctx->md_stage_0_count[CAND_CLASS_0] + ctx->md_stage_0_count[CAND_CLASS_1] +
                ctx->md_stage_0_count[CAND_CLASS_2] + ctx->md_stage_0_count[CAND_CLASS_3] +
                ctx->md_stage_0_count[CAND_CLASS_4];
            for (uint32_t i = 0; i < inj_n; i++) {
                const ModeDecisionCandidate* c = &ctx->fast_cand_array[i];
                fprintf(cf,
                        "INJC poc=%u mi=(%d,%d) bsize=%d cls=%d mode=%d rf=%d,%d mv0=%d,%d mv1=%d,%d "
                        "pmv0=%d,%d drl=%d mm=%d iiu=%d\n",
                        (unsigned)pcs->picture_number, mi_row, mi_col, (int)bsize,
                        (int)c->cand_class, (int)c->block_mi.mode, (int)c->block_mi.ref_frame[0],
                        (int)c->block_mi.ref_frame[1], (int)c->block_mi.mv[0].y,
                        (int)c->block_mi.mv[0].x, (int)c->block_mi.mv[1].y, (int)c->block_mi.mv[1].x,
                        (int)c->pred_mv[0].y, (int)c->pred_mv[0].x, (int)c->drl_index,
                        (int)c->block_mi.motion_mode, (int)c->block_mi.is_interintra_used);
            }
            fflush(cf);
        }
    }

    if (m->mode >= NEARESTMV) {
        const char*  ipath = getenv("SVT_CINTER_OUT");
        static FILE* cif   = NULL;
        if (ipath && *ipath && !cif)
            cif = fopen(ipath, "w");
        if (cif) {
            fprintf(cif,
                "CINTER poc=%u mi=(%d,%d) bsize=%d part=%d mode=%d rf=%d,%d "
                "mv0=%d,%d mv1=%d,%d pmv0=%d,%d pmv1=%d,%d "
                "interp=0x%x mm=%d npr=%d ovl=%u imc=%d drl=%d drlctx=%d,%d drlnear=%d,%d "
                "iiu=%d skip=%d skipmode=%d cgi=%d cidx=%d txt=%d\n",
                (unsigned)pcs->picture_number, mi_row, mi_col, (int)bsize, (int)part, (int)m->mode,
                (int)m->ref_frame[0], (int)m->ref_frame[1], (int)m->mv[0].y, (int)m->mv[0].x,
                (int)m->mv[1].y, (int)m->mv[1].x, (int)b->predmv[0].y, (int)b->predmv[0].x,
                (int)b->predmv[1].y, (int)b->predmv[1].x, (unsigned)m->interp_filters,
                (int)m->motion_mode, (int)m->num_proj_ref, (unsigned)b->overlappable_neighbors,
                (int)b->inter_mode_ctx, (int)b->drl_index, (int)b->drl_ctx[0], (int)b->drl_ctx[1],
                (int)b->drl_ctx_near[0], (int)b->drl_ctx_near[1], (int)m->is_interintra_used,
                (int)m->skip, (int)m->skip_mode, (int)m->comp_group_idx, (int)m->compound_idx,
                (int)b->tx_type[0]);
            fflush(cif);
        }
    }

    /* ---- committed per-block RECON EDGES (SVT_CEDGE_OUT) -----------------
     * blk_ptr->neigh_top_recon_16bit[p] is the block's BOTTOM row and
     * neigh_left_recon_16bit[p] its RIGHT column (:8552-8578) — exactly the
     * samples the below/right neighbours intra-predict from. Dumping them
     * here, right after the block is committed, gives C's MD recon state per
     * block WITHOUT touching the static cfl_prediction family, and joins
     * against the port's committed winner recon. Luma as sums (localisation
     * only); chroma right columns RAW, since the chroma DC base is literally
     * their average. */
    const char* epath = getenv("SVT_CEDGE_OUT");
    if (epath && *epath && ctx->hbd_md) {
        static FILE* ef = NULL;
        if (!ef)
            ef = fopen(epath, "w");
        if (ef) {
            const BlockGeom* g   = ctx->blk_geom;
            unsigned long    lyb = 0, lyr = 0;
            for (int i = 0; i < g->bwidth; ++i) lyb += b->neigh_top_recon_16bit[0][i];
            for (int j = 0; j < g->bheight; ++j) lyr += b->neigh_left_recon_16bit[0][j];
            fprintf(ef, "CEDGE org=(%u,%u) %dx%d lyb=%lu lyr=%lu", (unsigned)ctx->blk_org_x,
                    (unsigned)ctx->blk_org_y, g->bwidth, g->bheight, lyb, lyr);
            /* Raw luma edges for one pinned block (SVT_CEDGE_XY="x,y"): which
             * SAMPLES differ localises the divergence to a single TX unit. */
            const char* rxy = getenv("SVT_CEDGE_XY");
            if (rxy && *rxy) {
                int rx = -1, ry = -1;
                sscanf(rxy, "%d,%d", &rx, &ry);
                if ((int)ctx->blk_org_x == rx && (int)ctx->blk_org_y == ry) {
                    fprintf(ef, " lyB=");
                    for (int i = 0; i < g->bwidth; ++i)
                        fprintf(ef, "%s%u", i ? "," : "", (unsigned)b->neigh_top_recon_16bit[0][i]);
                    fprintf(ef, " lyR=");
                    for (int j = 0; j < g->bheight; ++j)
                        fprintf(ef, "%s%u", j ? "," : "", (unsigned)b->neigh_left_recon_16bit[0][j]);
                }
            }
            if (ctx->has_uv && ctx->uv_ctrls.uv_mode <= CHROMA_MODE_1) {
                fprintf(ef, " uvr=%dx%d cu=", g->bwidth_uv, g->bheight_uv);
                for (int j = 0; j < g->bheight_uv; ++j)
                    fprintf(ef, "%s%u", j ? "," : "", (unsigned)b->neigh_left_recon_16bit[1][j]);
                fprintf(ef, " cv=");
                for (int j = 0; j < g->bheight_uv; ++j)
                    fprintf(ef, "%s%u", j ? "," : "", (unsigned)b->neigh_left_recon_16bit[2][j]);
                if (rxy && *rxy) {
                    int rx = -1, ry = -1;
                    sscanf(rxy, "%d,%d", &rx, &ry);
                    if ((int)ctx->blk_org_x == rx && (int)ctx->blk_org_y == ry) {
                        fprintf(ef, " cub=");
                        for (int i = 0; i < g->bwidth_uv; ++i)
                            fprintf(ef, "%s%u", i ? "," : "", (unsigned)b->neigh_top_recon_16bit[1][i]);
                        fprintf(ef, " cvb=");
                        for (int i = 0; i < g->bwidth_uv; ++i)
                            fprintf(ef, "%s%u", i ? "," : "", (unsigned)b->neigh_top_recon_16bit[2][i]);
                    }
                }
            }
            fprintf(ef, "\n");
            fflush(ef);
        }
    }
}

/* ---- intra-prediction input interposer -----------------------------------
 * svt_av1_intra_prediction (enc_intra_prediction.c:569, exported T, called
 * cross-TU from product_coding_loop.c through the prediction tables) builds
 * the per-plane top/left neighbour strips inside its own frame, so the strips
 * cannot be hooked at predict_intra_block (intra-TU call). What CAN be read
 * from the wrap is their SOURCE: ctx->cb/cr_recon_na_16bit->top_array /
 * left_array at the rounded chroma origin — plus cand_bf->pred's origin
 * sample after the real call (the predicted pixel itself).
 * Env: SVT_NBDUMP_OUT + SVT_NBDUMP_XY="mi_row,mi_col" (luma mi of the block).
 * Pure pass-through when unset. */
EbErrorType __real_svt_av1_intra_prediction(uint8_t hbd_md, ModeDecisionContext* ctx, PictureControlSet* pcs,
                                            ModeDecisionCandidateBuffer* cand_bf);

EbErrorType __wrap_svt_av1_intra_prediction(uint8_t hbd_md, ModeDecisionContext* ctx, PictureControlSet* pcs,
                                            ModeDecisionCandidateBuffer* cand_bf) {
    ZEN_WRAP_FIRED(svt_av1_intra_prediction);
    EbErrorType r = __real_svt_av1_intra_prediction(hbd_md, ctx, pcs, cand_bf);
    const char* path = getenv("SVT_NBDUMP_OUT");
    if (path && *path && hbd_md && ctx->has_uv) {
        const char* xy = getenv("SVT_NBDUMP_XY");
        int px = -1, py = -1;
        if (xy && *xy)
            sscanf(xy, "%d,%d", &px, &py);
        if ((int)ctx->blk_org_y == py * 4 && (int)ctx->blk_org_x == px * 4) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                const int bw_uv   = ctx->blk_geom->bwidth_uv;
                const int bh_uv   = ctx->blk_geom->bheight_uv;
                const int org_u   = ctx->round_origin_x >> 1;
                const int org_v   = ctx->round_origin_y >> 1;
                const uint16_t* t = (const uint16_t*)ctx->cr_recon_na_16bit->top_array + org_u;
                const uint16_t* l = (const uint16_t*)ctx->cr_recon_na_16bit->left_array + org_v;
                fprintf(f,
                        "NBD org=(%u,%u) %ux%u uvorg=(%d,%d) %dx%d mode=%d uv=%d uvd=%d top=[",
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                        (int)block_size_wide[ctx->blk_geom->bsize],
                        (int)block_size_high[ctx->blk_geom->bsize], org_u, org_v, bw_uv, bh_uv,
                        (int)cand_bf->cand->block_mi.mode, (int)cand_bf->cand->block_mi.uv_mode,
                        (int)cand_bf->cand->block_mi.angle_delta[1]);
                for (int i = 0; i < 2 * bw_uv; ++i)
                    fprintf(f, "%s%u", i ? "," : "", (unsigned)t[i]);
                fprintf(f, "] left=[");
                for (int i = 0; i < 2 * bh_uv; ++i)
                    fprintf(f, "%s%u", i ? "," : "", (unsigned)l[i]);
                fprintf(f, "] pv=%u\n", (unsigned)((const uint16_t*)cand_bf->pred->v_buffer)[0]);
                fflush(f);
            }
        }
    }
    return r;
}

/* ---- chroma FAST-RATE interposer (issue #15, the last 2 unaligned cells) --
 * svt_aom_get_intra_uv_fast_rate (rd_cost.c:476, exported T).
 *
 * `search_best_mds3_uv_mode` (product_coding_loop.c:7452-7501) is `static`, so
 * its per-candidate argmin cannot be wrapped directly. But every input to that
 * argmin IS reachable:
 *   * coeff_rate / distortion per (uv_mode, uv angle delta) -> SVT_UVLOOP_OUT
 *     (the interposer below);
 *   * `cand_bf->fast_chroma_rate` -> THIS wrap, which is the exact call at
 *     :7485, once per (luma intra mode) x (uv candidate) pair, in list order;
 *   * `full_lambda` -> ctx->full_lambda_md[hbd_md] (:7307), dumped here too.
 * Join them and C's `uv_cost = RDCOST(full_lambda, coeff_rate + fast_chroma_
 * rate, distortion)` is reproducible to the bit, which is what comparing the
 * port's `NSQDBG UVTAB2` rows against C requires.
 *
 * The same function is also called from :3739 / :3903 / :3934 / :7000 / :7095 /
 * :7797 and rd_cost.c:621, so the dump carries `acc=` (use_accurate_cfl) and a
 * call ordinal; the :7485 rows are the contiguous run with acc=0 that walks the
 * uv list once per distinct luma mode.
 *
 * Env: SVT_UVRATE_OUT + optional SVT_UVRATE_XY="x,y" (unset / "all" = every
 * block). Pure pass-through when unset — the C tree stays PRISTINE. */
uint64_t __real_svt_aom_get_intra_uv_fast_rate(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                               ModeDecisionCandidateBuffer* cand_bf, bool use_accurate_cfl);

uint64_t __wrap_svt_aom_get_intra_uv_fast_rate(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                               ModeDecisionCandidateBuffer* cand_bf, bool use_accurate_cfl) {
    ZEN_WRAP_FIRED(svt_aom_get_intra_uv_fast_rate);
    const uint64_t r = __real_svt_aom_get_intra_uv_fast_rate(pcs, ctx, cand_bf, use_accurate_cfl);
    const char*    path = getenv("SVT_UVRATE_OUT");
    if (path && *path) {
        const char* xy  = getenv("SVT_UVRATE_XY");
        int         px = -1, py = -1;
        const int   all = !xy || !*xy || !strcmp(xy, "all");
        if (!all)
            sscanf(xy, "%d,%d", &px, &py);
        if (all || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py)) {
            static FILE*    f = NULL;
            static unsigned n = 0;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                fprintf(f,
                        "UVRATE n=%u org=(%u,%u) %ux%u luma=%d uv=%d uvd=%d acc=%d rate=%llu lambda=%llu "
                        "cflsigns=%d cflidx=%d indavail=%d hasuv=%d uvmode=%d indlast=%d skipdc=%d ivith=%d "
                        "mds3n=%u ibc=%d\n",
                        n++, (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                        block_size_wide[ctx->blk_geom->bsize], block_size_high[ctx->blk_geom->bsize],
                        (int)cand_bf->cand->block_mi.mode, (int)cand_bf->cand->block_mi.uv_mode,
                        (int)cand_bf->cand->block_mi.angle_delta[1], (int)use_accurate_cfl,
                        (unsigned long long)r,
                        (unsigned long long)ctx->full_lambda_md[ctx->hbd_md ? EB_10_BIT_MD : EB_8_BIT_MD],
                        (int)cand_bf->cand->block_mi.cfl_alpha_signs, (int)cand_bf->cand->block_mi.cfl_alpha_idx,
                        (int)ctx->ind_uv_avail, (int)ctx->has_uv, (int)ctx->uv_ctrls.uv_mode,
                        (int)ctx->uv_ctrls.ind_uv_last_mds, (int)ctx->uv_ctrls.skip_ind_uv_if_only_dc,
                        (int)ctx->uv_ctrls.inter_vs_intra_cost_th, (unsigned)ctx->md_stage_3_total_count,
                        (int)cand_bf->cand->block_mi.use_intrabc);
                fflush(f);
            }
        }
    }
    return r;
}

/* ---- chroma full-loop interposer ----------------------------------------
 * svt_aom_full_loop_uv (full_loop.c:2024, exported T; cross-TU callers in
 * product_coding_loop.c incl. the mds3 independent-uv search's per-uv
 * evaluations). Logging (cand uv/uvd + accumulated cb/cr bits+dist) at a
 * pinned block reveals the per-(uv) RD pairs C's uv-table argmin consumes.
 * Env: SVT_UVLOOP_OUT + SVT_UVLOOP_XY="x,y". One line per call.
 * SVT_UVLOOP_XY is OPTIONAL: unset (or "all") dumps EVERY block, which is what
 * localizing a neighbour-recon drift needs (the first divergent block is not
 * known in advance, so a pinned x,y cannot find it).
 *
 * `pu=/pv=` are cand_bf->pred's chroma ORIGIN samples, read BEFORE the real
 * call. cfl_prediction passes blk_chroma_origin_index == 0 (:6938), so index 0
 * IS the block's prediction origin. On the CfL-search calls (av1_cost_calc_cfl,
 * :3411/:3441) cand_bf->pred holds the DC BASE that svt_cfl_predict_* reads —
 * constant across every alpha of a block — so `pu/pv` is a direct, per-block
 * readout of the chroma DC prediction, i.e. of the chroma recon NEIGHBOUR state
 * feeding it. That is the one number needed to bisect a chroma recon drift from
 * outside the (static, un-wrappable) cfl_prediction family. */
void __real_svt_aom_full_loop_uv(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                 ModeDecisionCandidateBuffer* cand_bf, EbPictureBufferDesc* input_pic,
                                 COMPONENT_TYPE component_type, uint32_t chroma_qindex,
                                 uint64_t cb_full_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                                 uint64_t cr_full_distortion[DIST_TOTAL][DIST_CALC_TOTAL], uint64_t* cb_coeff_bits,
                                 uint64_t* cr_coeff_bits, bool is_full_loop);

void __wrap_svt_aom_full_loop_uv(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                 ModeDecisionCandidateBuffer* cand_bf, EbPictureBufferDesc* input_pic,
                                 COMPONENT_TYPE component_type, uint32_t chroma_qindex,
                                 uint64_t cb_full_distortion[DIST_TOTAL][DIST_CALC_TOTAL],
                                 uint64_t cr_full_distortion[DIST_TOTAL][DIST_CALC_TOTAL], uint64_t* cb_coeff_bits,
                                 uint64_t* cr_coeff_bits, bool is_full_loop) {
    ZEN_WRAP_FIRED(svt_aom_full_loop_uv);
    /* Prediction origin samples, captured BEFORE the real call so nothing the
     * full loop does can perturb them. */
    unsigned pu = 0, pv = 0;
    {
        const char* p0 = getenv("SVT_UVLOOP_OUT");
        if (p0 && *p0 && cand_bf->pred) {
            if (ctx->hbd_md) {
                pu = ((const uint16_t*)cand_bf->pred->u_buffer)[0];
                pv = ((const uint16_t*)cand_bf->pred->v_buffer)[0];
            } else {
                pu = cand_bf->pred->u_buffer[0];
                pv = cand_bf->pred->v_buffer[0];
            }
        }
    }
    __real_svt_aom_full_loop_uv(pcs, ctx, cand_bf, input_pic, component_type, chroma_qindex, cb_full_distortion,
                                cr_full_distortion, cb_coeff_bits, cr_coeff_bits, is_full_loop);
    const char* path = getenv("SVT_UVLOOP_OUT");
    const char* xy   = getenv("SVT_UVLOOP_XY");
    if (path && *path) {
        int px = -1, py = -1;
        /* xy unset / "all" => every block. */
        const int all = !xy || !*xy || !strcmp(xy, "all");
        if (!all)
            sscanf(xy, "%d,%d", &px, &py);
        if (all || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py)) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                fprintf(f,
                        "UVLOOP pic=%u org=(%u,%u) %ux%u mode=%d uv=%d uvd=%d full=%d cbb=%llu crb=%llu cbd=%llu crd=%llu "
                        "pu=%u pv=%u ueob=%u veob=%u ttuv=%u",
                        (unsigned)pcs->picture_number,
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, block_size_wide[ctx->blk_geom->bsize],
                        block_size_high[ctx->blk_geom->bsize], (int)cand_bf->cand->block_mi.mode,
                        (int)cand_bf->cand->block_mi.uv_mode, (int)cand_bf->cand->block_mi.angle_delta[1],
                        (int)is_full_loop, (unsigned long long)*cb_coeff_bits, (unsigned long long)*cr_coeff_bits,
                        (unsigned long long)cb_full_distortion[0][0], (unsigned long long)cr_full_distortion[0][0], pu,
                        pv, (unsigned)cand_bf->eob.u[0], (unsigned)cand_bf->eob.v[0],
                        (unsigned)cand_bf->cand->transform_type_uv);
                if (getenv("SVT_UVLOOP_COEFF") && cand_bf->quant) {
                    /* First 16 quantized + dequantized coeffs per plane —
                     * isolates whether a bits/dist diff is the residual
                     * input, the quantizer, or only the rate estimate. */
                    const int32_t* qu = (const int32_t*)cand_bf->quant->u_buffer;
                    const int32_t* qv = (const int32_t*)cand_bf->quant->v_buffer;
                    const int32_t* ru = (const int32_t*)cand_bf->rec_coeff->u_buffer;
                    const int32_t* rv = (const int32_t*)cand_bf->rec_coeff->v_buffer;
                    fprintf(f, " qc=");
                    for (int i = 0; i < 16; ++i) fprintf(f, "%d,", qu[i]);
                    fprintf(f, " qv=");
                    for (int i = 0; i < 16; ++i) fprintf(f, "%d,", qv[i]);
                    fprintf(f, " rc=");
                    for (int i = 0; i < 16; ++i) fprintf(f, "%d,", ru[i]);
                    fprintf(f, " rv=");
                    for (int i = 0; i < 16; ++i) fprintf(f, "%d,", rv[i]);
                    if (cand_bf->recon) {
                        const uint8_t* yu = cand_bf->recon->u_buffer;
                        const uint8_t* yv = cand_bf->recon->v_buffer;
                        fprintf(f, " ru8=");
                        for (int i = 0; i < 8; ++i) fprintf(f, "%d,", (int)yu[i]);
                        fprintf(f, " rv8=");
                        for (int i = 0; i < 8; ++i) fprintf(f, "%d,", (int)yv[i]);
                    }
                }
                fprintf(f, "\n");
                fflush(f);
            }
        }
    }
}

/* ---- PD0 full-cost interposer (task #95 partial-SB PD0 near-tie) ----------
 * svt_aom_full_cost_pd0 (rd_cost.c:1330) computes the LPD0 per-block RD used by
 * the partition pick (test_split_partition_pd0). The port models it in
 * pd0::lvl1_block_cost_rect; a straddling bottom-edge 16x16 node's edge-shape
 * (16x8) vs SPLIT (2x8x8) RD near-tie flips the partition on some cells. This
 * dumps C's (org, bsize, dist, coeff_bits, full_cost) per tested PD0 block so
 * the port's NSQDBG PD0 costs can be compared unit-for-unit. Env: SVT_PD0COST_
 * OUT (file) + optional SVT_PD0COST_SBY (only blocks whose SB row == that y).
 * Pure pass-through when unset — the C tree stays PRISTINE (link interposer). */
EbErrorType __real_svt_aom_full_cost_pd0(ModeDecisionContext* ctx, ModeDecisionCandidateBuffer* cand_bf,
                                         uint64_t* y_distortion, uint64_t lambda, uint64_t* y_coeff_bits);

EbErrorType __wrap_svt_aom_full_cost_pd0(ModeDecisionContext* ctx, ModeDecisionCandidateBuffer* cand_bf,
                                         uint64_t* y_distortion, uint64_t lambda, uint64_t* y_coeff_bits) {
    ZEN_WRAP_FIRED(svt_aom_full_cost_pd0);
    EbErrorType ret = __real_svt_aom_full_cost_pd0(ctx, cand_bf, y_distortion, lambda, y_coeff_bits);
    const char* path = getenv("SVT_PD0COST_OUT");
    if (path && *path) {
        const char* sby = getenv("SVT_PD0COST_SBY");
        const int   sb_y_filter = sby ? atoi(sby) : -1;
        const int   org_y = (int)ctx->blk_org_y;
        if (sb_y_filter < 0 || (org_y & ~63) == sb_y_filter) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                fprintf(f, "PD0COST poc=%u org=(%u,%u) %ux%u dist=%llu ybits=%llu cost=%llu lambda=%llu mv=%d,%d ref=%d\n",
                        (unsigned)ctx->sb_ptr->pcs->picture_number,
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y, block_size_wide[ctx->blk_geom->bsize],
                        block_size_high[ctx->blk_geom->bsize], (unsigned long long)y_distortion[0],
                        (unsigned long long)*y_coeff_bits, (unsigned long long)*(cand_bf->full_cost),
                        (unsigned long long)lambda,
                        (int)cand_bf->cand->block_mi.mv[0].y, (int)cand_bf->cand->block_mi.mv[0].x,
                        (int)cand_bf->cand->block_mi.ref_frame[0]);
                if (getenv("SVT_PD0PRED")) {
                    /* Winner's prediction block, row by row — joined against
                     * the port's PD0PRED on org+shape. */
                    const int bw_ = block_size_wide[ctx->blk_geom->bsize];
                    const int bh_ = block_size_high[ctx->blk_geom->bsize];
                    fprintf(f, "PD0PRED org=(%u,%u) %ux%u", (unsigned)ctx->blk_org_x,
                            (unsigned)ctx->blk_org_y, bw_, bh_);
                    for (int r = 0; r < bh_ && r < 4; ++r) {
                        fprintf(f, " r%d=", r);
                        for (int c = 0; c < bw_ && c < 16; ++c)
                            fprintf(f, "%d,", (int)cand_bf->pred->y_buffer[r * cand_bf->pred->y_stride + c]);
                    }
                    /* The reference block itself at (org + mv>>3) — integer-pel
                     * reads, which is what an integer MV's pred IS. */
                    const MvReferenceFrame rf_ = cand_bf->cand->block_mi.ref_frame[0];
                    EbPictureBufferDesc*  refp =
                        svt_aom_get_ref_pic_buffer(ctx->sb_ptr->pcs, rf_);
                    if (refp && refp->y_buffer) {
                        const int rx = (int)ctx->blk_org_x + (cand_bf->cand->block_mi.mv[0].x >> 3);
                        const int ry = (int)ctx->blk_org_y + (cand_bf->cand->block_mi.mv[0].y >> 3);
                        fprintf(f, " REF@%d,%d", rx, ry);
                        for (int r = 0; r < bh_ && r < 4; ++r) {
                            fprintf(f, " r%d=", r);
                            for (int c = 0; c < bw_ && c < 16; ++c)
                                fprintf(f, "%d,",
                                        (int)refp->y_buffer[(ry + r) * refp->y_stride + rx + c]);
                        }
                    }
                    fprintf(f, "\n");
                }
                fflush(f);
            }
        }
    }
    return ret;
}

/* ---- PD0 CONFIG interposer (video-arm PD0 localization, 2026-09-01) -------
 * `svt_aom_sig_deriv_enc_dec_pd0` (enc_mode_config.c:7207) resolves, per SB and
 * per PD0 pass, everything the PD0 partition search then runs with: the level
 * the detector left in `pd0_ctrls`, the subres step, the depth early-exit
 * thresholds, the rate-estimation level, and `pd0_use_src_samples`. §1h of
 * `docs/INTER-ENCODE-PLAN.md` measured four GUESSES at that configuration on
 * the video arm and none were good; this dumps what C actually resolved so the
 * port's PD0 can be compared field for field instead.
 *
 * Env: SVT_PD0CFG_OUT (file). Pure pass-through when unset; the C tree stays
 * pristine (link-time interposer, not a source edit).
 *
 * Output, one line per call (append across SBs and frames — cut at the frame
 * boundary yourself, same as SVT_CTREE_OUT):
 *   PD0CFG sb=<idx> org=(x,y) islice=<0|1> lvl=<Pd0Level> subres=<step>
 *          dev_th=<odd_to_even_deviation_th> split_th=<..> exit_th=<..>
 *          rate_lvl=<coeff_rate_est_lvl> qpoff=<lpd0_qp_offset>
 *          fastcoef=<pd0_fast_coeff_est_level> srcsamp=<0|1>
 *          pred_only=<pic_pred_depth_only> d4=<disallow_4x4> d8=<disallow_8x8>
 *          maxbs=<max_block_size> cb64=<is_complete_b64> bias=<parent_cost_bias>
 *          intra=<enable_intra>/<intra_mode_end>/<angular_pred_level>
 *          nsq=<md_disallow_nsq_search> subsafe=<is_subres_safe>
 *          dr=<depth_removal enabled>/<disallow_below_64x64>/<..32x32>/<..16x16>
 *          drlvl=<pcs->pic_depth_removal_level> fastlam=<fast_lambda_md[8bit]>
 *          pqp=<ppcs->picture_qp>
 *          med=<me_64x64_dist>/<me_32x32>/<me_16x16>/<me_8x8>
 *          mev=<me_8x8_cost_variance> refmin=<ref l0 sb_min_sq_size, 255 = none>
 *
 * The trailing block is exactly `set_depth_removal_level_controls`' input set
 * (enc_mode_config.c:2965), so the PORT's derivation can be joined field for
 * field instead of being fitted to the three output flags.
 */
void __real_svt_aom_sig_deriv_enc_dec_pd0(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx);

void __wrap_svt_aom_sig_deriv_enc_dec_pd0(SequenceControlSet* scs, PictureControlSet* pcs, ModeDecisionContext* ctx) {
    ZEN_WRAP_FIRED(svt_aom_sig_deriv_enc_dec_pd0);
    __real_svt_aom_sig_deriv_enc_dec_pd0(scs, pcs, ctx);
    /* ---- REFERENCE-PICTURE CODED-AREA STATS (frame-2 scoping, 2026-09-02) --
     * Env: SVT_REFSTATS_OUT (file). Pure pass-through when unset.
     *
     * WHAT THIS IS FOR. The port REFUSES the second inter frame because
     * `get_ref_hp_percentage` (rc_process.c:118) reads the REFERENCE
     * picture's `EbReferenceObject::hp_coded_area`, and that statistic —
     * with `skip_coded_area` and `intra_coded_area` — is accumulated per
     * coded block in `update_b` (coding_loop.c:1605-1638), normalised to a
     * percentage at rest_process.c:347 and copied onto the reference object
     * at :195. This port carries none of the three, and they pick
     * `allow_high_precision_mv` and `interpolation_search_level`, i.e. real
     * bitstream syntax. This line is what a port-side implementation joins
     * against: the values C actually put on the reference, per frame.
     *
     * Hosted on THIS wrapper rather than a new one because
     * `svt_aom_sig_deriv_enc_dec_pd0` runs once per superblock per frame,
     * AFTER the picture manager has bound the references — so the reference's
     * stats are final by the time it fires — and it is already wrapped. C's
     * own normalisation happens at the END of the REFERENCE's rest stage, so
     * a value read here belongs to a previous picture, never to this one.
     * `svt_aom_rest_kernel_iter` is the exported function that owns the
     * normalisation, but its argument is an opaque `void* context` whose
     * `RestContext` layout a shim would have to duplicate; this is the same
     * information without that coupling.
     *
     * One line per (frame, superblock); cut at the frame boundary yourself,
     * same as SVT_CTREE_OUT. `-1` in a reference field means "no reference in
     * that list". */
    {
        const char* rspath = getenv("SVT_REFSTATS_OUT");
        if (rspath && *rspath) {
            static FILE* rf = NULL;
            if (!rf) {
                rf = fopen(rspath, "a");
            }
            if (rf) {
                const EbReferenceObject* r0 = (pcs->slice_type != I_SLICE && pcs->ppcs->ref_list0_count_try &&
                                               pcs->ref_pic_ptr_array[REF_LIST_0][0])
                    ? (EbReferenceObject*)pcs->ref_pic_ptr_array[REF_LIST_0][0]->object_ptr
                    : NULL;
                const EbReferenceObject* r1 = (pcs->slice_type == B_SLICE && pcs->ppcs->ref_list1_count_try &&
                                               pcs->ref_pic_ptr_array[REF_LIST_1][0])
                    ? (EbReferenceObject*)pcs->ref_pic_ptr_array[REF_LIST_1][0]->object_ptr
                    : NULL;
                fprintf(rf,
                        "REFSTATS poc=%u sb=%u slice=%d l0cnt=%u l1cnt=%u "
                        "l0=%d/%d/%d/%d l1=%d/%d/%d/%d "
                        "refhp=%d refskip=%u refintra=%u\n",
                        (unsigned)pcs->picture_number,
                        (unsigned)ctx->sb_index,
                        (int)pcs->slice_type,
                        (unsigned)pcs->ppcs->ref_list0_count_try,
                        (unsigned)pcs->ppcs->ref_list1_count_try,
                        r0 ? (int)r0->slice_type : -1,
                        r0 ? (int)r0->intra_coded_area : -1,
                        r0 ? (int)r0->skip_coded_area : -1,
                        r0 ? (int)r0->hp_coded_area : -1,
                        r1 ? (int)r1->slice_type : -1,
                        r1 ? (int)r1->intra_coded_area : -1,
                        r1 ? (int)r1->skip_coded_area : -1,
                        r1 ? (int)r1->hp_coded_area : -1,
                        (int)pcs->ref_hp_percentage,
                        (unsigned)pcs->ref_skip_percentage,
                        (unsigned)pcs->ref_intra_percentage);
                fflush(rf);
            }
        }
    }

    const char* path = getenv("SVT_PD0CFG_OUT");
    if (!path || !*path) {
        return;
    }
    static FILE* f = NULL;
    if (!f) {
        f = fopen(path, "a");
    }
    if (!f) {
        return;
    }
    fprintf(f, "PD0REFCFG level=%u mode=%u s1=%u e1=%u s2=%u e2=%u limit=%u qscale=%u\n",
            (unsigned)pcs->pic_block_based_depth_refinement_level,
            (unsigned)ctx->depth_refinement_ctrls.mode,
            (unsigned)ctx->depth_refinement_ctrls.s1_parent_to_current_th,
            (unsigned)ctx->depth_refinement_ctrls.e1_sub_to_current_th,
            (unsigned)ctx->depth_refinement_ctrls.s2_parent_to_current_th,
            (unsigned)ctx->depth_refinement_ctrls.e2_sub_to_current_th,
            (unsigned)ctx->depth_refinement_ctrls.limit_max_min_to_pd0,
            (unsigned)scs->qp_based_th_scaling_ctrls.depths_qp_based_th_scaling);
    const B64Geom* b64 = &pcs->ppcs->b64_geom[ctx->sb_index];
    fprintf(f,
            "PD0CFG sb=%u org=(%u,%u) islice=%d lvl=%d subres=%u dev_th=%u split_th=%u exit_th=%u "
            "rate_lvl=%u qpoff=%d fastcoef=%u srcsamp=%d pred_only=%d d4=%d d8=%d maxbs=%u cb64=%d "
            "bias=%u intra=%u/%u/%u nsq=%d subsafe=%u dr=%d/%d/%d/%d "
            "drlvl=%u fastlam=%u pqp=%u med=%u/%u/%u/%u mev=%u refmin=%u\n",
            (unsigned)ctx->sb_index,
            (unsigned)ctx->sb_origin_x,
            (unsigned)ctx->sb_origin_y,
            (int)(pcs->slice_type == I_SLICE),
            (int)ctx->pd0_ctrls.pd0_level,
            (unsigned)ctx->subres_ctrls.step,
            (unsigned)ctx->subres_ctrls.odd_to_even_deviation_th,
            (unsigned)ctx->depth_early_exit_ctrls.split_cost_th,
            (unsigned)ctx->depth_early_exit_ctrls.early_exit_th,
            (unsigned)ctx->rate_est_ctrls.coeff_rate_est_lvl,
            (int)ctx->rate_est_ctrls.lpd0_qp_offset,
            (unsigned)ctx->rate_est_ctrls.pd0_fast_coeff_est_level,
            (int)ctx->pd0_use_src_samples,
            (int)ctx->pic_pred_depth_only,
            (int)ctx->disallow_4x4,
            (int)ctx->disallow_8x8,
            (unsigned)ctx->max_block_size,
            (int)b64->is_complete_b64,
            (unsigned)ctx->parent_cost_bias,
            (unsigned)ctx->intra_ctrls.enable_intra,
            (unsigned)ctx->intra_ctrls.intra_mode_end,
            (unsigned)ctx->intra_ctrls.angular_pred_level,
            (int)ctx->md_disallow_nsq_search,
            (unsigned)ctx->is_subres_safe,
            (int)ctx->depth_removal_ctrls.enabled,
            (int)ctx->depth_removal_ctrls.disallow_below_64x64,
            (int)ctx->depth_removal_ctrls.disallow_below_32x32,
            (int)ctx->depth_removal_ctrls.disallow_below_16x16,
            (unsigned)pcs->pic_depth_removal_level,
            (unsigned)ctx->fast_lambda_md[EB_8_BIT_MD],
            (unsigned)pcs->ppcs->picture_qp,
            (unsigned)pcs->ppcs->me_64x64_distortion[ctx->sb_index],
            (unsigned)pcs->ppcs->me_32x32_distortion[ctx->sb_index],
            (unsigned)pcs->ppcs->me_16x16_distortion[ctx->sb_index],
            (unsigned)pcs->ppcs->me_8x8_distortion[ctx->sb_index],
            (unsigned)pcs->ppcs->me_8x8_cost_variance[ctx->sb_index],
            (unsigned)(pcs->slice_type != I_SLICE && pcs->ref_pic_ptr_array[0][0]
                           ? ((EbReferenceObject*)pcs->ref_pic_ptr_array[0][0]->object_ptr)
                                 ->sb_min_sq_size[ctx->sb_index]
                           : 255));
    fflush(f);
}

/* ---------------------------------------------------------------------------
 * svt_av1_reset_cdf_symbol_counters — the END-OF-FRAME CDF STATE ORACLE.
 *
 * WHY THIS ONE FUNCTION. `packetization_process.c:741-744` is the only place
 * C saves a frame context for a LATER frame to start from:
 *
 *     svt_av1_reset_cdf_symbol_counters(pcs->ec_info[tile_idx]->ec->fc);
 *     ((EbReferenceObject*)...->object_ptr)->frame_context = *(...->ec->fc);
 *
 * so wrapping it and dumping the fc AFTER the real call gives EXACTLY the
 * bytes that land in the reference object — the state the next frame's
 * `reset_entropy_coding_picture` (ec_process.c:101-112) and
 * `init_frame_rate_tables` (md_config_process.c:299-310) copy back when
 * `primary_ref_frame != PRIMARY_REF_NONE`.
 *
 * That makes this the oracle for CDF CONTINUATION: the port's own saved state
 * can be compared field-for-field against it without decoding a bitstream, and
 * without needing the inter tile walk to work first.
 *
 * The counters are part of the answer, not noise: `update_cdf`'s adaptation
 * RATE reads `cdf[nsymbs]`, so a save that skipped the reset would make the
 * next frame adapt at the wrong speed from its first symbol.
 *
 * Output (SVT_FCTX_OUT, appended; one line per CDF array):
 *     FCTX <call#> <field> <count> <v0> <v1> ...
 * `<call#>` counts calls, so a 2-frame encode where only frame 0 is a
 * reference has a single block numbered 0. The port's twin dump
 * (SVTAV1_FCTX_OUT) uses the same field names and the same flat order.
 * ------------------------------------------------------------------------- */
void __real_svt_av1_reset_cdf_symbol_counters(FRAME_CONTEXT *fc);

#define FCTX_DUMP(f, n, name, arr)                                            \
    do {                                                                      \
        const AomCdfProb *_p = (const AomCdfProb *)(arr);                     \
        size_t            _n = sizeof(arr) / sizeof(AomCdfProb);              \
        fprintf((f), "FCTX %u %s %zu", (unsigned)(n), (name), _n);            \
        for (size_t _i = 0; _i < _n; _i++) fprintf((f), " %u", (unsigned)_p[_i]); \
        fputc('\n', (f));                                                     \
    } while (0)

static void fctx_dump_nmv(FILE *f, unsigned n, const char *prefix, const NmvContext *nmv) {
    char nm[96];
    snprintf(nm, sizeof(nm), "%s.joints", prefix);
    FCTX_DUMP(f, n, nm, nmv->joints_cdf);
    for (int i = 0; i < 2; i++) {
        snprintf(nm, sizeof(nm), "%s.comp%d.classes", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].classes_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.class0_fp", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].class0_fp_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.fp", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].fp_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.sign", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].sign_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.class0_hp", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].class0_hp_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.hp", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].hp_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.class0", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].class0_cdf);
        snprintf(nm, sizeof(nm), "%s.comp%d.bits", prefix, i);
        FCTX_DUMP(f, n, nm, nmv->comps[i].bits_cdf);
    }
}

void __wrap_svt_av1_reset_cdf_symbol_counters(FRAME_CONTEXT *fc) {
    ZEN_WRAP_FIRED(svt_av1_reset_cdf_symbol_counters);
    __real_svt_av1_reset_cdf_symbol_counters(fc);
    const char *path = getenv("SVT_FCTX_OUT");
    if (!path || !*path)
        return;
    static unsigned call_no = 0;
    FILE          *f        = fopen(path, "a");
    if (!f)
        return;
    unsigned n = call_no++;
    FCTX_DUMP(f, n, "txb_skip", fc->txb_skip_cdf);
    FCTX_DUMP(f, n, "eob_extra", fc->eob_extra_cdf);
    FCTX_DUMP(f, n, "dc_sign", fc->dc_sign_cdf);
    FCTX_DUMP(f, n, "eob_flag16", fc->eob_flag_cdf16);
    FCTX_DUMP(f, n, "eob_flag32", fc->eob_flag_cdf32);
    FCTX_DUMP(f, n, "eob_flag64", fc->eob_flag_cdf64);
    FCTX_DUMP(f, n, "eob_flag128", fc->eob_flag_cdf128);
    FCTX_DUMP(f, n, "eob_flag256", fc->eob_flag_cdf256);
    FCTX_DUMP(f, n, "eob_flag512", fc->eob_flag_cdf512);
    FCTX_DUMP(f, n, "eob_flag1024", fc->eob_flag_cdf1024);
    FCTX_DUMP(f, n, "coeff_base_eob", fc->coeff_base_eob_cdf);
    FCTX_DUMP(f, n, "coeff_base", fc->coeff_base_cdf);
    FCTX_DUMP(f, n, "coeff_br", fc->coeff_br_cdf);
    FCTX_DUMP(f, n, "newmv", fc->newmv_cdf);
    FCTX_DUMP(f, n, "zeromv", fc->zeromv_cdf);
    FCTX_DUMP(f, n, "refmv", fc->refmv_cdf);
    FCTX_DUMP(f, n, "drl", fc->drl_cdf);
    FCTX_DUMP(f, n, "inter_compound_mode", fc->inter_compound_mode_cdf);
    FCTX_DUMP(f, n, "compound_type", fc->compound_type_cdf);
    FCTX_DUMP(f, n, "wedge_idx", fc->wedge_idx_cdf);
    FCTX_DUMP(f, n, "interintra", fc->interintra_cdf);
    FCTX_DUMP(f, n, "wedge_interintra", fc->wedge_interintra_cdf);
    FCTX_DUMP(f, n, "interintra_mode", fc->interintra_mode_cdf);
    FCTX_DUMP(f, n, "motion_mode", fc->motion_mode_cdf);
    FCTX_DUMP(f, n, "obmc", fc->obmc_cdf);
    FCTX_DUMP(f, n, "palette_y_size", fc->palette_y_size_cdf);
    FCTX_DUMP(f, n, "palette_uv_size", fc->palette_uv_size_cdf);
    FCTX_DUMP(f, n, "palette_y_color_index", fc->palette_y_color_index_cdf);
    FCTX_DUMP(f, n, "palette_uv_color_index", fc->palette_uv_color_index_cdf);
    FCTX_DUMP(f, n, "palette_y_mode", fc->palette_y_mode_cdf);
    FCTX_DUMP(f, n, "palette_uv_mode", fc->palette_uv_mode_cdf);
    FCTX_DUMP(f, n, "comp_inter", fc->comp_inter_cdf);
    FCTX_DUMP(f, n, "single_ref", fc->single_ref_cdf);
    FCTX_DUMP(f, n, "comp_ref_type", fc->comp_ref_type_cdf);
    FCTX_DUMP(f, n, "uni_comp_ref", fc->uni_comp_ref_cdf);
    FCTX_DUMP(f, n, "comp_ref", fc->comp_ref_cdf);
    FCTX_DUMP(f, n, "comp_bwdref", fc->comp_bwdref_cdf);
    FCTX_DUMP(f, n, "txfm_partition", fc->txfm_partition_cdf);
    FCTX_DUMP(f, n, "compound_index", fc->compound_index_cdf);
    FCTX_DUMP(f, n, "comp_group_idx", fc->comp_group_idx_cdf);
    FCTX_DUMP(f, n, "skip_mode", fc->skip_mode_cdfs);
    FCTX_DUMP(f, n, "skip", fc->skip_cdfs);
    FCTX_DUMP(f, n, "intra_inter", fc->intra_inter_cdf);
    fctx_dump_nmv(f, n, "nmvc", &fc->nmvc);
    fctx_dump_nmv(f, n, "ndvc", &fc->ndvc);
    FCTX_DUMP(f, n, "intrabc", fc->intrabc_cdf);
    FCTX_DUMP(f, n, "seg.tree", fc->seg.tree_cdf);
    FCTX_DUMP(f, n, "seg.pred", fc->seg.pred_cdf);
    FCTX_DUMP(f, n, "seg.spatial_pred", fc->seg.spatial_pred_seg_cdf);
    FCTX_DUMP(f, n, "filter_intra", fc->filter_intra_cdfs);
    FCTX_DUMP(f, n, "filter_intra_mode", fc->filter_intra_mode_cdf);
    FCTX_DUMP(f, n, "switchable_restore", fc->switchable_restore_cdf);
    FCTX_DUMP(f, n, "wiener_restore", fc->wiener_restore_cdf);
    FCTX_DUMP(f, n, "sgrproj_restore", fc->sgrproj_restore_cdf);
    FCTX_DUMP(f, n, "y_mode", fc->y_mode_cdf);
    FCTX_DUMP(f, n, "uv_mode", fc->uv_mode_cdf);
    FCTX_DUMP(f, n, "partition", fc->partition_cdf);
    FCTX_DUMP(f, n, "switchable_interp", fc->switchable_interp_cdf);
    FCTX_DUMP(f, n, "kf_y", fc->kf_y_cdf);
    FCTX_DUMP(f, n, "angle_delta", fc->angle_delta_cdf);
    FCTX_DUMP(f, n, "tx_size", fc->tx_size_cdf);
    FCTX_DUMP(f, n, "delta_q", fc->delta_q_cdf);
    FCTX_DUMP(f, n, "delta_lf_multi", fc->delta_lf_multi_cdf);
    FCTX_DUMP(f, n, "delta_lf", fc->delta_lf_cdf);
    FCTX_DUMP(f, n, "intra_ext_tx", fc->intra_ext_tx_cdf);
    FCTX_DUMP(f, n, "inter_ext_tx", fc->inter_ext_tx_cdf);
    FCTX_DUMP(f, n, "cfl_sign", fc->cfl_sign_cdf);
    FCTX_DUMP(f, n, "cfl_alpha", fc->cfl_alpha_cdf);
    fflush(f);
    fclose(f);
}


/* ---------------------------------------------------------------------------
 * SVT_HME_OUT — C's per-b64 HME pyramid state, straight out of `MeContext`.
 *
 * WHY: `docs/INTER-ENCODE-PLAN.md` §1z12 localized the port's open-loop ME
 * defect to HME LEVEL 0 on the SECOND superblock column, but nothing had ever
 * measured C's own level-0 search centres — `hme_level_0` and `hme_level0_b64`
 * are both `static`, so the only exported vantage point is the per-b64 entry
 * `svt_aom_motion_estimation_b64`, which returns with the whole pyramid still
 * live in `me_ctx`.
 *
 * Env: SVT_HME_OUT (file). Pure pass-through when unset.
 *
 * One line per b64 per call (appends across frames — cut at the frame boundary
 * yourself, same as SVT_CTREE_OUT):
 *   HME b64=<idx> org=(x,y) bw=<b64_width> bh=<b64_height> meth=<hme_search_method>
 *       nw=<num_hme_sa_w> nh=<num_hme_sa_h>
 *       l0sa=<min_w>x<min_h>/<max_w>x<max_h>
 *       q[<sr_w>][<sr_h>] l0=(x,y):<sad> l1=(x,y):<sad> l2=(x,y):<sad>  (one group per quadrant)
 *       fin=(hme_sc_x,hme_sc_y):<hme_sad> doref=<0|1>
 *       src16=<16 bytes of row 0 of sixteenth_b64_buffer, hex>
 *       src16sum=<sum of the block's block_width*block_height sixteenth samples>
 *
 * The `src16` fields exist because the port's sixteenth pyramid is built by its
 * OWN two-stage decimation; a level-0 disagreement is only a SEARCH defect if
 * the two sides are searching the same planes, and this is the cheapest way to
 * prove that rather than assume it.
 * ------------------------------------------------------------------------- */
EbErrorType __real_svt_aom_motion_estimation_b64(PictureParentControlSet* pcs, uint32_t b64_index,
                                                 uint32_t b64_origin_x, uint32_t b64_origin_y, MeContext* me_ctx,
                                                 EbPictureBufferDesc* input_ptr);

EbErrorType __wrap_svt_aom_motion_estimation_b64(PictureParentControlSet* pcs, uint32_t b64_index,
                                                 uint32_t b64_origin_x, uint32_t b64_origin_y, MeContext* me_ctx,
                                                 EbPictureBufferDesc* input_ptr) {
    ZEN_WRAP_FIRED(svt_aom_motion_estimation_b64);
    EbErrorType rc = __real_svt_aom_motion_estimation_b64(pcs, b64_index, b64_origin_x, b64_origin_y, me_ctx,
                                                          input_ptr);
    const char* path = getenv("SVT_HME_OUT");
    if (!path || !*path) {
        return rc;
    }
    static FILE* f = NULL;
    if (!f) {
        f = fopen(path, "a");
    }
    if (!f) {
        return rc;
    }
    fprintf(f,
            "HME b64=%u org=(%u,%u) bw=%u bh=%u meth=%u nw=%u nh=%u l0sa=%ux%u/%ux%u",
            (unsigned)b64_index,
            (unsigned)b64_origin_x,
            (unsigned)b64_origin_y,
            (unsigned)me_ctx->b64_width,
            (unsigned)me_ctx->b64_height,
            (unsigned)me_ctx->hme_search_method,
            (unsigned)me_ctx->num_hme_sa_w,
            (unsigned)me_ctx->num_hme_sa_h,
            (unsigned)me_ctx->hme_l0_sa.sa_min.width,
            (unsigned)me_ctx->hme_l0_sa.sa_min.height,
            (unsigned)me_ctx->hme_l0_sa.sa_max.width,
            (unsigned)me_ctx->hme_l0_sa.sa_max.height);
    for (uint32_t h = 0; h < me_ctx->num_hme_sa_h; h++) {
        for (uint32_t w = 0; w < me_ctx->num_hme_sa_w; w++) {
            fprintf(f,
                    " q[%u][%u] l0=(%d,%d):%llu l1=(%d,%d):%llu l2=(%d,%d):%llu",
                    (unsigned)w,
                    (unsigned)h,
                    (int)me_ctx->x_hme_level0_search_center[0][0][w][h],
                    (int)me_ctx->y_hme_level0_search_center[0][0][w][h],
                    (unsigned long long)me_ctx->hme_level0_sad[0][0][w][h],
                    (int)me_ctx->x_hme_level1_search_center[0][0][w][h],
                    (int)me_ctx->y_hme_level1_search_center[0][0][w][h],
                    (unsigned long long)me_ctx->hme_level1_sad[0][0][w][h],
                    (int)me_ctx->x_hme_level2_search_center[0][0][w][h],
                    (int)me_ctx->y_hme_level2_search_center[0][0][w][h],
                    (unsigned long long)me_ctx->hme_level2_sad[0][0][w][h]);
        }
    }
    fprintf(f,
            " fin=(%d,%d):%llu doref=%u",
            (int)me_ctx->search_results[0][0].hme_sc_x,
            (int)me_ctx->search_results[0][0].hme_sc_y,
            (unsigned long long)me_ctx->search_results[0][0].hme_sad,
            (unsigned)me_ctx->search_results[0][0].do_ref);
    if (me_ctx->sixteenth_b64_buffer) {
        const uint32_t bw   = me_ctx->b64_width >> 2;
        const uint32_t bh   = me_ctx->b64_height >> 2;
        const uint32_t strd = me_ctx->sixteenth_b64_buffer_stride;
        fprintf(f, " src16=");
        for (uint32_t i = 0; i < bw; i++) {
            fprintf(f, "%02x", (unsigned)me_ctx->sixteenth_b64_buffer[i]);
        }
        unsigned long long sum = 0;
        for (uint32_t r = 0; r < bh; r++) {
            for (uint32_t c = 0; c < bw; c++) {
                sum += me_ctx->sixteenth_b64_buffer[r * strd + c];
            }
        }
        fprintf(f, " src16sum=%llu src16stride=%u", sum, (unsigned)strd);
    }
    fprintf(f, "\n");
    /* The whole ME signal set `svt_aom_sig_deriv_me` resolved, so the port's
     * own derivation can be JOINED field for field instead of guessed at. */
    fprintf(f,
            "MESIG b64=%u hme=%u/%u/%u/%u hmeth=%u meth=%u"
            " mesa=%ux%u/%ux%u l1sa=%ux%u l2sa=%ux%u"
            " prehme=%u/%u/%u sa0=%ux%u/%ux%u sa1=%ux%u/%ux%u"
            " earlyexit=%u staticth=%u prevexit=%u redl0=%u/%u"
            " mesr=%u/%u/%u/%u/%u/%u/%u me8x8var=%u/%u/%u/%u"
            " mvadj=%u/%u/%u/%u prune=%u/%u/%u/%u/%u/%u/%u"
            " tli=%u isref=%u nlist=%u nref=%u/%u prunecand=%d ubuc=%u scboost=%u\n",
            (unsigned)b64_index,
            (unsigned)me_ctx->enable_hme_flag,
            (unsigned)me_ctx->enable_hme_level0_flag,
            (unsigned)me_ctx->enable_hme_level1_flag,
            (unsigned)me_ctx->enable_hme_level2_flag,
            (unsigned)me_ctx->hme_search_method,
            (unsigned)me_ctx->me_search_method,
            (unsigned)me_ctx->me_sa.sa_min.width,
            (unsigned)me_ctx->me_sa.sa_min.height,
            (unsigned)me_ctx->me_sa.sa_max.width,
            (unsigned)me_ctx->me_sa.sa_max.height,
            (unsigned)me_ctx->hme_l1_sa.width,
            (unsigned)me_ctx->hme_l1_sa.height,
            (unsigned)me_ctx->hme_l2_sa.width,
            (unsigned)me_ctx->hme_l2_sa.height,
            (unsigned)me_ctx->prehme_ctrl.enable,
            (unsigned)me_ctx->prehme_ctrl.skip_search_line,
            (unsigned)me_ctx->prehme_ctrl.l1_early_exit,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[0].sa_min.width,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[0].sa_min.height,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[0].sa_max.width,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[0].sa_max.height,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[1].sa_min.width,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[1].sa_min.height,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[1].sa_max.width,
            (unsigned)me_ctx->prehme_ctrl.prehme_sa_cfg[1].sa_max.height,
            (unsigned)me_ctx->me_early_exit_th,
            (unsigned)me_ctx->me_static_b64_th,
            (unsigned)me_ctx->prev_me_stage_based_exit_th,
            (unsigned)me_ctx->reduce_hme_l0_sr_th_min,
            (unsigned)me_ctx->reduce_hme_l0_sr_th_max,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.enable_me_sr_adjustment,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.reduce_me_sr_based_on_mv_length_th,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.stationary_hme_sad_abs_th,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.stationary_me_sr_divisor,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.reduce_me_sr_based_on_hme_sad_abs_th,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.me_sr_divisor_for_low_hme_sad,
            (unsigned)me_ctx->me_sr_adjustment_ctrls.distance_based_hme_resizing,
            (unsigned)me_ctx->me_8x8_var_ctrls.enabled,
            (unsigned)me_ctx->me_8x8_var_ctrls.me_sr_div4_th,
            (unsigned)me_ctx->me_8x8_var_ctrls.me_sr_div2_th,
            (unsigned)me_ctx->me_8x8_var_ctrls.me_sr_mult2_th,
            (unsigned)me_ctx->mv_based_sa_adj.enabled,
            (unsigned)me_ctx->mv_based_sa_adj.nearest_ref_only,
            (unsigned)me_ctx->mv_based_sa_adj.mv_size_th,
            (unsigned)me_ctx->mv_based_sa_adj.sa_multiplier,
            (unsigned)me_ctx->me_hme_prune_ctrls.enable_me_hme_ref_pruning,
            (unsigned)me_ctx->me_hme_prune_ctrls.prune_ref_if_hme_sad_dev_bigger_than_th,
            (unsigned)me_ctx->me_hme_prune_ctrls.prune_ref_if_me_sad_dev_bigger_than_th,
            (unsigned)me_ctx->me_hme_prune_ctrls.zz_sad_th,
            (unsigned)me_ctx->me_hme_prune_ctrls.zz_sad_pct,
            (unsigned)me_ctx->me_hme_prune_ctrls.phme_sad_th,
            (unsigned)me_ctx->me_hme_prune_ctrls.phme_sad_pct,
            (unsigned)me_ctx->temporal_layer_index,
            (unsigned)me_ctx->is_ref,
            (unsigned)me_ctx->num_of_list_to_search,
            (unsigned)me_ctx->num_of_ref_pic_to_search[0],
            (unsigned)me_ctx->num_of_ref_pic_to_search[1],
            (int)me_ctx->prune_me_candidates_th,
            (unsigned)me_ctx->use_best_unipred_cand_only,
            (unsigned)me_ctx->sc_class_me_boost);
    fprintf(f,
            "PHME b64=%u p0=(%d,%d):%llu v=%u sa=%ux%u p1=(%d,%d):%llu v=%u sa=%ux%u"
            " done=%u/%u zz=%u\n",
            (unsigned)b64_index,
            (int)me_ctx->prehme_data[0][0][0].best_mv.x,
            (int)me_ctx->prehme_data[0][0][0].best_mv.y,
            (unsigned long long)me_ctx->prehme_data[0][0][0].sad,
            (unsigned)me_ctx->prehme_data[0][0][0].valid,
            (unsigned)me_ctx->prehme_data[0][0][0].sa.width,
            (unsigned)me_ctx->prehme_data[0][0][0].sa.height,
            (int)me_ctx->prehme_data[0][0][1].best_mv.x,
            (int)me_ctx->prehme_data[0][0][1].best_mv.y,
            (unsigned long long)me_ctx->prehme_data[0][0][1].sad,
            (unsigned)me_ctx->prehme_data[0][0][1].valid,
            (unsigned)me_ctx->prehme_data[0][0][1].sa.width,
            (unsigned)me_ctx->prehme_data[0][0][1].sa.height,
            (unsigned)me_ctx->performed_phme[0][0][0],
            (unsigned)me_ctx->performed_phme[0][0][1],
            (unsigned)me_ctx->zz_sad[0][0]);
    if (pcs->pa_me_data == NULL || pcs->pa_me_data->me_results[b64_index] == NULL) {
        /* Temporal-filtering ME runs the same entry point with no per-SB
         * results array — nothing below is populated. */
        fflush(f);
        return rc;
    }
    {
        const uint32_t mv64 = me_ctx->p_sb_best_mv[0][0][0];
        fprintf(f,
                "MERES b64=%u d64=%u d32=%u/%u/%u/%u bestsad64=%u bestmv64=(%d,%d)"
                " redivisor=%u mecand=%u\n",
                (unsigned)b64_index,
                (unsigned)me_ctx->me_distortion[0],
                (unsigned)me_ctx->me_distortion[1],
                (unsigned)me_ctx->me_distortion[2],
                (unsigned)me_ctx->me_distortion[3],
                (unsigned)me_ctx->me_distortion[4],
                (unsigned)me_ctx->p_sb_best_sad[0][0][0],
                (int)(int16_t)(mv64 & 0xFFFF),
                (int)(int16_t)(mv64 >> 16),
                (unsigned)me_ctx->reduce_me_sr_divisor[0][0],
                (unsigned)pcs->pa_me_data->me_results[b64_index]->total_me_candidate_index[0]);
        const uint32_t mv64l1 = me_ctx->p_sb_best_mv[1][0][0];
        fprintf(f,
                "MEL1 b64=%u l1sad64=%u l1mv64=(%d,%d) l1doref=%u l1hme=(%d,%d):%llu"
                " l1ref=%p l0ref=%p l1div=%u mv0=(%d,%d) mvl1=(%d,%d)\n",
                (unsigned)b64_index,
                (unsigned)me_ctx->p_sb_best_sad[1][0][0],
                (int)(int16_t)(mv64l1 & 0xFFFF),
                (int)(int16_t)(mv64l1 >> 16),
                (unsigned)me_ctx->search_results[1][0].do_ref,
                (int)me_ctx->search_results[1][0].hme_sc_x,
                (int)me_ctx->search_results[1][0].hme_sc_y,
                (unsigned long long)me_ctx->search_results[1][0].hme_sad,
                (void*)me_ctx->me_ds_ref_array[1][0].picture_ptr,
                (void*)me_ctx->me_ds_ref_array[0][0].picture_ptr,
                (unsigned)me_ctx->reduce_me_sr_divisor[1][0],
                (int)pcs->pa_me_data->me_results[b64_index]
                    ->me_mv_array[0 * pcs->pa_me_data->max_refs + 0]
                    .x,
                (int)pcs->pa_me_data->me_results[b64_index]
                    ->me_mv_array[0 * pcs->pa_me_data->max_refs + 0]
                    .y,
                (int)pcs->pa_me_data->me_results[b64_index]
                    ->me_mv_array[0 * pcs->pa_me_data->max_refs + pcs->pa_me_data->max_l0]
                    .x,
                (int)pcs->pa_me_data->me_results[b64_index]
                    ->me_mv_array[0 * pcs->pa_me_data->max_refs + pcs->pa_me_data->max_l0]
                    .y);
    }
    /* ---- the ME CANDIDATE ARRAY for block offset 0 (b64 granularity) -----
     * `docs/INTER-ENCODE-PLAN.md` §1z14 needs to know which LIST each
     * surviving ME candidate names, because `inject_new_candidates` turns a
     * candidate's `direction` into its reference frame — and the whole
     * question of whether C's coded `rf` comes from ME or from PME turns on
     * that. `mecand` above is only the COUNT. */
    {
        const MeCandidate* ca = pcs->pa_me_data->me_results[b64_index]->me_candidate_array;
        const uint8_t      n  = pcs->pa_me_data->me_results[b64_index]->total_me_candidate_index[0];
        fprintf(f, "MECAND b64=%u maxrefs=%u maxl0=%u maxcand=%u n=%u c=[",
                (unsigned)b64_index, (unsigned)pcs->pa_me_data->max_refs,
                (unsigned)pcs->pa_me_data->max_l0, (unsigned)pcs->pa_me_data->max_cand,
                (unsigned)n);
        for (uint8_t i = 0; i < n; i++) {
            const MeCandidate* c = &ca[0 * pcs->pa_me_data->max_cand + i];
            fprintf(f, "%s%u:dir=%u l0=%u l1=%u rl0=%u rl1=%u", i ? "," : "", (unsigned)i,
                    (unsigned)c->direction, (unsigned)c->ref_idx_l0, (unsigned)c->ref_idx_l1,
                    (unsigned)c->ref0_list, (unsigned)c->ref1_list);
        }
        fprintf(f, "]\n");
    }
    fflush(f);
    return rc;
}

/* ===================================================================
 * SVT_SUBPEL_OUT — the PER-(block, list, ref, stage) join point for the
 * MD motion searches (`docs/INTER-ENCODE-PLAN.md` §1z14).
 *
 * WHY IT IS NOT THE `svt_aom_update_mi_map` DUMP. `SVT_INJCFG_OUT`'s
 * `PMEST` line reads `ctx->mvp_array` / `fp_me_mv` / `best_pme_mv` at
 * neighbour-array update time, which is AFTER the whole depth's blocks
 * have been searched — so those fields belong to whatever block MD
 * happened to process last, not to the block the line names. This
 * interposer fires INSIDE the search, once per (list_idx, ref_idx,
 * search_stage), with `ctx` still holding that reference's own state.
 *
 * `svt_av1_find_best_sub_pixel_tree_pruned` is EXPORTED (mcomp.h:104) and
 * is the only sub-pel entry `md_subpel_search` reaches at the presets this
 * campaign uses (`subpel_search_method == SUBPEL_TREE_PRUNED`).
 * `search_stage` separates the two callers: SPEL_ME is
 * `read_refine_me_mvs`, SPEL_PME is `pme_search`.
 * =================================================================== */
int __real_svt_av1_find_best_sub_pixel_tree_pruned(void* ictx, MacroBlockD* xd, const struct AV1Common* const cm,
                                                   SUBPEL_MOTION_SEARCH_PARAMS* ms_params, Mv start_mv, Mv* bestmv,
                                                   BlockSize bsize);

int __wrap_svt_av1_find_best_sub_pixel_tree_pruned(void* ictx, MacroBlockD* xd, const struct AV1Common* const cm,
                                                   SUBPEL_MOTION_SEARCH_PARAMS* ms_params, Mv start_mv, Mv* bestmv,
                                                   BlockSize bsize) {
    ZEN_WRAP_FIRED(svt_av1_find_best_sub_pixel_tree_pruned);
    const int rc = __real_svt_av1_find_best_sub_pixel_tree_pruned(ictx, xd, cm, ms_params, start_mv, bestmv, bsize);
    const char*  path = getenv("SVT_SUBPEL_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f)
        f = fopen(path, "w");
    if (f && ictx) {
        const ModeDecisionContext* ctx = (const ModeDecisionContext*)ictx;
        const uint8_t              li  = (uint8_t)ms_params->list_idx;
        const uint8_t              ri  = (uint8_t)ms_params->ref_idx;
        fprintf(f,
                "SUBPEL stage=%d org=(%u,%u) bsize=%d bw=%u bh=%u sq=%u li=%u ri=%u"
                " start=(%d,%d) best=(%d,%d) err=%d dist=%d mvc0=%d refmv=(%d,%d)"
                " epb=%d spb=%d mct=%d flam=%u fastlam=%u"
                " fpme=(%d,%d) subme=(%d,%d) fpdist=%u pscost=%u"
                " mvpn=%d bestidx=%d bestdist=%u mvp=",
                (int)ms_params->search_stage, (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                (int)bsize, (unsigned)ctx->blk_geom->bwidth, (unsigned)ctx->blk_geom->bheight,
                (unsigned)ctx->blk_geom->sq_size, (unsigned)li, (unsigned)ri,
                (int)start_mv.y, (int)start_mv.x, (int)bestmv->y, (int)bestmv->x, rc,
                -1,
                (ms_params->mv_cost_params.mvcost && ms_params->mv_cost_params.mvcost[0])
                    ? svt_aom_mv_err_cost(ZEN_MV_ARG(start_mv), ms_params->mv_cost_params.ref_mv,
                                          ms_params->mv_cost_params.mvjcost,
                                          (const int* const*)ms_params->mv_cost_params.mvcost,
                                          ms_params->mv_cost_params.error_per_bit)
                    : -1,
                (int)ZEN_MV_FIELD(ms_params->mv_cost_params.ref_mv, y), (int)ZEN_MV_FIELD(ms_params->mv_cost_params.ref_mv, x),
                (int)ms_params->mv_cost_params.error_per_bit,
                (int)ms_params->mv_cost_params.sad_per_bit,
                (int)ms_params->mv_cost_params.mv_cost_type,
                (unsigned)ctx->full_lambda_md[0], (unsigned)ctx->fast_lambda_md[0],
                (int)ctx->fp_me_mv[li][ri].y, (int)ctx->fp_me_mv[li][ri].x,
                (int)ctx->sub_me_mv[li][ri].y, (int)ctx->sub_me_mv[li][ri].x,
                (unsigned)ctx->fp_me_dist[li][ri], (unsigned)ctx->post_subpel_me_mv_cost[li][ri],
                (int)ctx->mvp_count[li][ri], (int)ctx->best_fp_mvp_idx[li][ri],
                (unsigned)ctx->best_fp_mvp_dist[li][ri]);
        for (int k = 0; k < ctx->mvp_count[li][ri]; k++) {
            fprintf(f, "%s(%d,%d)", k ? "," : "", (int)ctx->mvp_array[li][ri][k].y,
                    (int)ctx->mvp_array[li][ri][k].x);
        }
        fprintf(f, "\n");
        fflush(f);
    }
    return rc;
}

/* ---------------------------------------------------------------------------
 * svt_av1_compute_qdelta_by_rate — THE RATE-FACTOR QINDEX DELTA PROBE.
 *
 * WHY. `docs/UNWIRED-PORTED-CODE-2026-09-04.md` item 1 states that C calls
 * this "on every inter frame in CRF/CQP, the port's only supported RC mode",
 * and that the port therefore encodes every inter frame at the wrong
 * `base_q_idx`. That is a claim about a CALL, so it is settled by watching the
 * call, not by reading the ladder.
 *
 * Reading the ladder says it should never fire on the inter campaign's grid:
 * `svt_av1_rc_calc_qindex_crf_cqp` (rc_crf_cqp.c:490) only reaches
 * `crf_qindex_calc` — the sole route to `adjust_active_best_and_worst_quality`
 * (:355) -> `svt_av1_frame_type_qdelta` (:177) -> here — when
 * `ppcs->tpl_ctrls.enable`, and `get_tpl` (enc_handle.c:3665) returns 0 for
 * `pred_structure == LOW_DELAY`, which is every cell of that grid.
 *
 * The probe exists to make that a MEASUREMENT with a positive control: a
 * RANDOM_ACCESS run must produce lines, a LOW_DELAY run must produce none.
 * A silent zero from a probe that never fires anywhere proves nothing
 * (`WORKING-ON-THIS.md` §5).
 *
 * Env: SVT_QDELTA_OUT (file). Pure pass-through when unset.
 * ------------------------------------------------------------------------- */
int __real_svt_av1_compute_qdelta_by_rate(struct RATE_CONTROL* rc, FrameType frame_type, int qindex,
                                          double rate_target_ratio, int bit_depth, int is_screen_content_type);

int __wrap_svt_av1_compute_qdelta_by_rate(struct RATE_CONTROL* rc, FrameType frame_type, int qindex,
                                          double rate_target_ratio, int bit_depth, int is_screen_content_type) {
    ZEN_WRAP_FIRED(svt_av1_compute_qdelta_by_rate);
    const int ret = __real_svt_av1_compute_qdelta_by_rate(
        rc, frame_type, qindex, rate_target_ratio, bit_depth, is_screen_content_type);
    const char*  path = getenv("SVT_QDELTA_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f) {
        f = fopen(path, "a");
    }
    if (f) {
        fprintf(f,
                "QDELTA ft=%d q=%d ratio=%.6f bd=%d sc=%d best=%d worst=%d -> delta=%d\n",
                (int)frame_type,
                qindex,
                rate_target_ratio,
                bit_depth,
                is_screen_content_type,
                rc ? ((RATE_CONTROL*)rc)->best_quality : -1,
                rc ? ((RATE_CONTROL*)rc)->worst_quality : -1,
                ret);
        fflush(f);
    }
    return ret;
}

/* ---------------------------------------------------------------------------
 * SVT_GM_OUT — C's GLOBAL-MOTION decision, per frame and per reference.
 *
 * WHY: the port refuses every inter frame at preset <= 4 because
 * `svt_aom_derive_gm_level` is non-zero there, and nothing had ever measured
 * what C's search actually PRODUCES on a cell in that band. The whole GM chain
 * below `svt_aom_global_motion_estimation` is `static` (`compute_global_motion`)
 * or takes a `PictureParentControlSet*` (`gm_compute_correspondence`), so the
 * only exported vantage point is the frame-level entry itself, which returns
 * with `pcs->global_motion_estimation[][]`, `pcs->is_global_motion[][]` and
 * `pcs->is_gm_on` all final.
 *
 * `me_process.c:267` calls it once per inter picture, after ME, so the inputs
 * it keys on (`rc_me_distortion`, `rc_me_allow_gm`) are also final and are
 * dumped alongside — a port that reproduces the OUTPUT off different INPUTS
 * would be agreeing by luck.
 *
 * Env: SVT_GM_OUT (file). Pure pass-through when unset. Appends.
 *
 * Two line kinds per call:
 *   GMFRAME poc=<n> b64=<count> total_me_sad=<v> avg_me_sad=<v> total_gm_sbs=<v>
 *           ds=<gm_downsample_level> is_gm_on=<0|1>
 *           ctrls=en/idexit/start/end/skipid/bypass/steps/dslvl/corners/chess/
 *                 matchsz/injpsq/pp/refidx0/rfnexit/corrmethod
 *           try=<ref_list0_count_try>/<ref_list1_count_try>
 *   GMREF poc=<n> list=<l> ref=<r> wmtype=<0..3> is_global=<0|1>
 *         wmmat=<m0>,<m1>,<m2>,<m3>,<m4>,<m5> abgd=<a>,<b>,<g>,<d> invalid=<v>
 * ------------------------------------------------------------------------- */
void __real_svt_aom_global_motion_estimation(PictureParentControlSet* pcs, EbPictureBufferDesc* input_pic);

void __wrap_svt_aom_global_motion_estimation(PictureParentControlSet* pcs, EbPictureBufferDesc* input_pic) {
    ZEN_WRAP_FIRED(svt_aom_global_motion_estimation);
    /* Snapshot the ME-derived inputs BEFORE the call — the real function does
     * not modify them, but reading them after would not prove that. */
    uint32_t total_me_sad = 0;
    uint32_t total_gm_sbs = 0;
    for (uint16_t b = 0; b < pcs->b64_total_count; ++b) {
        total_me_sad += pcs->rc_me_distortion[b];
        total_gm_sbs += pcs->rc_me_allow_gm[b];
    }
    __real_svt_aom_global_motion_estimation(pcs, input_pic);

    const char*  path = getenv("SVT_GM_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f) {
        f = fopen(path, "a");
    }
    if (!f) {
        return;
    }
    const uint32_t avg = total_me_sad / (input_pic->width * input_pic->height);
    fprintf(f,
            "GMFRAME poc=%u b64=%u total_me_sad=%u avg_me_sad=%u total_gm_sbs=%u ds=%u is_gm_on=%d"
            " ctrls=%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u/%u try=%u/%u\n",
            (unsigned)pcs->picture_number,
            (unsigned)pcs->b64_total_count,
            (unsigned)total_me_sad,
            (unsigned)avg,
            (unsigned)total_gm_sbs,
            (unsigned)pcs->gm_downsample_level,
            (int)pcs->is_gm_on,
            (unsigned)pcs->gm_ctrls.enabled,
            (unsigned)pcs->gm_ctrls.identiy_exit,
            (unsigned)pcs->gm_ctrls.search_start_model,
            (unsigned)pcs->gm_ctrls.search_end_model,
            (unsigned)pcs->gm_ctrls.skip_identity,
            (unsigned)pcs->gm_ctrls.bypass_based_on_me,
            (unsigned)pcs->gm_ctrls.params_refinement_steps,
            (unsigned)pcs->gm_ctrls.downsample_level,
            (unsigned)pcs->gm_ctrls.corners,
            (unsigned)pcs->gm_ctrls.chess_rfn,
            (unsigned)pcs->gm_ctrls.match_sz,
            (unsigned)pcs->gm_ctrls.inj_psq_glb,
            (unsigned)pcs->gm_ctrls.pp_enabled,
            (unsigned)pcs->gm_ctrls.ref_idx0_only,
            (unsigned)pcs->gm_ctrls.rfn_early_exit,
            (unsigned)pcs->gm_ctrls.correspondence_method,
            (unsigned)pcs->ref_list0_count_try,
            (unsigned)pcs->ref_list1_count_try);
    for (uint32_t l = 0; l < MAX_NUM_OF_REF_PIC_LIST; ++l) {
        for (uint32_t r = 0; r < REF_LIST_MAX_DEPTH; ++r) {
            const WarpedMotionParams* w = &pcs->global_motion_estimation[l][r];
            if (w->wmtype == IDENTITY && !pcs->is_global_motion[l][r]) {
                continue; /* the initialised-and-untouched majority */
            }
            fprintf(f,
                    "GMREF poc=%u list=%u ref=%u wmtype=%d is_global=%d"
                    " wmmat=%d,%d,%d,%d,%d,%d abgd=%d,%d,%d,%d invalid=%d\n",
                    (unsigned)pcs->picture_number,
                    (unsigned)l,
                    (unsigned)r,
                    (int)w->wmtype,
                    (int)pcs->is_global_motion[l][r],
                    (int)w->wmmat[0],
                    (int)w->wmmat[1],
                    (int)w->wmmat[2],
                    (int)w->wmmat[3],
                    (int)w->wmmat[4],
                    (int)w->wmmat[5],
                    (int)w->alpha,
                    (int)w->beta,
                    (int)w->gamma,
                    (int)w->delta,
                    (int)w->invalid);
        }
    }
    fflush(f);
}

/* ---------------------------------------------------------------------------
 * SVT_GMSEARCH_OUT — every call C's per-reference global-motion search makes
 * into the two EXPORTED leaves of the chain, with their full argument lists.
 *
 * WHY: `compute_global_motion` (global_me.c:320) is `static`, so the loop that
 * drives correspondence -> RANSAC -> convert -> refine cannot be wrapped. Its
 * two exported callees can, and between them they carry every number a port of
 * that loop has to reproduce: the SOURCE and REFERENCE plane geometry it
 * actually passes (which of `enhanced_pic` / `input_padded_pic`, at which
 * stride), `ref_sad_error` (arriving as `pic_sad`), the per-candidate
 * `params_cost`, the model going in and the model coming out, and the returned
 * warp error the `best_warp_error` comparison uses.
 *
 * Env: SVT_GMSEARCH_OUT (file). Pure pass-through when unset. Appends.
 *
 *   GMCOST gm=<type>,<m0..m5> ref=<type>,<m0..m5> hp=<0|1> -> <cost>
 *   GMREFINE wmtype=<t> in=<type>,<m0..m5> r=<w>x<h>/<stride> d=<w>x<h>/<stride>
 *            steps=<n> chess=<0|1> best_in=<i64> pic_sad=<u32> cost=<i32>
 *            -> err=<i64> out=<type>,<m0..m5> abgd=<a>,<b>,<g>,<d> invalid=<v>
 * ------------------------------------------------------------------------- */
static FILE* gmsearch_file(void) {
    static FILE* f    = NULL;
    static int   done = 0;
    if (!done) {
        const char* p = getenv("SVT_GMSEARCH_OUT");
        if (p && *p) {
            f = fopen(p, "a");
        }
        done = 1;
    }
    return f;
}

int __real_svt_aom_gm_get_params_cost(const WarpedMotionParams* gm, const WarpedMotionParams* ref_gm, int allow_hp);

int __wrap_svt_aom_gm_get_params_cost(const WarpedMotionParams* gm, const WarpedMotionParams* ref_gm, int allow_hp) {
    ZEN_WRAP_FIRED(svt_aom_gm_get_params_cost);
    const int    ret = __real_svt_aom_gm_get_params_cost(gm, ref_gm, allow_hp);
    FILE* const  f   = gmsearch_file();
    if (f) {
        fprintf(f,
                "GMCOST gm=%d,%d,%d,%d,%d,%d,%d ref=%d,%d,%d,%d,%d,%d,%d hp=%d -> %d\n",
                (int)gm->wmtype,
                gm->wmmat[0], gm->wmmat[1], gm->wmmat[2], gm->wmmat[3], gm->wmmat[4], gm->wmmat[5],
                (int)ref_gm->wmtype,
                ref_gm->wmmat[0], ref_gm->wmmat[1], ref_gm->wmmat[2], ref_gm->wmmat[3],
                ref_gm->wmmat[4], ref_gm->wmmat[5],
                allow_hp,
                ret);
        fflush(f);
    }
    return ret;
}

int64_t __real_svt_av1_refine_integerized_param(GmControls* gm_ctrls, WarpedMotionParams* wm,
                                                TransformationType wmtype, uint8_t* ref, int r_width, int r_height,
                                                int r_stride, uint8_t* dst, int d_width, int d_height, int d_stride,
                                                int n_refinements, uint8_t chess_refn, int64_t best_frame_error,
                                                uint32_t pic_sad, int params_cost);

int64_t __wrap_svt_av1_refine_integerized_param(GmControls* gm_ctrls, WarpedMotionParams* wm,
                                                TransformationType wmtype, uint8_t* ref, int r_width, int r_height,
                                                int r_stride, uint8_t* dst, int d_width, int d_height, int d_stride,
                                                int n_refinements, uint8_t chess_refn, int64_t best_frame_error,
                                                uint32_t pic_sad, int params_cost) {
    ZEN_WRAP_FIRED(svt_av1_refine_integerized_param);
    WarpedMotionParams in = *wm;
    const int64_t      rc = __real_svt_av1_refine_integerized_param(gm_ctrls,
                                                               wm,
                                                               wmtype,
                                                               ref,
                                                               r_width,
                                                               r_height,
                                                               r_stride,
                                                               dst,
                                                               d_width,
                                                               d_height,
                                                               d_stride,
                                                               n_refinements,
                                                               chess_refn,
                                                               best_frame_error,
                                                               pic_sad,
                                                               params_cost);
    FILE* const f = gmsearch_file();
    if (f) {
        fprintf(f,
                "GMREFINE wmtype=%d in=%d,%d,%d,%d,%d,%d,%d r=%dx%d/%d d=%dx%d/%d steps=%d chess=%d"
                " best_in=%lld pic_sad=%u cost=%d -> err=%lld out=%d,%d,%d,%d,%d,%d,%d"
                " abgd=%d,%d,%d,%d invalid=%d\n",
                (int)wmtype,
                (int)in.wmtype,
                in.wmmat[0], in.wmmat[1], in.wmmat[2], in.wmmat[3], in.wmmat[4], in.wmmat[5],
                r_width, r_height, r_stride,
                d_width, d_height, d_stride,
                n_refinements,
                (int)chess_refn,
                (long long)best_frame_error,
                pic_sad,
                params_cost,
                (long long)rc,
                (int)wm->wmtype,
                wm->wmmat[0], wm->wmmat[1], wm->wmmat[2], wm->wmmat[3], wm->wmmat[4], wm->wmmat[5],
                (int)wm->alpha, (int)wm->beta, (int)wm->gamma, (int)wm->delta,
                (int)wm->invalid);
        fflush(f);
    }
    return rc;
}

/* Per-call trace of the refine hill-climb's error evaluations — same file as
 * SVT_GMSEARCH_OUT, one GMWARP line per call, joinable against the port's
 * `GMWARP` dump in `port_global_motion::av1_warp_error`. */
int64_t __real_svt_av1_warp_error(WarpedMotionParams* wm, const uint8_t* ref, int width, int height,
                                  int stride, uint8_t* dst, int p_col, int p_row, int p_width,
                                  int p_height, int p_stride, int subsampling_x, int subsampling_y,
                                  uint8_t chess_refn, int64_t best_error);

int64_t __wrap_svt_av1_warp_error(WarpedMotionParams* wm, const uint8_t* ref, int width, int height,
                                  int stride, uint8_t* dst, int p_col, int p_row, int p_width,
                                  int p_height, int p_stride, int subsampling_x, int subsampling_y,
                                  uint8_t chess_refn, int64_t best_error) {
    ZEN_WRAP_FIRED(svt_av1_warp_error);
    const int64_t rc = __real_svt_av1_warp_error(wm,
                                                 ref,
                                                 width,
                                                 height,
                                                 stride,
                                                 dst,
                                                 p_col,
                                                 p_row,
                                                 p_width,
                                                 p_height,
                                                 p_stride,
                                                 subsampling_x,
                                                 subsampling_y,
                                                 chess_refn,
                                                 best_error);
    FILE* const   f  = gmsearch_file();
    if (f) {
        fprintf(f,
                "GMWARP wm=%d,%d,%d,%d,%d,%d,%d p=%d,%d,%dx%d/%d chess=%d best=%lld -> %lld\n",
                (int)wm->wmtype,
                wm->wmmat[0], wm->wmmat[1], wm->wmmat[2], wm->wmmat[3], wm->wmmat[4], wm->wmmat[5],
                p_col, p_row, p_width, p_height, p_stride,
                (int)chess_refn,
                (long long)best_error,
                (long long)rc);
        fflush(f);
    }
    return rc;
}

/* TEMPORARY PD0 transform drill: dump residual + coeff at a pinned block.
 * Env: SVT_ETXFM_OUT (file), SVT_ETXFM_XY "x,y" (pixel org), SVT_ETXFM_TXS (int). */
EbErrorType __real_svt_aom_estimate_transform(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                              int16_t* residual_buffer, uint32_t residual_stride,
                                              int32_t* coeff_buffer, uint32_t coeff_stride,
                                              TxSize transform_size, uint64_t* three_quad_energy,
                                              uint32_t bit_depth, TxType transform_type,
                                              PlaneType component_type, TxCoeffShape trans_coeff_shape);
EbErrorType __wrap_svt_aom_estimate_transform(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                              int16_t* residual_buffer, uint32_t residual_stride,
                                              int32_t* coeff_buffer, uint32_t coeff_stride,
                                              TxSize transform_size, uint64_t* three_quad_energy,
                                              uint32_t bit_depth, TxType transform_type,
                                              PlaneType component_type, TxCoeffShape trans_coeff_shape) {
    ZEN_WRAP_FIRED(svt_aom_estimate_transform);
    extern int svt_wrap_in_pd0;
    const char* path = getenv("SVT_ETXFM_OUT");
    int dump = 0;
    if (path && *path && svt_wrap_in_pd0 > 0) {
        const char* xy = getenv("SVT_ETXFM_XY");
        int px = 0, py = 0;
        if (xy)
            sscanf(xy, "%d,%d", &px, &py);
        const char* ts = getenv("SVT_ETXFM_TXS");
        dump = (int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py &&
               (!ts || atoi(ts) == (int)transform_size) && component_type == 0;
    }
    if (dump) {
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            const int w = tx_size_wide[transform_size], h = tx_size_high[transform_size];
            fprintf(f, "ETXF poc=%u org=(%u,%u) txs=%d bd=%u res=[",
                    (unsigned)ctx->sb_ptr->pcs->picture_number, (unsigned)ctx->blk_org_x,
                    (unsigned)ctx->blk_org_y, (int)transform_size, (unsigned)bit_depth);
            for (int r = 0; r < h && r < 4; ++r) {
                fprintf(f, "%s", r ? " " : "");
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%d,", (int)residual_buffer[r * residual_stride + c]);
            }
            fprintf(f, "] src8=[");
            EbPictureBufferDesc* ep = (EbPictureBufferDesc*)pcs->ppcs->enhanced_unscaled_pic;
            const uint8_t* sy = ep->y_buffer + ctx->blk_org_y * ep->y_stride + ctx->blk_org_x;
            for (int r = 0; r < h && r < 4; ++r) {
                fprintf(f, "%s", r ? " " : "");
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%d,", (int)sy[r * ep->y_stride + c]);
            }
            fprintf(f, "]\n");
            fflush(f);
        }
    }
    extern int svt_wrap_expect_qlev;
    if (dump)
        svt_wrap_expect_qlev = 1;
    EbErrorType ret = __real_svt_aom_estimate_transform(pcs, ctx, residual_buffer, residual_stride,
                                                        coeff_buffer, coeff_stride, transform_size,
                                                        three_quad_energy, bit_depth, transform_type,
                                                        component_type, trans_coeff_shape);
    if (dump) {
        static FILE* f2 = NULL;
        if (!f2)
            f2 = fopen(path, "a");
        if (f2) {
            const int w = tx_size_wide[transform_size], h = tx_size_high[transform_size];
            fprintf(f2, "ETXC org=(%u,%u) tqe=%llu co=[", (unsigned)ctx->blk_org_x,
                    (unsigned)ctx->blk_org_y, (unsigned long long)*three_quad_energy);
            for (int i = 0; i < w * h && i < 24; ++i)
                fprintf(f2, "%d,", (int)coeff_buffer[i]);
            fprintf(f2, "]\n");
            fflush(f2);
        }
    }
    return ret;
}

/* TEMPORARY PD0 quant drill: chained after an ETXF dump — the next
 * quantize_inv_quantize_light call inside PD0 is that block's. */
int svt_wrap_expect_qlev = 0;
void __real_svt_aom_quantize_inv_quantize_light(PictureControlSet* pcs, int32_t* coeff, int32_t* quant_coeff,
                                              int32_t* recon_coeff, uint32_t qindex, TxSize txsize, uint16_t* eob,
                                              uint32_t bit_depth, TxType tx_type);
void __wrap_svt_aom_quantize_inv_quantize_light(PictureControlSet* pcs, int32_t* coeff, int32_t* quant_coeff,
                                              int32_t* recon_coeff, uint32_t qindex, TxSize txsize, uint16_t* eob,
                                              uint32_t bit_depth, TxType tx_type) {
    ZEN_WRAP_FIRED(svt_aom_quantize_inv_quantize_light);
    __real_svt_aom_quantize_inv_quantize_light(pcs, coeff, quant_coeff, recon_coeff, qindex, txsize, eob,
                                             bit_depth, tx_type);
    if (svt_wrap_expect_qlev) {
        svt_wrap_expect_qlev = 0;
        const char* path = getenv("SVT_ETXFM_OUT");
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            const int w = tx_size_wide[txsize], h = tx_size_high[txsize];
            fprintf(f, "QLEVL txs=%d eob=%u qc=[", (int)txsize, (unsigned)*eob);
            for (int i = 0; i < w * h && i < 24; ++i)
                fprintf(f, "%d,", quant_coeff[i]);
            fprintf(f, "] dq=[");
            for (int i = 0; i < w * h && i < 24; ++i)
                fprintf(f, "%d,", recon_coeff[i]);
            fprintf(f, "]\n");
            fflush(f);
        }
    }
}

/* TEMPORARY: per-SB coeff-rate CDF seed — svt_aom_estimate_coefficients_rate
 * is called once per SB (update_coef) with ec_ctx_array[sb]; dump the luma
 * coeff_base_eob rows for a CHAINDUMP join. Env: SVT_CSEED_OUT. */
void __real_svt_aom_estimate_coefficients_rate(MdRateEstimationContext* md_rate_est_ctx, FRAME_CONTEXT* fc);
void __wrap_svt_aom_estimate_coefficients_rate(MdRateEstimationContext* md_rate_est_ctx, FRAME_CONTEXT* fc) {
    ZEN_WRAP_FIRED(svt_aom_estimate_coefficients_rate);
    const char* path = getenv("SVT_CSEED_OUT");
    if (path && *path) {
        static FILE* f = NULL;
        static int call = 0;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            fprintf(f, "CSEED sb=%d", call++);
            /* port prints coeff_base_eob_cdf[tx=0..3][Y ctx0..3][0..1]
             * flattened; C layout: [tx_size][plane][ctx][CDF_SIZE] */
            for (int tx = 0; tx < 1; ++tx) {
                fprintf(f, " cbeobY");
                for (int c = 0; c < 4; ++c)
                    fprintf(f, " %u,%u", fc->coeff_base_eob_cdf[tx][0][c][0],
                            fc->coeff_base_eob_cdf[tx][0][c][1]);
                fprintf(f, " cbeobU");
                for (int c = 0; c < 4; ++c)
                    fprintf(f, " %u,%u", fc->coeff_base_eob_cdf[tx][1][c][0],
                            fc->coeff_base_eob_cdf[tx][1][c][1]);
            }
            /* 8x8 (txs_ctx=1) rows: eob, base(ctx0..11 head), br(ctx0..3), skip, dcsign */
            fprintf(f, " t1eobY");
            for (int c = 0; c < 4; ++c)
                fprintf(f, " %u,%u", fc->coeff_base_eob_cdf[1][0][c][0],
                        fc->coeff_base_eob_cdf[1][0][c][1]);
            fprintf(f, " t1baseY");
            for (int c = 0; c < 6; ++c)
                fprintf(f, " %u,%u,%u", fc->coeff_base_cdf[1][0][c][0],
                        fc->coeff_base_cdf[1][0][c][1], fc->coeff_base_cdf[1][0][c][2]);
            fprintf(f, " t1brY");
            for (int c = 0; c < 4; ++c)
                fprintf(f, " %u,%u", fc->coeff_br_cdf[1][0][c][0],
                        fc->coeff_br_cdf[1][0][c][1]);
            fprintf(f, " t1skip=");
            for (int c = 0; c < 13; ++c) fprintf(f, "%s%u", c ? "," : "", fc->txb_skip_cdf[1][c][0]);
            fprintf(f, " dcsign=%u eobY1=%u,%u", fc->dc_sign_cdf[0][0][0],
                    fc->eob_flag_cdf16[0][1][0], fc->eob_flag_cdf16[0][1][1]);
            fprintf(f, " t0skip=");
            for (int c = 0; c < 13; ++c) fprintf(f, "%s%u", c ? "," : "", fc->txb_skip_cdf[0][c][0]);
            fprintf(f, "\n");
            fflush(f);
        }
    }
    __real_svt_aom_estimate_coefficients_rate(md_rate_est_ctx, fc);
    /* TEMPORARY: dump the CONVERTED base_cost rows the trellis reads — pins a
     * coeff_fac_bits divergence vs the port's txb_costs. Env: SVT_CSEED_OUT. */
    if (path && *path) {
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            /* tx index for TX_16X16 = 2, luma plane = 0 */
            fprintf(f, "CBASE");
            for (int c = 0; c < 42; ++c) {
                fprintf(f, " %d:", c);
                for (int k = 0; k < 8; ++k)
                    fprintf(f, "%s%d", k ? "," : "",
                            (int)md_rate_est_ctx->coeff_fac_bits[2][0].base_cost[c][k]);
            }
            fprintf(f, "\n");
            fflush(f);
        }
    }
}


/* TEMPORARY: pin the REAL raster sb_index of each ec_ctx_array slot the
 * per-SB rate rebuild reads — the CSEED `sb=` counter is segment order, not
 * raster. Prints ctx21 of slot[sb] before/after the SB's own encode so a
 * missing write-back is visible. Env: SVT_CSEED_OUT (same file). */
PARTITION_TREE* __real_svt_aom_encode_sb(SequenceControlSet* scs, PictureControlSet* pcs,
                                          EncDecContext* ctx, PC_TREE* pc_tree, PARTITION_TREE* ptree,
                                          int mi_row, int mi_col);
PARTITION_TREE* __wrap_svt_aom_encode_sb(SequenceControlSet* scs, PictureControlSet* pcs,
                                          EncDecContext* ctx, PC_TREE* pc_tree, PARTITION_TREE* ptree,
                                          int mi_row, int mi_col) {
    ZEN_WRAP_FIRED(svt_aom_encode_sb);
    static int depth = 0;
    const char* path = getenv("SVT_CSEED_OUT");
    const int top = depth == 0;
    if (path && *path && top) {
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            const AomCdfProb* c = pcs->ec_ctx_array
                ? pcs->ec_ctx_array[ctx->sb_index].coeff_base_cdf[2][0][21] : NULL;
            fprintf(f, "ESB sb=%d pre=", (int)ctx->sb_index);
            if (c)
                for (int k = 0; k < 4; ++k) fprintf(f, "%s%u", k ? "," : "", (unsigned)c[k]);
            fprintf(f, "\n");
            fflush(f);
        }
    }
    depth++;
    PARTITION_TREE* next = __real_svt_aom_encode_sb(scs, pcs, ctx, pc_tree, ptree, mi_row, mi_col);
    depth--;
    if (path && *path && top) {
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            const AomCdfProb* c = pcs->ec_ctx_array
                ? pcs->ec_ctx_array[ctx->sb_index].coeff_base_cdf[2][0][21] : NULL;
            fprintf(f, "ESB sb=%d post=", (int)ctx->sb_index);
            if (c)
                for (int k = 0; k < 4; ++k) fprintf(f, "%s%u", k ? "," : "", (unsigned)c[k]);
            fprintf(f, "\n");
            fflush(f);
        }
    }
    return next;
}

/* TEMPORARY: dump C's inverse-transform recon input/output at a pinned block
 * origin — isolates "dqcoeff differs" from "transform output differs" from
 * "recon buffer read differs". Env: SVT_ITX_OUT (file), SVT_ITX_XY="x,y"
 * (pixel block origin). Prints up to two rows of the u16 recon plus the
 * nonzero dqcoeffs that fed it. */
void __real_svt_aom_inv_transform_recon_wrapper(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                                uint8_t* pred_buffer, uint32_t pred_offset,
                                                uint32_t pred_stride, uint8_t* rec_buffer,
                                                uint32_t rec_offset, uint32_t rec_stride,
                                                int32_t* rec_coeff_buffer, uint32_t coeff_offset,
                                                bool hbd, TxSize txsize, TxType transform_type,
                                                PlaneType component_type, uint32_t eob);
void __wrap_svt_aom_inv_transform_recon_wrapper(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                                uint8_t* pred_buffer, uint32_t pred_offset,
                                                uint32_t pred_stride, uint8_t* rec_buffer,
                                                uint32_t rec_offset, uint32_t rec_stride,
                                                int32_t* rec_coeff_buffer, uint32_t coeff_offset,
                                                bool hbd, TxSize txsize, TxType transform_type,
                                                PlaneType component_type, uint32_t eob) {
    ZEN_WRAP_FIRED(svt_aom_inv_transform_recon_wrapper);
    const char* path = getenv("SVT_ITX_OUT");
    const char* xy   = getenv("SVT_ITX_XY");
    int         hit  = 0;
    if (path && *path && xy && *xy) {
        int px = -1, py = -1;
        sscanf(xy, "%d,%d", &px, &py);
        hit = ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py);
    }
    __real_svt_aom_inv_transform_recon_wrapper(pcs, ctx, pred_buffer, pred_offset, pred_stride,
                                             rec_buffer, rec_offset, rec_stride, rec_coeff_buffer,
                                             coeff_offset, hbd, txsize, transform_type,
                                             component_type, eob);
    if (hit) {
        static FILE* f = NULL;
        if (!f)
            f = fopen(path, "a");
        if (f) {
            const int w = tx_size_wide[txsize], h = tx_size_high[txsize];
            fprintf(f, "ITX org=(%u,%u) comp=%u txs=%d txt=%d hbd=%d eob=%u co=%u dq=[",
                    (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                    (unsigned)component_type, (int)txsize, (int)transform_type, (int)hbd,
                    (unsigned)eob, coeff_offset);
            int emitted = 0;
            for (int i = 0; i < w * h && emitted < 1024; ++i) {
                int32_t v = rec_coeff_buffer[coeff_offset + i];
                if (v)
                    fprintf(f, "%s%d:%d", emitted++ ? "," : "", i, v);
            }
            fprintf(f, "] rec=[");
            if (hbd) {
                const uint16_t* rw = (const uint16_t*)rec_buffer + rec_offset;
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%s%u", c ? "," : "", rw[c]);
                fprintf(f, "|");
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%s%u", c ? "," : "", rw[rec_stride + c]);
            } else {
                const uint8_t* rw = rec_buffer + rec_offset;
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%s%u", c ? "," : "", rw[c]);
            }
            fprintf(f, "] pred=[");
            if (hbd) {
                const uint16_t* pw = (const uint16_t*)pred_buffer + pred_offset;
                for (int c = 0; c < w && c < 16; ++c)
                    fprintf(f, "%s%u", c ? "," : "", pw[c]);
            }
            fprintf(f, "]\n");
            fflush(f);
        }
    }
}

/* ---- WINNER-DECISION interposer (PD0-slot vs PD1-winner drill) -------------
 * svt_aom_product_full_mode_decision (mode_decision.c) picks the MDS3 winner
 * and stamps blk_ptr->cost/block_mi. The CSQ/CTREE dumps read
 * block_data[PART_N][0], which a PD0 eval can leave anchored to the MDS0
 * candidate — this dumps the ACTUAL decision (winner mode, admission
 * *full_cost, re-stamped blk cost) per block origin so the two can be told
 * apart. Env: SVT_WINDEC_OUT (file), optional SVT_WINDEC_XY="x,y".
 * Pure pass-through when unset — the C tree stays PRISTINE. */
uint32_t __real_svt_aom_product_full_mode_decision(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                                    ModeDecisionCandidateBuffer** buffer_ptr_array,
                                                    uint32_t candidate_total_count, uint32_t* best_candidate_index_array);
uint32_t __wrap_svt_aom_product_full_mode_decision(PictureControlSet* pcs, ModeDecisionContext* ctx,
                                                    ModeDecisionCandidateBuffer** buffer_ptr_array,
                                                    uint32_t candidate_total_count, uint32_t* best_candidate_index_array) {
    ZEN_WRAP_FIRED(svt_aom_product_full_mode_decision);
    uint32_t idx = __real_svt_aom_product_full_mode_decision(
        pcs, ctx, buffer_ptr_array, candidate_total_count, best_candidate_index_array);
    const char* path = getenv("SVT_WINDEC_OUT");
    if (path && *path) {
        const char* xy = getenv("SVT_WINDEC_XY");
        int         px = -1, py = -1;
        if (xy)
            sscanf(xy, "%d,%d", &px, &py);
        if (!xy || ((int)ctx->blk_org_x == px && (int)ctx->blk_org_y == py)) {
            static FILE* f = NULL;
            if (!f)
                f = fopen(path, "w");
            if (f) {
                ModeDecisionCandidateBuffer* win = buffer_ptr_array[idx];
                fprintf(f,
                        "WINDEC poc=%u sl=%d org=(%u,%u) %ux%u st=%d shape=%d pd=%d fixp=%d n=%u "
                        "winmode=%d winfc=%llu blkcost=%llu blkmode=%d rate=%llu dist=%llu "
                        "flr=%llu fcr=%llu hc=%d skip=%d skm=%d ptr=%p\n",
                        (unsigned)pcs->picture_number, (int)pcs->slice_type,
                        (unsigned)ctx->blk_org_x, (unsigned)ctx->blk_org_y,
                        block_size_wide[ctx->blk_geom->bsize], block_size_high[ctx->blk_geom->bsize],
                        (int)ctx->md_stage, (int)ctx->shape, (int)ctx->pd_pass, (int)ctx->fixed_partition,
                        candidate_total_count, (int)win->cand->block_mi.mode,
                        (unsigned long long)*win->full_cost,
                        (unsigned long long)ctx->blk_ptr->cost, (int)ctx->blk_ptr->block_mi.mode,
                        (unsigned long long)ctx->blk_ptr->total_rate,
                        (unsigned long long)ctx->blk_ptr->full_dist,
                        (unsigned long long)win->fast_luma_rate, (unsigned long long)win->fast_chroma_rate,
                        (int)win->block_has_coeff, (int)win->cand->block_mi.skip,
                        (int)win->cand->block_mi.skip_mode, (void*)ctx->blk_ptr);
                fflush(f);
            }
        }
    }
    return idx;
}


/* ---------------------------------------------------------------------------
 * svt_av1_get_q_index_from_qstep_ratio — the TPL qstep-ratio probe.
 *
 * WHY: crf_qindex_calc's intra/qstep arm maps
 *   qstep_ratio = sqrt(ppcs->r0) * r0_weight * qp_scale_weight
 * to a qindex through this function. When the port's base_q_idx differs by
 * one, the cause is either a different r0 (upstream TPL stats) or a different
 * mapping — watching the call pair (ratio in, qindex out) separates them.
 *
 * Env: SVT_QSTEP_OUT (file). Pure pass-through when unset. Appends.
 * ------------------------------------------------------------------------- */
int __real_svt_av1_get_q_index_from_qstep_ratio(int leaf_qindex, double qstep_ratio, int bit_depth);

int __wrap_svt_av1_get_q_index_from_qstep_ratio(int leaf_qindex, double qstep_ratio, int bit_depth) {
    ZEN_WRAP_FIRED(svt_av1_get_q_index_from_qstep_ratio);
    const int ret = __real_svt_av1_get_q_index_from_qstep_ratio(leaf_qindex, qstep_ratio, bit_depth);
    const char*  path = getenv("SVT_QSTEP_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f) {
        f = fopen(path, "a");
    }
    if (f) {
        fprintf(f,
                "QSTEP leaf=%d ratio=%.10f bd=%d -> %d\n",
                leaf_qindex,
                qstep_ratio,
                bit_depth,
                ret);
        fflush(f);
    }
    return ret;
}

/* ---------------------------------------------------------------------------
 * svt_aom_sb_qp_derivation_tpl_la — per-SB TPL qindex/lambda probe.
 *
 * WHY: at aq_mode=2 the key frame's OBU diverges while TPL stats and qindex
 * match — the remaining inputs to MD are the per-SB qindex map
 * (`sb_ptr->qindex`), the per-synth-block rdmult factors
 * (`tpl_rdmult_scaling_factors` -> `tpl_sb_rdmult_scaling_factors`), and the
 * `blk_lambda_tuning` flag. Dump all of them once per call so the port's
 * plan can be diffed cell-by-cell.
 *
 * Env: SVT_TPLQP_OUT (file). Pure pass-through when unset. Appends.
 * ------------------------------------------------------------------------- */
void __real_svt_av1_rc_init_sb_qindex(struct PictureControlSet* pcs, struct SequenceControlSet* scs);

void __wrap_svt_av1_rc_init_sb_qindex(struct PictureControlSet* pcs, struct SequenceControlSet* scs) {
    ZEN_WRAP_FIRED(svt_av1_rc_init_sb_qindex);
    __real_svt_av1_rc_init_sb_qindex(pcs, scs);
    const char*  path = getenv("SVT_TPLQP_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f)
        f = fopen(path, "a");
    if (f) {
        PictureParentControlSet* ppcs = pcs->ppcs;
        FrameHeader*             fh   = &ppcs->frm_hdr;
        fprintf(f,
                "TPLQP pic=%u dq=%d res=%d qmd=%d qquant=%d valid=%d lambdatune=%d n_sb=%u\n",
                (unsigned)pcs->picture_number,
                (int)fh->delta_q_params.delta_q_present,
                (int)fh->delta_q_params.delta_q_res,
                (int)ppcs->r0_delta_qp_md,
                (int)ppcs->r0_delta_qp_quant,
                (int)ppcs->tpl_is_valid,
                (int)ppcs->blk_lambda_tuning,
                (unsigned)pcs->sb_total_count);
        for (uint32_t i = 0; i < pcs->sb_total_count; ++i) {
            fprintf(f,
                    "SBQP pic=%u sb=%u qindex=%u beta=%.10f\n",
                    (unsigned)pcs->picture_number,
                    i,
                    (unsigned)pcs->sb_ptr_array[i]->qindex,
                    ppcs->pa_me_data && ppcs->pa_me_data->tpl_beta ? ppcs->pa_me_data->tpl_beta[i]
                                                                 : -1.0);
        }
        /* Synth-block factor grids: index layout mirrors sb_setup_lambda's
         * (num_cols = mi_cols/num_mi_w). Print the full arrays so the port's
         * grid can be diffed positionally. */
        {
            const int nb     = ppcs->tpl_ctrls.synth_blk_size == 32 ? 8 : 4;
            int       mi_w   = (int)((pcs->frame_width + 3) >> 2);
            int       mi_h   = (int)((pcs->frame_height + 3) >> 2);
            int       ncols  = (mi_w + nb - 1) / nb;
            int       nrows  = (mi_h + nb - 1) / nb;
            for (int i = 0; i < ncols * nrows; ++i) {
                fprintf(f,
                        "SBF pic=%u i=%d base=%.10f sb=%.10f\n",
                        (unsigned)pcs->picture_number,
                        i,
                        ppcs->pa_me_data && ppcs->pa_me_data->tpl_rdmult_scaling_factors
                            ? ppcs->pa_me_data->tpl_rdmult_scaling_factors[i]
                            : -1.0,
                        ppcs->pa_me_data && ppcs->pa_me_data->tpl_sb_rdmult_scaling_factors
                            ? ppcs->pa_me_data->tpl_sb_rdmult_scaling_factors[i]
                            : -1.0);
            }
        }
        fflush(f);
    }
}

/* ---------------------------------------------------------------------------
 * svt_aom_set_tuned_blk_lambda — per-block MD lambda probe (aq_mode=2).
 *
 * The per-SB plan (SVT_TPLQP) matches exactly yet block decisions diverge:
 * the remaining MD input is the per-block lambda this function writes into
 * `ctx->full_lambda_md`/`fast_lambda_md`. Dump block origin + bsize + the
 * two 8-bit lambdas so the port's per-leaf lambda can be diffed directly.
 *
 * Env: SVT_BLKLAMBDA_OUT (file). Pure pass-through when unset. Appends.
 * ------------------------------------------------------------------------- */
void __real_svt_aom_set_tuned_blk_lambda(struct ModeDecisionContext* ctx, struct PictureControlSet* pcs);

void __wrap_svt_aom_set_tuned_blk_lambda(struct ModeDecisionContext* ctx, struct PictureControlSet* pcs) {
    ZEN_WRAP_FIRED(svt_aom_set_tuned_blk_lambda);
    __real_svt_aom_set_tuned_blk_lambda(ctx, pcs);
    const char*  path = getenv("SVT_BLKLAMBDA_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f)
        f = fopen(path, "a");
    if (f) {
        fprintf(f,
                "BLKL pic=%u mi=(%d,%d) bsize=%d picfl8=%u picfa8=%u -> fl8=%u fa8=%u fl10=%u fa10=%u "
                "sbfl8=%u qp=%u meqp=%u rqp=%u intra=%u tl=%u\n",
                (unsigned)pcs->picture_number,
                (int)ctx->blk_org_y / 4,
                (int)ctx->blk_org_x / 4,
                (int)ctx->blk_geom->bsize,
                (unsigned)ctx->ed_ctx->pic_full_lambda[EB_8_BIT_MD],
                (unsigned)ctx->ed_ctx->pic_fast_lambda[EB_8_BIT_MD],
                (unsigned)ctx->full_lambda_md[EB_8_BIT_MD],
                (unsigned)ctx->fast_lambda_md[EB_8_BIT_MD],
                (unsigned)ctx->full_lambda_md[EB_10_BIT_MD],
                (unsigned)ctx->fast_lambda_md[EB_10_BIT_MD],
                (unsigned)ctx->full_sb_lambda_md[EB_8_BIT_MD],
                (unsigned)ctx->qp_index,
                (unsigned)ctx->me_q_index,
                (unsigned)pcs->ppcs->frm_hdr.quantization_params.base_q_idx,
                (unsigned)pcs->ref_intra_percentage,
                (unsigned)pcs->temporal_layer_index);
        fflush(f);
    }
}

/* ---------------------------------------------------------------------------
 * svt_av1_rc_calc_qindex_crf_cqp — per-picture r0/qindex probe.
 *
 * WHY: poc=8's committed tree diverged (C all-64x64-skip, port splits). Both
 * sides' rate/dist inputs are identical; the effective lambda differs 2.02x
 * and traces back to base_q_idx (C 128, port 104), which comes from
 * crf_qindex_calc's qstep arm: ratio = sqrt(r0)*weight*qp_scale_weight.
 * C's QSTEP ratios imply a post-division r0 ~2x the port's. Dump the raw
 * ppcs->r0, tpl_ctrls.r0_adjust_factor, and the resulting qindex so the
 * division chain and the raw TPL stat can be told apart.
 *
 * Env: SVT_RCQ_OUT (file). Pure pass-through when unset. Appends.
 * ------------------------------------------------------------------------- */
void __real_svt_av1_rc_calc_qindex_crf_cqp(PictureControlSet* pcs, SequenceControlSet* scs);

void __wrap_svt_av1_rc_calc_qindex_crf_cqp(PictureControlSet* pcs, SequenceControlSet* scs) {
    ZEN_WRAP_FIRED(svt_av1_rc_calc_qindex_crf_cqp);
    PictureParentControlSet* ppcs  = pcs->ppcs;
    double                   r0_in = ppcs->r0;
    double                   adj   = ppcs->tpl_ctrls.r0_adjust_factor;
    __real_svt_av1_rc_calc_qindex_crf_cqp(pcs, scs);
    const char*  path = getenv("SVT_RCQ_OUT");
    static FILE* f    = NULL;
    if (path && *path && !f)
        f = fopen(path, "a");
    if (f) {
        fprintf(f,
                "RCQ pic=%u tl=%u islice=%d avg_luma=%lu bias=%u r0=%.10f adj=%.6f hl=%u tgs=%u utn=%u -> baseq=%u r0post=%.10f\n",
                (unsigned)pcs->picture_number,
                (unsigned)pcs->temporal_layer_index,
                (int)pcs->slice_type,
                (unsigned long)ppcs->avg_luma,
                (unsigned)scs->static_config.luminance_qp_bias,
                r0_in,
                adj,
                (unsigned)ppcs->hierarchical_levels,
                (unsigned)ppcs->tpl_group_size,
                (unsigned)ppcs->used_tpl_frame_num,
                (unsigned)ppcs->frm_hdr.quantization_params.base_q_idx,
                ppcs->r0);
        fflush(f);
    }
}
