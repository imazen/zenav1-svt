//! Arbitrary frame dimensions — chunk 1 geometry plumbing (task #95).
//!
//! Source-to-source translation of the C geometry model per
//! docs/arbitrary-dims-port-map.md.
//!
//! WIRING STATUS: [`FrameDims::new`] backs the pipeline's true-vs-aligned dims
//! (chunk 1); [`edge_has_rows_cols`] backs `pipeline::partition_edge_flags`
//! (chunk 2 pack side); [`cropped_tx_dims`] / [`cropped_tx_dims_uv`] back the
//! leaf funnel's spatial RD distortion (chunk 2 (b)+(c) — `leaf_funnel::
//! tx_unit` / `tx_unit_hbd` / `txt_search`), all covered by tests below.
//! [`pad_input_plane`] backs the pipeline's TRUE->ALIGNED edge replication and
//! its SB-extent variance source (two live call sites). [`mi_units`] is the
//! spec's MiCols/MiRows. Per-SB clamped geometry is
//! `port_pcs_geom::sb_geom` (C `sb_geom_init`), the LR unit count is
//! `svtav1_dsp::restoration::count_units_in_tile`, and the sequence header's
//! size bits are derived in `entropy::obu`.
//!
//! THE model (map §0): TWO boundary systems coexist.
//! - ALIGNED (mi grid): true dims rounded UP to a multiple of 8
//!   (MIN_BLOCK_SIZE, definitions.h:2034; spec 7.2.6 compute_image_size).
//!   Consumers: SB/mi grid, partition has_rows/has_cols, cropped-tx RDO
//!   bound, CDEF fb grid, tile info.
//! - TRUE/CODED (crop): the user dims, possibly ODD. Consumers: seq/frame
//!   header size fields, DLF plane bounds, LR unit sizing, recon output.
//! - SB-grid extent (ceil(aligned/sb)*sb) is a loop trip-count only.

/// C MIN_BLOCK_SIZE (definitions.h:2034).
pub const MIN_BLOCK_SIZE: usize = 8;

/// AV1 sequence headers encode each dimension minus one in at most 16 bits.
pub const fn av1_frame_size_fits(width: u32, height: u32) -> bool {
    width != 0 && height != 0 && width <= 65536 && height <= 65536
}

/// Spec MiCols / MiRows (7.2.6 compute_image_size): `2 * ((px + 7) >> 3)`,
/// the dimension in 4x4 units after rounding UP to 8 — equal for the TRUE and
/// the ALIGNED dimension.
pub fn mi_units(px: usize) -> usize {
    2 * ((px + 7) >> 3)
}

/// Frame geometry carrying BOTH boundary systems. Every consumer must
/// pick the correct one — see the module doc table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameDims {
    /// TRUE/CODED luma dims (header-signaled; can be odd).
    pub true_w: usize,
    pub true_h: usize,
    /// ALIGNED luma dims (multiple of 8; == true dims when 8-aligned).
    pub aligned_w: usize,
    pub aligned_h: usize,
    /// C `subsampling_x`/`subsampling_y` (EbColorFormat ->
    /// set_color_format): chroma dims = `dim >> ss`. Defaults to 4:2:0
    /// (1,1); 4:4:4 carries (0,0), 4:2:2 (1,0), mono (1,1 with the
    /// chroma planes absent — C's EB_YUV400 arm).
    pub ss_x: usize,
    pub ss_y: usize,
}

impl FrameDims {
    /// C set_param_based_on_input (enc_handle.c:3918-3930; the SAME
    /// arithmetic is duplicated at resource_coordination_process.c:717-729
    /// — ported ONCE here on purpose).
    pub fn new(true_w: usize, true_h: usize) -> Self {
        let pad_r = if !true_w.is_multiple_of(MIN_BLOCK_SIZE) {
            MIN_BLOCK_SIZE - (true_w % MIN_BLOCK_SIZE)
        } else {
            0
        };
        let pad_b = if !true_h.is_multiple_of(MIN_BLOCK_SIZE) {
            MIN_BLOCK_SIZE - (true_h % MIN_BLOCK_SIZE)
        } else {
            0
        };
        FrameDims {
            true_w,
            true_h,
            aligned_w: true_w + pad_r,
            aligned_h: true_h + pad_b,
            ss_x: 1,
            ss_y: 1,
        }
    }

    /// The extent (>= aligned, rounded up to `sb`) that the UNCLAMPED
    /// per-b64 variance walk (`pd0::compute_b64_variance`) reads on a
    /// partial SB: the last SB at `org = (sb_cols-1)*sb` walks a full
    /// `sb`x`sb`, reaching `sb_cols*sb`. The input plane must be
    /// edge-padded (see [`pad_input_plane`]) out to this extent so the
    /// walk reads C's replicated border rather than stride-wrapping into
    /// the next row's pixels. For a 64-aligned (full-SB) frame this equals
    /// `aligned_w`/`aligned_h`, so padding to it is a no-op there.
    pub fn sb_ext_w(&self, sb: usize) -> usize {
        self.aligned_w.div_ceil(sb) * sb
    }
    pub fn sb_ext_h(&self, sb: usize) -> usize {
        self.aligned_h.div_ceil(sb) * sb
    }
}

/// Spec 5.11.4 partition-edge predicates against the ALIGNED grid — the
/// single rule mirrored at C entropy_coding.c:932-981 (writer) and the
/// three search sites (product_coding_loop.c:10538/:10618/:10896 +
/// enc_dec_process.c:1394). `half` = half the square's pixel size.
/// - both true  -> full partition alphabet
/// - !has_cols  -> binary SPLIT-vs-VERT (shape must be PART_V)
/// - !has_rows  -> binary SPLIT-vs-HORZ (shape must be PART_H)
/// - both false -> forced SPLIT, NO symbol coded
///   Takes the ALIGNED extent directly (rather than a [`FrameDims`]) so the
///   pack walk — which knows the frame only through the deblock geometry — can
///   share this one rule instead of re-deriving it; `pipeline::
/// partition_edge_flags` delegates here.
///
/// Note a size invariant that keeps the search's base case safe: while the
/// aligned dims are a multiple of 8, an 8x8 node can NEVER be an edge node
/// (`half` = 4, and an 8-node sits at a multiple of 8, so `blk + 4` is at most
/// `aligned - 4 < aligned`). Edge handling therefore only ever applies to
/// nodes of 16 pixels and up.
///
/// PORT-NOTE(unverified at the STREAM level): the flag algebra is unit-tested
/// below against hand-derived 96x80 vectors, but end-to-end byte-identity at a
/// partial-SB cell still needs the search restructure (#95 chunk 2).
pub fn edge_has_rows_cols(
    aligned_w: usize,
    aligned_h: usize,
    blk_x: usize,
    blk_y: usize,
    half: usize,
) -> (bool, bool) {
    (blk_y + half < aligned_h, blk_x + half < aligned_w)
}

/// Edge-replicate the input plane's TRUE edge out to the SB extent
/// `sb_ext_w(sb) x sb_ext_h(sb)`, so the unclamped per-b64 variance walk
/// (`pd0::compute_b64_variance`) on a partial SB reads C's replicated
/// border instead of stride-wrapping into the next row's pixels.
///
/// C reaches the same buffer content in TWO steps into the shared y8b
/// luma buffer BEFORE `compute_b64_variance` runs (VERIFIED 2026-07-18,
/// source-cited in docs/arbitrary-dims-port-map.md):
/// 1a. `pad_input_picture` (pic_operators.c:561): replicate last real
///     column into `[true, aligned)` (pad_right, mult of MIN_BLK=8), then
///     the last real row (incl. the new right pad) into `[true, aligned)`.
/// 1b. `svt_aom_generate_padding` (pic_operators.c:434, called at
///     pic_analysis_process.c:1555, BEFORE the :2000 variance): edge-
///     replicate the 8-aligned buffer over the full `border = 68` pixels
///     (BLOCK_SIZE_64+4, enc_handle.c:4256) — which covers the b64 grid.
/// Because 1a replicates TRUE->aligned and 1b replicates aligned->border,
/// the net content of `[true, ext)` is just the TRUE edge pixel (the
/// corner is `plane[true_h-1][true_w-1]`). This single horizontal-then-
/// vertical pass reproduces that net content exactly (order matters for
/// the corner). The plane is `sb_ext_w`-strided; its top-left
/// `true_w x true_h` holds source pixels.
///
/// For a 64-aligned (full-SB) frame `ext == aligned == true-rounded-up`,
/// so this only writes where a partial SB actually needs it. Luma only:
/// `compute_b64_variance` reads `y_buffer` alone (pic_analysis_process.c
/// :333); padding chroma identically is harmless.
pub fn pad_input_plane(plane: &mut [u8], dims: &FrameDims, sb: usize) {
    let (tw, th) = (dims.true_w, dims.true_h);
    let (ew, eh) = (dims.sb_ext_w(sb), dims.sb_ext_h(sb));
    debug_assert!(plane.len() >= ew * eh);
    // Horizontal: replicate the true edge column across [true_w, ext_w)
    // for every true row.
    if tw < ew {
        for r in 0..th {
            let edge = plane[r * ew + tw - 1];
            for c in tw..ew {
                plane[r * ew + c] = edge;
            }
        }
    }
    // Vertical: copy the fully horizontally-padded last true row down into
    // [true_h, ext_h) — makes the bottom-right corner the corner pixel.
    if th < eh {
        let (done, rest) = plane.split_at_mut(th * ew);
        let src_row = &done[(th - 1) * ew..th * ew];
        for r in 0..(eh - th) {
            rest[r * ew..(r + 1) * ew].copy_from_slice(src_row);
        }
    }
}

/// C LUMA cropped-tx RDO bound — the DISTORTION metric only (never the
/// coded residual / transform / quantizer) crops to the ALIGNED boundary.
/// Returns the (w, h) the spatial distortion kernels see.
///
/// VERIFIED against BOTH C luma sites (2026-08-03, re-read in full):
/// - `tx_type_search`, product_coding_loop.c:4664-4665:
///   `MIN((int)txbwidth,  aligned_width  - (blk_org_x + txb_origin_x))`
///   `MIN((int)txbheight, aligned_height - (blk_org_y + txb_origin_y))`
///   consumed at :4818/:4834/:4846/:4862 (spatial SSD pred+resid and the
///   two `get_svt_psy_full_dist` adds) and :4993/:5034/:5044/:5060 (the
///   tune-SSIM kernels).
/// - `perform_dct_dct_tx`, product_coding_loop.c:5752-5754: the same
///   expression with `(uint8_t)` casts (inert — tx dims are <= 64) and
///   `tx_height >> ctx->mds_subres_step` for the height. The port's funnel
///   never subsamples the residual (`mds_subres_step == 0` on every
///   allintra MD path it reproduces), so `txh` IS the post-shift height
///   and the two expressions coincide. Consumed at :5763..:5832.
///
/// Both sites are inside the `mds_do_spatial_sse || (!is_inter &&
/// tx_depth)` branch: the coefficient-domain (freq) distortion arm
/// (`svt_aom_picture_full_distortion32_bits_single_facade`, :4879 / :5852)
/// takes the FULL tx dims and cannot crop — there is no pixel geometry in
/// the coefficient domain.
///
/// PORT-NOTE: C's subtraction is a plain `int` difference and may go NEGATIVE
/// if the tx origin were outside the aligned frame; this returns 0 there
/// instead (`saturating_sub`). Both mean "no rows/cols" to the kernels.
///
/// What keeps the origin inside the aligned frame is NOT what an earlier
/// revision of this note claimed. It cited spec 5.11.4's edge-forced splits
/// "skipping off-frame children"; the real guard in C is
/// `get_start_end_tx_depth` (product_coding_loop.c:6710-6717), which pins
/// `end_tx_depth = 0` for any block reaching past the aligned edge — so a
/// straddling block is never SUBDIVIDED, and every tx block it does produce
/// starts at the block origin, which is in-frame. That rule is now ported
/// (`leaf_funnel.rs`, the MDS3 `end_depth` derivation); before it was, the
/// port could subdivide a straddling block and this function's 0-return was
/// load-bearing rather than unreachable.
///
/// MEASURED: straddling LEAVES do occur (e.g. `gradient 80x88` q55 p6 has a
/// leaf at (0,64) 64x32 against an 88-row aligned frame, cropped to 64x24), so
/// the CLIP is live; it is only the negative-origin case that is unreachable.
/// The debug_assert below pins that distinction.
pub fn cropped_tx_dims(
    dims: &FrameDims,
    tx_x: usize,
    tx_y: usize,
    txw: usize,
    txh: usize,
) -> (usize, usize) {
    debug_assert!(
        tx_x < dims.aligned_w && tx_y < dims.aligned_h,
        "tx origin ({tx_x},{tx_y}) outside the aligned frame {}x{} — C would \
         compute a NEGATIVE extent here; see this fn's PORT-NOTE",
        dims.aligned_w,
        dims.aligned_h
    );
    (
        txw.min(dims.aligned_w.saturating_sub(tx_x)),
        txh.min(dims.aligned_h.saturating_sub(tx_y)),
    )
}

/// C CHROMA cropped-tx RDO bound — `svt_aom_full_loop_uv`, full_loop.c:
/// 2228-2232 (VERIFIED 2026-08-03, read in full with its consumers at
/// :2356..:2429 for Cb and :2574..:2647 for Cr):
/// ```text
/// cropped_tx_width_uv  = MIN((uint32_t)tx_width_uv,
///     (aligned_width  >> subsampling_x) - chroma_origin_x);
/// cropped_tx_height_uv = MIN((uint32_t)tx_height_uv,
///     (aligned_height >> subsampling_y) - chroma_origin_y);
/// ```
/// Note this is NOT [`cropped_tx_dims`] on luma coordinates: C subtracts in
/// the CHROMA domain, from the ROUND_UV-anchored chroma origin (`ROUND_UV(x)
/// = (x >> 3) << 3`, definitions.h:348 — the sub-8x8 chroma-reference PAIR
/// origin). `ccx`/`ccy` are therefore already `ROUND_UV(luma) >> 1`, which is
/// exactly what the port's leaf funnel computes for its chroma plane coords.
/// `aligned_w`/`aligned_h` are multiples of 8, so either supported shift is
/// exact. The shift must be the frame's ACTUAL subsampling: at 4:4:4 a
/// hardcoded 4:2:0 shift halves the extent and can clamp it to zero even for
/// an interior chroma block.
///
/// Like the luma twin this is consumed ONLY by the spatial arm (`is_full_loop
/// && ctx->mds_do_spatial_sse`, :2313); the coefficient-domain else-arm
/// (:2447) takes the full `tx_width_uv`/`tx_height_uv`.
///
/// PORT-NOTE: C's chroma difference is compared as `unsigned` (the `MIN`'s
/// `(uint32_t)` operand forces the conversion), so an underflow there would
/// wrap to a huge value and select `tx_width_uv` — the opposite of the luma
/// site's negative. Unreachable for the same reason (a coded block's chroma
/// origin is inside the aligned chroma frame), and `saturating_sub` picks
/// the safe reading.
pub fn cropped_tx_dims_uv(
    dims: &FrameDims,
    ccx: usize,
    ccy: usize,
    cw: usize,
    chh: usize,
) -> (usize, usize) {
    (
        cw.min((dims.aligned_w >> dims.ss_x).saturating_sub(ccx)),
        chh.min((dims.aligned_h >> dims.ss_y).saturating_sub(ccy)),
    )
}

/// Config side effects (enc_settings.c:214-233): frames with EITHER dim
/// < 64 force-disable restoration (and AQ) — an SVT implementation limit,
/// replicated for parity, not a spec rule.
pub fn small_frame_disables_restoration(dims: &FrameDims) -> bool {
    dims.true_w < 64 || dims.true_h < 64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-derived vectors for the spec-5.11.4 edge predicates, taken from the
    /// 96x80 milestone cell (docs/arbitrary-dims-port-map.md): aligned 96x80
    /// gives a 2x2 SB grid where SB(0,0) is interior, SB(0,1) hits the RIGHT
    /// edge, SB(1,0) the BOTTOM edge, and SB(1,1) both — so one frame exercises
    /// all three non-interior branches.
    #[test]
    fn edge_flags_match_c_rule_on_the_96x80_milestone() {
        let (aw, ah) = (96, 80);
        // has_rows = y + half < aligned_h ; has_cols = x + half < aligned_w
        // SB(0,0): 0+32<80 and 0+32<96 -> interior, full alphabet.
        assert_eq!(edge_has_rows_cols(aw, ah, 0, 0, 32), (true, true));
        // SB(0,1) at x=64: 64+32 == 96, NOT < 96 -> right edge (binary
        // SPLIT-vs-VERT).
        assert_eq!(edge_has_rows_cols(aw, ah, 64, 0, 32), (true, false));
        // SB(1,0) at y=64: 64+32 == 96, NOT < 80 -> bottom edge (binary
        // SPLIT-vs-HORZ).
        assert_eq!(edge_has_rows_cols(aw, ah, 0, 64, 32), (false, true));
        // SB(1,1): both -> forced SPLIT, no symbol coded.
        assert_eq!(edge_has_rows_cols(aw, ah, 64, 64, 32), (false, false));
        // Descending into SB(1,1): the 32-node at (64,64) is still a BOTTOM
        // edge (64+16 == 80, not < 80) but no longer a right edge (80 < 96).
        assert_eq!(edge_has_rows_cols(aw, ah, 64, 64, 16), (false, true));
        // Its 16-node is fully interior (72 < 80, 72 < 96) — the recursion
        // terminates on in-frame leaves, which is why nothing codes half a
        // block.
        assert_eq!(edge_has_rows_cols(aw, ah, 64, 64, 8), (true, true));
    }

    /// While the aligned dims are a multiple of 8, an 8x8 node can never be an
    /// edge node — the invariant that keeps the search's `MIN_BLOCK_SIZE` base
    /// case (which can only emit PARTITION_NONE) legal at the frame border.
    #[test]
    fn eight_pixel_nodes_are_never_edge_nodes() {
        for (aw, ah) in [(96usize, 80usize), (72, 40), (200, 104), (64, 64)] {
            let mut x = 0;
            while x < aw {
                let mut y = 0;
                while y < ah {
                    // half = 4 for an 8x8 node
                    assert_eq!(
                        edge_has_rows_cols(aw, ah, x, y, 4),
                        (true, true),
                        "8x8 node at ({x},{y}) in {aw}x{ah} must be interior"
                    );
                    y += 8;
                }
                x += 8;
            }
        }
    }

    /// A 64-aligned frame has no edge nodes at any partition size — this is the
    /// property that makes the edge coding byte-neutral on every currently
    /// gated cell (identity matrix 54/54).
    #[test]
    fn sixty_four_aligned_frames_have_no_edge_nodes() {
        for (aw, ah) in [(64usize, 64usize), (128, 128), (192, 64), (256, 192)] {
            for half in [4usize, 8, 16, 32] {
                let node = half * 2;
                let mut x = 0;
                while x < aw {
                    let mut y = 0;
                    while y < ah {
                        assert_eq!(
                            edge_has_rows_cols(aw, ah, x, y, half),
                            (true, true),
                            "{node}x{node} node at ({x},{y}) in {aw}x{ah} must be interior"
                        );
                        y += node;
                    }
                    x += node;
                }
            }
        }
    }

    /// pad_input_plane edge-replicates the TRUE edge out to the SB extent,
    /// matching C's pad_input_picture + generate_padding net content
    /// (VERIFIED 2026-07-18, docs/arbitrary-dims-port-map.md). 96x80 is
    /// 8-aligned (aligned==true) so ALL padding is the generate_padding
    /// step: ext = 128x128 (b64 grid), col 95 / row 79 are the true edge.
    #[test]
    fn pad_input_plane_replicates_true_edge_to_sb_extent_96x80() {
        let dims = FrameDims::new(96, 80);
        let sb = 64;
        let (ew, eh) = (dims.sb_ext_w(sb), dims.sb_ext_h(sb));
        assert_eq!((ew, eh), (128, 128)); // ceil(96/64)*64, ceil(80/64)*64
        // Fill the true 96x80 region with a pattern where every pixel is
        // distinct enough to catch a wrong replication source.
        let mut plane = alloc::vec![0u8; ew * eh];
        for r in 0..80 {
            for c in 0..96 {
                plane[r * ew + c] = ((r * 7 + c * 3) & 0xff) as u8;
            }
        }
        pad_input_plane(&mut plane, &dims, sb);
        let at = |r: usize, c: usize| plane[r * ew + c];
        // Right pad [96,128) x [0,80): replicate column 95.
        for r in 0..80 {
            let edge = at(r, 95);
            for c in 96..128 {
                assert_eq!(at(r, c), edge, "right pad r={r} c={c}");
            }
        }
        // Bottom pad [0,96) x [80,128): replicate row 79.
        for c in 0..96 {
            let edge = at(79, c);
            for r in 80..128 {
                assert_eq!(at(r, c), edge, "bottom pad r={r} c={c}");
            }
        }
        // Bottom-right corner [96,128) x [80,128): the corner pixel (95,79)
        // (horizontal-then-vertical order — row 79's right pad first).
        let corner = at(79, 95);
        for r in 80..128 {
            for c in 96..128 {
                assert_eq!(at(r, c), corner, "corner r={r} c={c}");
            }
        }
    }

    /// Chroma cropped-TX extents use the frame's actual subsampling shifts.
    /// The 256x256 4:4:4 witness at chroma origin (128,32) must keep a full
    /// 32x32 spatial extent; shifting the aligned width by one anyway makes
    /// the x extent zero and suppresses every spatial/psy distortion term.
    #[test]
    fn cropped_tx_dims_uv_follows_actual_subsampling() {
        let mut dims = FrameDims::new(256, 256);
        dims.ss_x = 1;
        dims.ss_y = 1;
        assert_eq!(cropped_tx_dims_uv(&dims, 64, 16, 32, 32), (32, 32));
        assert_eq!(cropped_tx_dims_uv(&dims, 120, 16, 32, 32), (8, 32));
        dims.ss_x = 0;
        dims.ss_y = 0;
        assert_eq!(cropped_tx_dims_uv(&dims, 128, 32, 32, 32), (32, 32));
        assert_eq!(cropped_tx_dims_uv(&dims, 240, 32, 32, 32), (16, 32));
        assert_eq!(cropped_tx_dims_uv(&dims, 128, 240, 32, 32), (32, 16));
    }

    /// Full-SB (64-aligned) frame: the SB extent equals aligned, so
    /// pad_input_plane is a no-op — the byte-neutral guarantee for every
    /// existing full-SB identity-matrix cell.
    #[test]
    fn pad_input_plane_is_noop_on_full_sb_frame() {
        let dims = FrameDims::new(128, 128);
        let sb = 64;
        assert_eq!((dims.sb_ext_w(sb), dims.sb_ext_h(sb)), (128, 128));
        let orig: alloc::vec::Vec<u8> = (0..128 * 128).map(|i| (i & 0xff) as u8).collect();
        let mut plane = orig.clone();
        pad_input_plane(&mut plane, &dims, sb);
        assert_eq!(plane, orig, "full-SB pad must be a no-op");
    }
}
