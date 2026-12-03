//! Deblocking: filter-level selection, frame geometry, and decoder-exact
//! frame application.
//!
//! Level picker: C-exact port of the closed-form q-based selection
//! (`svt_av1_pick_filter_level_by_q`, Source/Lib/Codec/deblocking_filter.c:1026,
//! 8-bit KEY_FRAME specialization — see [`pick_filter_levels_key_frame`]).
//!
//! Frame application: ports the DECODER's edge walk (libaom
//! av1/common/av1_loopfilter.c set_lpf_parameters +
//! av1_filter_block_plane_vert/_horz; SVT's deblocking_filter.c carries the
//! same code) over the per-4x4 geometry recorded during the entropy walk.

use alloc::vec::Vec;
use svtav1_dsp::loop_filter as lf;

/// AV1 MAX_LOOP_FILTER.
const MAX_LOOP_FILTER: i32 = 63;

/// Frame loop-filter levels as signaled in the frame header
/// (spec 5.9.11): `[0]` = luma vertical edges, `[1]` = luma horizontal
/// edges, `[2]` = U plane, `[3]` = V plane (both edge directions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LfLevels {
    pub levels: [u8; 4],
}

impl LfLevels {
    /// True when any plane has a nonzero level (filtering happens at all).
    pub fn any(&self) -> bool {
        // Chroma filtering requires luma levels nonzero (the decoder's
        // plane loop breaks out entirely when both luma levels are 0 —
        // svt_aom_loop_filter_sb / libaom check_planes_to_loop_filter).
        self.levels[0] != 0 || self.levels[1] != 0
    }
}

/// C-exact port of `svt_av1_pick_filter_level_by_q`
/// (deblocking_filter.c:1026) for 8-bit KEY_FRAME pictures.
///
/// The C function reduces to a closed form for still/key frames:
/// - `me_based_dlf_skip` returns immediately for I_SLICE (do_y = do_uv =
///   true), so no zero-forcing applies.
/// - The min-ref-filter-level scan never runs (key frames reference
///   nothing), leaving `min_ref_filter_level[*] = MAX_LOOP_FILTER` (truthy),
///   so every level takes the `clamp(filt_guess, 0, 63)` arm.
/// - 8-bit KEY_FRAME: `filt_guess = ROUND_POWER_OF_TWO(q * 17563 - 421574,
///   18)` with `q = svt_aom_ac_quant_qtx(qindex, 0, 8-bit)` (the AC step
///   table), a linear fit of the searched level ("Keyframes: filt_guess =
///   q * 0.06699 - 1.60817" per the C comment).
/// - `filt_guess_chroma = filt_guess / 2` (C truncating integer division,
///   applied BEFORE clamping), then each level clamps to [0, 63].
///
/// Returns `[filt_guess, filt_guess, chroma, chroma]` for
/// `[level0, level1, U, V]`.
pub fn pick_filter_levels_key_frame(qindex: u8, bit_depth: u8) -> LfLevels {
    // ONE transcription: [`crate::dlf_arm::pick_filter_level_by_q`] carries
    // C's whole function, INTER arms included, and this is the key-frame
    // corner of it. Keeping a second copy here is exactly the failure
    // `docs/WORKING-ON-THIS.md` §4 records (two transcriptions of the same C
    // function diverged, and the wrong copy was the one the inter path used).
    crate::dlf_arm::pick_filter_level_by_q(&key_frame_pick_inputs(qindex, bit_depth))
}

/// The key-frame corner of [`crate::dlf_arm::DlfPickInputs`], shared by both
/// pickers' key-frame wrappers.
///
/// `refs` is EMPTY, which is what makes `tot_ref_frame_types == 0` and
/// therefore leaves `min_ref_filter_level` at its `MAX_LOOP_FILTER` seed (so
/// every by-q level takes the `clamp(filt_guess)` arm) and `dlf_avg` inert.
/// `is_intra_slice` makes `me_based_dlf_skip` return before it reads
/// `avg_me_sad`, and `frame_is_boosted` forces the search arms.
pub(crate) fn key_frame_pick_inputs(
    qindex: u8,
    bit_depth: u8,
) -> crate::dlf_arm::DlfPickInputs<'static> {
    crate::dlf_arm::DlfPickInputs {
        // Level 1 is the lowest `enabled` row of `set_dlf_controls` and the
        // one that reads nothing: `sb_based_dlf`/`dlf_avg`/`use_ref_avg_*`/
        // `zero_filter_strength_lvl`/`prev_dlf_dist_th` are all 0. Neither
        // entry point below reads `sb_based_dlf` — the CALLER already chose
        // which one to run from it — so this is a neutral filler, not a
        // claim about the frame's real level.
        ctrls: crate::port_enc_mode_config::ctrls::DlfCtrls {
            enabled: 1,
            ..Default::default()
        },
        frame_type_is_key: true,
        is_intra_slice: true,
        frame_is_boosted: true,
        frame_is_leaf: false,
        hierarchical_levels: 0,
        temporal_layer_index: 0,
        // Provably unread on both key wrappers: the by-q picker indexes
        // `inter_frame_multiplier` only on the non-key arm, and
        // `me_based_dlf_skip` returns on `is_intra_slice` before the
        // `disable_dlf_th` lookup. Callers such as `segmentation.rs` do not
        // carry a resolution, which is only sound because of that.
        input_resolution: crate::port_enc_mode_config::ResolutionRange::R240p,
        refs: &[],
        avg_me_sad: 0,
        base_qindex: qindex,
        bit_depth,
    }
}

/// The two bit-depth-dependent kernels the deblock-LEVEL search calls. C
/// selects both on `scs->is_16bit_pipeline`: `svt_av1_loop_filter_frame`
/// dispatches to the highbd lpf family, and `picture_sse_calculations`
/// (deblocking_filter.c:768) picks `svt_full_distortion_kernel16_bits` over
/// `svt_spatial_full_distortion_kernel`. The hill-climb around them
/// (`search_filter_level`, deblocking_filter.c:838) is one shared body.
pub trait DlfPixel: Copy + Default {
    #[allow(clippy::too_many_arguments)]
    fn filter_plane(
        buf: &mut [Self],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        bit_depth: u8,
    );

    /// `picture_sse_calculations` (deblocking_filter.c:752).
    fn plane_sse(a: &[Self], b: &[Self], w: usize, h: usize) -> i64;

    /// Little-endian bytes of one plane, for the `SVTAV1_DLF_TRY_BIN` dump
    /// (debug only — same packing as C's `SVT_LFRECON_BIN` interposer:
    /// 1 B/px at bd8, u16 LE at bd10).
    #[cfg(feature = "std")]
    fn dump_bytes(buf: &[Self]) -> alloc::vec::Vec<u8>;
}

impl DlfPixel for u8 {
    fn filter_plane(
        buf: &mut [u8],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        _bit_depth: u8,
    ) {
        filter_plane(
            buf, stride, plane_w, plane_h, plane, ss, level_vert, level_horz, geom, sharpness,
        );
    }

    fn plane_sse(a: &[u8], b: &[u8], w: usize, h: usize) -> i64 {
        plane_sse(a, b, w, h)
    }

    #[cfg(feature = "std")]
    fn dump_bytes(buf: &[u8]) -> alloc::vec::Vec<u8> {
        buf.to_vec()
    }
}

impl DlfPixel for u16 {
    fn filter_plane(
        buf: &mut [u16],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        bit_depth: u8,
    ) {
        filter_plane_hbd(
            buf, stride, plane_w, plane_h, plane, ss, level_vert, level_horz, geom, sharpness,
            bit_depth,
        );
    }

    /// `svt_full_distortion_kernel16_bits` (pic_operators.c:100) — the
    /// is_16bit arm of `picture_sse_calculations`.
    fn plane_sse(a: &[u16], b: &[u16], w: usize, h: usize) -> i64 {
        svtav1_dsp::hbd::full_distortion_kernel16_bits(a, 0, w, b, 0, w, w, h) as i64
    }

    #[cfg(feature = "std")]
    fn dump_bytes(buf: &[u16]) -> alloc::vec::Vec<u8> {
        buf.iter().flat_map(|p| p.to_le_bytes()).collect()
    }
}

pub(crate) trait DlfPixelStop: DlfPixel {
    #[allow(clippy::too_many_arguments)]
    fn filter_plane_with_stop(
        buf: &mut [Self],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        bit_depth: u8,
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()>;
}

impl DlfPixelStop for u8 {
    fn filter_plane_with_stop(
        buf: &mut [u8],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        _bit_depth: u8,
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()> {
        filter_plane_with_stop(
            buf, stride, plane_w, plane_h, plane, ss, level_vert, level_horz, geom, sharpness, stop,
        )
    }
}

impl DlfPixelStop for u16 {
    fn filter_plane_with_stop(
        buf: &mut [u16],
        stride: usize,
        plane_w: usize,
        plane_h: usize,
        plane: usize,
        ss: usize,
        level_vert: u8,
        level_horz: u8,
        geom: &DeblockGeom,
        sharpness: u8,
        bit_depth: u8,
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()> {
        filter_plane_hbd_with_stop(
            buf, stride, plane_w, plane_h, plane, ss, level_vert, level_horz, geom, sharpness,
            bit_depth, stop,
        )
    }
}

/// Inputs to the full-image deblock-level search (`LPF_PICK_FROM_FULL_IMAGE`).
pub struct DlfSearchInput<'a, P: DlfPixel = u8> {
    /// Source planes (`enhanced_pic` / `input_frame16bit`): the encoder input.
    pub y_src: &'a [P],
    pub u_src: &'a [P],
    pub v_src: &'a [P],
    /// Post-encode reconstruction, BEFORE any deblocking.
    pub y_recon: &'a [P],
    pub u_recon: &'a [P],
    pub v_recon: &'a [P],
    pub width: usize,
    pub height: usize,
    pub chroma_420: bool,
    pub geom: &'a DeblockGeom,
    /// `dlf_ctrls.early_exit_convergence` — 0 at allintra presets <= M3
    /// (dlf_level 1), 1 at M4/M5 (dlf_level 2); `svt_aom_set_dlf_controls`
    /// enc_mode_config.c:2235.
    pub early_exit_convergence: i32,
    /// Signaled loop_filter_sharpness (CLIP3(0,7,config.sharpness)).
    /// 0 in mainline mode; the svt-av1-hdr fork defaults sharpness to 1,
    /// which changes the deblock thresholds used by BOTH the level search
    /// trials and the final application (and the FH sharpness bits).
    pub sharpness: u8,
    /// Encoder bit depth (8 or 10) — reaches the lpf kernels' threshold
    /// shift. Inert on the u8 instantiation.
    pub bit_depth: u8,
}

/// Sum of squared differences over one plane —
/// `svt_spatial_full_distortion_kernel` as called by
/// `picture_sse_calculations` (deblocking_filter.c:743) with the full
/// aligned plane dims (our frames are 64-aligned by construction).
pub fn plane_sse(a: &[u8], b: &[u8], w: usize, h: usize) -> i64 {
    debug_assert!(a.len() >= w * h && b.len() >= w * h);
    let mut sum = 0u64;
    for r in 0..h {
        let ar = &a[r * w..r * w + w];
        let br = &b[r * w..r * w + w];
        for (pa, pb) in ar.iter().zip(br.iter()) {
            let d = i64::from(*pa) - i64::from(*pb);
            sum += (d * d) as u64;
        }
    }
    sum as i64
}

/// Chroma subsampling shift for the supported 4:2:0/4:4:4 surfaces. The
/// deblock API predates the 4:4:4 bring-up and carries only a "has chroma"
/// bool, so infer the plane shape from the chroma slice: 4:4:4 planes cover
/// the luma-aligned frame area, 4:2:0 planes cover a quarter of it. This is
/// internal pipeline state, not caller-controlled untrusted input.
fn chroma_shift<P>(width: usize, height: usize, chroma: &[P]) -> usize {
    if chroma.len() >= width * height { 0 } else { 1 }
}

/// C `try_filter_frame` (deblocking_filter.c:777) for one plane: apply the
/// candidate level(s) to a scratch copy of the unfiltered recon and return
/// the SSE vs the source. C filters the live recon then restores it from
/// `temp_lf_recon_buffer`; filtering a scratch clone is arithmetically
/// identical (the kernels are pure functions of the pre-filter plane).
#[allow(clippy::too_many_arguments)]
fn try_filter_plane<P: DlfPixel, F>(
    input: &DlfSearchInput<'_, P>,
    scratch: &mut Vec<P>,
    plane: usize,
    lvl0: u8,
    lvl1: u8,
    stop: &dyn enough::Stop,
    filter_fn: &mut F,
) -> crate::EncodeResult<i64>
where
    F: FnMut(
        &mut [P],
        usize,
        usize,
        usize,
        usize,
        usize,
        u8,
        u8,
        &DeblockGeom,
        u8,
        u8,
        &dyn enough::Stop,
    ) -> crate::EncodeResult<()>,
{
    let subs = if plane == 0 {
        0
    } else {
        chroma_shift(input.width, input.height, input.u_recon)
    };
    let (src, recon, w, h) = match plane {
        0 => (input.y_src, input.y_recon, input.width, input.height),
        1 => (
            input.u_src,
            input.u_recon,
            input.width >> subs,
            input.height >> subs,
        ),
        _ => (
            input.v_src,
            input.v_recon,
            input.width >> subs,
            input.height >> subs,
        ),
    };
    scratch.clear();
    scratch.extend_from_slice(&recon[..w * h]);
    // svt_av1_loop_filter_frame(recon, pcs, plane, plane + 1): zero levels
    // leave the plane untouched (the per-SB walk skips planes whose level
    // is 0 — svt_aom_loop_filter_sb plane gating).
    if lvl0 != 0 || lvl1 != 0 {
        filter_fn(
            scratch,
            w,
            w,
            h,
            plane,
            subs,
            lvl0,
            lvl1,
            input.geom,
            input.sharpness, // = signaled loop_filter_sharpness (fork default 1)
            input.bit_depth,
            stop,
        )?;
    }
    crate::stop_check(stop)?;
    let sse = P::plane_sse(src, scratch, w, h);
    #[cfg(feature = "std")]
    if crate::dbgenv::dlfdbg() {
        std::eprintln!("DLF_TRY plane={plane} lvl0={lvl0} lvl1={lvl1} w={w} h={h} sse={sse}");
    }
    // Trial-plane dump: the port half of the deblock-KERNEL oracle. C's half
    // is `SVT_LFRECON_BIN` (wrap_recon.c), which can only capture the FINAL
    // application at C's picked level — so pin this to that level and the two
    // planes must be byte-identical whenever the pre-filter recon is.
    #[cfg(feature = "std")]
    if let (Some(prefix), Some(lvl)) =
        (crate::dbgenv::dlf_try_bin(), crate::dbgenv::dlf_try_level())
        && lvl.parse::<u8>() == Ok(lvl0)
        && lvl0 == lvl1
    {
        let _ = std::fs::write(
            std::format!("{prefix}.p{plane}"),
            P::dump_bytes(&scratch[..w * h]),
        );
    }
    Ok(sse)
}

/// C `search_filter_level` (deblocking_filter.c:832) — the
/// LPF_PICK_FROM_FULL_IMAGE hill-climb over candidate levels with real
/// filtering trials, specialized to STILL/KEY frames:
/// - `last_frame_filter_level` is all-zero (nothing writes the FH lf levels
///   before dlf_process on the sb_based_dlf=0 path; instrumented C confirms
///   `SEARCH last=[0,0,0,0] filt_mid=0 step=4` on every tracked cell), so
///   the start level and the plane-0 dir-2 average are 0.
/// - `bias >>= 1` unconditionally: tx_mode is always TX_MODE_SELECT
///   (!= ONLY_4X4) under FTR_COUPLE_VLPD0_TXS_PER_SB.
///
/// Returns (best level, ss_err[0], ss_err[best]) — the zero/best SSEs feed
/// the caller's bookkeeping (pcs->zero_filt_sse / best_filt_sse).
#[allow(clippy::too_many_arguments)]
fn search_filter_level<P: DlfPixel, F>(
    input: &DlfSearchInput<'_, P>,
    scratch: &mut Vec<P>,
    plane: usize,
    dir: i32,
    last_frame_filter_level: [i32; 4],
    conv_th: i32,
    stop: &dyn enough::Stop,
    filter_fn: &mut F,
) -> crate::EncodeResult<(i32, i64, i64)>
where
    F: FnMut(
        &mut [P],
        usize,
        usize,
        usize,
        usize,
        usize,
        u8,
        u8,
        &DeblockGeom,
        u8,
        u8,
        &dyn enough::Stop,
    ) -> crate::EncodeResult<()>,
{
    crate::stop_check(stop)?;
    let min_filter_level = 0i32;
    let max_filter_level = MAX_LOOP_FILTER;
    let mut filt_direction = 0i32;

    let lvl = match plane {
        0 => {
            if dir > 1 {
                (last_frame_filter_level[0] + last_frame_filter_level[1] + 1) >> 1
            } else {
                last_frame_filter_level[dir as usize]
            }
        }
        1 => last_frame_filter_level[2],
        _ => last_frame_filter_level[3],
    };
    let mut filt_mid = lvl.clamp(min_filter_level, max_filter_level);
    let mut filter_step = if filt_mid < 16 { 4 } else { filt_mid / 4 };

    // ss_err[level] = -1 means "not evaluated".
    let mut ss_err = [-1i64; (MAX_LOOP_FILTER + 1) as usize];

    // try_filter_frame at filt_mid. For plane 0 with dir == 2 both luma
    // levels take the candidate; chroma planes carry one level.
    let mut try_level = |scratch: &mut Vec<P>, level: i32| -> crate::EncodeResult<i64> {
        let (l0, l1) = if plane == 0 {
            // dir == 2 on the still path (dir 0/1 would mix in the frame
            // header's other-direction level, which is only exercised by
            // LPF_PICK_FROM_SUBIMAGE — not ported).
            debug_assert_eq!(dir, 2);
            (level as u8, level as u8)
        } else {
            debug_assert_eq!(dir, 0);
            (level as u8, level as u8)
        };
        try_filter_plane(input, scratch, plane, l0, l1, stop, filter_fn)
    };

    let mut best_err = try_level(scratch, filt_mid)?;
    let mut filt_best = filt_mid;
    ss_err[filt_mid as usize] = best_err;

    let mut tot_convergence = 0i32;
    while filter_step > 0 {
        crate::stop_check(stop)?;
        let filt_high = (filt_mid + filter_step).min(max_filter_level);
        let filt_low = (filt_mid - filter_step).max(min_filter_level);

        // Bias against raising the level in favour of lowering it.
        let mut bias = (best_err >> (15 - (filt_mid / 8))) * i64::from(filter_step);
        // tx_mode != ONLY_4X4 (always TX_MODE_SELECT): bias less for large
        // block sizes.
        bias >>= 1;

        if filt_direction <= 0 && filt_low != filt_mid {
            if ss_err[filt_low as usize] < 0 {
                crate::stop_check(stop)?;
                ss_err[filt_low as usize] = try_level(scratch, filt_low)?;
            }
            // Bias toward the lower loop-filter value when close.
            if ss_err[filt_low as usize] < (best_err + bias) {
                if ss_err[filt_low as usize] < best_err {
                    best_err = ss_err[filt_low as usize];
                }
                filt_best = filt_low;
            }
        }
        if filt_direction >= 0 && filt_high != filt_mid {
            if ss_err[filt_high as usize] < 0 {
                crate::stop_check(stop)?;
                ss_err[filt_high as usize] = try_level(scratch, filt_high)?;
            }
            // Raising the level must beat the bias.
            if ss_err[filt_high as usize] < (best_err - bias) {
                best_err = ss_err[filt_high as usize];
                filt_best = filt_high;
            }
        }

        if filt_best == filt_mid {
            tot_convergence += 1;
            if tot_convergence == conv_th {
                filter_step = 0;
            } else {
                filter_step /= 2;
            }
            filt_direction = 0;
        } else {
            filt_direction = if filt_best < filt_mid { -1 } else { 1 };
            filt_mid = filt_best;
        }
    }
    best_err = ss_err[filt_best as usize];

    #[cfg(feature = "std")]
    if crate::dbgenv::dlfdbg() {
        std::eprintln!("DLF_PICK plane={plane} dir={dir} level={filt_best} sse={best_err}");
    }

    Ok((filt_best, ss_err[0], best_err))
}

/// C-exact `svt_av1_pick_filter_level(.., LPF_PICK_FROM_FULL_IMAGE)`
/// (deblocking_filter.c:1138) + the dlf_process zero-SSE guard
/// (dlf_process.c:103), for STILL/KEY frames at allintra presets <= M5
/// (`get_dlf_level_allintra` 1/2 -> `sb_based_dlf = 0`,
/// enc_mode_config.c:2214).
///
/// Key-frame facts baked in (each verified on the instrumented library —
/// `DLFDBG SEARCH/STEP/PICK/FINAL/GUARD` captures, docs/captures):
/// - sharpness_level = 0 (config sharpness 0, tune != VQ/IQ/MS_SSIM).
/// - The dlf_avg reference-average block is skipped
///   (`tot_ref_frame_types == 0` — captured `GUARD .. tot_refs=0`).
/// - `me_based_dlf_skip` returns immediately for I_SLICE (do_y = do_uv).
/// - `frame_is_boosted` is true for key frames, so luma ALWAYS searches
///   (never the use_ref_avg_y arm) and chroma searches whenever luma picked
///   a nonzero level (never the use_ref_avg_uv arm).
/// - The dlf_process zero-SSE guard (`zero_filt_sse == -1` recompute) can
///   never fire: the luma search starts at level 0, so ss_err[0] is always
///   evaluated and zero_filt_sse != -1. Not ported (documented no-op).
///   SVTAV1_RECONDBG: dump SSE(source, UNFILTERED recon) per plane + the raw
///   pre-DLF recon planes (`SVTAV1_RECON_BIN=<prefix>` → `<prefix>.p{0,1,2}`,
///   tightly packed). Pure function of the recon — separates "the filter
///   searches diverge" from "the recon they read already diverges". C's
///   counterpart is the --wrap interposer in tools/capture_c_trace/
///   wrap_recon.c, which reports C's own `picture_sse_calculations` at the
///   same pipeline point (dlf_process.c:101 — recon final, not yet
///   deblocked). Called from the pipeline BEFORE the DLF path split so it
///   fires at EVERY preset (it used to live inside
///   `pick_filter_levels_full_search`, dead at presets >= M6 whose dlf level
///   uses the closed-form picker — the #90 coverage gap). Validate on a
///   byte-identical cell before trusting a mismatch on a diverging one.
#[cfg(feature = "std")]
#[allow(clippy::too_many_arguments)]
pub fn recondbg_dump(
    y_src: &[u8],
    u_src: &[u8],
    v_src: &[u8],
    y_recon: &[u8],
    u_recon: &[u8],
    v_recon: &[u8],
    width: usize,
    height: usize,
    chroma_420: bool,
) {
    if !crate::dbgenv::recondbg() {
        return;
    }
    let (cw, ch) = (width / 2, height / 2);
    let bin = crate::dbgenv::raw_var("SVTAV1_RECON_BIN").ok();
    #[allow(clippy::type_complexity)]
    // inline tuple documents the shape; a `type` alias would hide it
    let mut planes: alloc::vec::Vec<(usize, &[u8], &[u8], usize, usize)> =
        alloc::vec![(0, y_src, y_recon, width, height)];
    if chroma_420 {
        planes.push((1, u_src, u_recon, cw, ch));
        planes.push((2, v_src, v_recon, cw, ch));
    }
    // One file set per frame, like C's `call=<n>` gate: without the counter a
    // multi-frame run overwrites frame 0's planes with the last frame's.
    static CALL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    let call = CALL.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    for (p, src, recon, w, h) in planes {
        eprintln!(
            "RECON_SSE call={call} plane={p} sse={}",
            plane_sse(src, recon, w, h)
        );
        // Raw plane, tightly packed — same layout the C interposer writes
        // (its rows are buffer[p] + r*stride[p], stride removed), so the
        // two dump files diff byte-for-byte and the first differing offset
        // localizes the first divergent superblock.
        if let Some(b) = &bin {
            let _ = std::fs::write(format!("{b}.f{call}.p{p}"), &recon[..w * h]);
        }
    }
}

pub fn pick_filter_levels_full_search<P: DlfPixel>(
    input: &DlfSearchInput<'_, P>,
) -> crate::EncodeResult<LfLevels> {
    let pick = key_frame_pick_inputs(0, input.bit_depth);
    Ok(pick_filter_levels_full_image(input, &pick)?.levels)
}

/// C `svt_av1_pick_filter_level(.., LPF_PICK_FROM_FULL_IMAGE)` for ANY frame
/// type — the pixel half of [`crate::dlf_arm::pick_filter_level_full_image`],
/// which carries every branch.
///
/// Split this way because the branch structure is the part that differs
/// between a key frame and an inter one (reference-average seeding,
/// `use_ref_avg_*` copies, the `prev_dlf_dist < 5` shut-off) while the hill
/// climb underneath is identical. The closure is C's `search_filter_level`.
///
/// The returned `zero_filt_sse` / `best_filt_sse` are C's `pcs->` fields
/// with its `-1` "not evaluated" sentinel intact — `dlf_process.c:103/:115`
/// recomputes each from the recon when the frame filters but the search
/// never ran, which is exactly the state the `use_ref_avg_y` arm leaves.
pub fn pick_filter_levels_full_image<P: DlfPixel>(
    input: &DlfSearchInput<'_, P>,
    pick: &crate::dlf_arm::DlfPickInputs<'_>,
) -> crate::EncodeResult<crate::dlf_arm::DlfPick> {
    pick_filter_levels_full_image_inner(
        input,
        pick,
        &enough::Unstoppable,
        &mut |buf, stride, pw, ph, plane, ss, lv, lh, geom, sharp, bd, _| {
            P::filter_plane(buf, stride, pw, ph, plane, ss, lv, lh, geom, sharp, bd);
            Ok(())
        },
    )
}

pub(crate) fn pick_filter_levels_full_image_with_stop<P: DlfPixelStop>(
    input: &DlfSearchInput<'_, P>,
    pick: &crate::dlf_arm::DlfPickInputs<'_>,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<crate::dlf_arm::DlfPick> {
    pick_filter_levels_full_image_inner(input, pick, stop, &mut P::filter_plane_with_stop)
}

fn pick_filter_levels_full_image_inner<P: DlfPixel, F>(
    input: &DlfSearchInput<'_, P>,
    pick: &crate::dlf_arm::DlfPickInputs<'_>,
    stop: &dyn enough::Stop,
    filter_fn: &mut F,
) -> crate::EncodeResult<crate::dlf_arm::DlfPick>
where
    F: FnMut(
        &mut [P],
        usize,
        usize,
        usize,
        usize,
        usize,
        u8,
        u8,
        &DeblockGeom,
        u8,
        u8,
        &dyn enough::Stop,
    ) -> crate::EncodeResult<()>,
{
    crate::stop_check(stop)?;
    let mut scratch: Vec<P> = svtav1_types::try_with_capacity![input.width * input.height]?;
    // Chroma filtering is unreachable on a monochrome encode: C's chroma
    // searches read planes that do not exist. Reported as a level of 0,
    // which is what the frame header then codes.
    let chroma = input.chroma_420;
    let mut cancelled = None;
    let result = crate::dlf_arm::pick_filter_level_full_image(pick, |plane, dir, last| {
        if cancelled.is_some() || (plane != 0 && !chroma) {
            return (0, -1, -1);
        }
        match search_filter_level(
            input,
            &mut scratch,
            plane,
            dir,
            last,
            input.early_exit_convergence,
            stop,
            filter_fn,
        ) {
            Ok(value) => value,
            Err(e) => {
                cancelled = Some(e);
                (0, -1, -1)
            }
        }
    });
    if let Some(e) = cancelled {
        return Err(e);
    }
    Ok(result)
}

/// Per-4x4 (mode-info unit) frame geometry for deblocking, recorded during
/// the entropy walk — the same data a decoder derives from parsed
/// partitions/modes: which coded block covers each mi, the block dims
/// (single-TX-per-block invariant: TX dims == block dims for luma, and
/// (bw/2, bh/2) for 4:2:0 chroma via av1_get_max_uv_txsize), and the
/// signaled skip for inter blocks (mbmi->skip_txfm && is_inter_block).
pub struct DeblockGeom {
    /// Luma mi columns (frame_width / 4).
    pub mi_cols: usize,
    /// Luma mi rows (frame_height / 4).
    pub mi_rows: usize,
    /// Covering block's identity per mi (origin mi index; the decoder's
    /// equivalent is the shared MB_MODE_INFO pointer in mi_grid_base —
    /// `pu_edge = mi_prev != mbmi` compares these).
    block_id: Vec<u32>,
    /// Covering BLOCK's width in pixels (bsize — the chroma TX dims
    /// derive from THESE: chroma never splits with luma tx_depth,
    /// av1_get_max_uv_txsize is bsize-based).
    bw: Vec<u8>,
    /// Covering block's height in pixels.
    bh: Vec<u8>,
    /// Luma TX width in pixels per mi (== block dims at tx_depth 0;
    /// quartered at tx_depth 1 — the decoder's tx_size grid that the
    /// LUMA edge mask walks).
    tw: Vec<u8>,
    /// Luma TX height in pixels per mi.
    th: Vec<u8>,
    /// TRUE (unpadded, coded) LUMA frame width — NOT `mi_cols * 4`.
    ///
    /// AV1 spec 7.14.5 ("edge loop filter process") sets `onScreen = 0`, and
    /// filters nothing, when `x >= FrameWidth` or `y >= FrameHeight`. C reads
    /// the same bound off `plane_ptr->dst.width`, which
    /// `svt_av1_setup_dst_planes` (deblocking_filter.c:150-155) deliberately
    /// fills with `max_input_luma_width - max_input_pad_right` — its own
    /// comment cites 7.14.2 for "should be the UNPADDED width/height" — and
    /// `set_lpf_parameters` (:225-230) returns TX_4X4 with `filter_length = 0`
    /// above it.
    ///
    /// The bound bites at MI-UNIT granularity, so it is only observable when
    /// a 4x4 unit starts at or past the true edge, i.e. when
    /// `true_w % 8 == 4` (aligned adds exactly 4 px: 188 -> 192). Every other
    /// residue rounds up past the last mi start and the guard is inert —
    /// which is why 188x256 was the only cell in a 648-cell scan that saw it.
    true_w: usize,
    /// TRUE (unpadded, coded) LUMA frame height — see [`Self::true_w`].
    true_h: usize,
    decoder_chroma_bounds: bool,
    /// `mbmi->skip_txfm && is_inter_block(mbmi)`: intra blocks are never
    /// "skipped" for deblocking purposes.
    skip_inter: Vec<bool>,
    /// The raw signaled `mbmi->skip_txfm` (any block type) — CDEF's
    /// per-8x8 skip-all test uses this directly (libaom
    /// is_8x8_block_skip, av1/common/cdef.c:29).
    skip: Vec<bool>,
}

impl DeblockGeom {
    /// Use ceiling chroma dimensions for normative output reconstruction.
    /// Search retains C's truncating bounds so this does not change decisions.
    pub(crate) fn use_decoder_chroma_bounds(&mut self) {
        self.decoder_chroma_bounds = true;
    }

    /// `width`/`height` are the ALIGNED (mi-grid) dims; `true_w`/`true_h` are
    /// the CODED dims the frame header signals, which the spec-7.14.5
    /// `onScreen` guard is measured against (see [`Self::true_w`]). They are
    /// equal on an 8-aligned input.
    pub fn new(width: usize, height: usize, true_w: usize, true_h: usize) -> Self {
        assert!(width.is_multiple_of(4) && height.is_multiple_of(4));
        assert!(true_w <= width && true_h <= height);
        let mi_cols = width / 4;
        let mi_rows = height / 4;
        let n = mi_cols * mi_rows;
        Self {
            mi_cols,
            mi_rows,
            true_w,
            true_h,
            decoder_chroma_bounds: false,
            block_id: alloc::vec![u32::MAX; n],
            bw: alloc::vec![0; n],
            bh: alloc::vec![0; n],
            tw: alloc::vec![0; n],
            th: alloc::vec![0; n],
            skip_inter: alloc::vec![false; n],
            skip: alloc::vec![false; n],
        }
    }

    /// Geometry carrying frame/true dimensions only, without allocating the
    /// per-MI grids — used as the write-only sink during `cdf_only` funnel
    /// replay where `record_*` is skipped.
    pub(crate) fn dims_only(width: usize, height: usize, true_w: usize, true_h: usize) -> Self {
        assert!(width.is_multiple_of(4) && height.is_multiple_of(4));
        assert!(true_w <= width && true_h <= height);
        Self {
            mi_cols: width / 4,
            mi_rows: height / 4,
            true_w,
            true_h,
            decoder_chroma_bounds: false,
            block_id: alloc::vec::Vec::new(),
            bw: alloc::vec::Vec::new(),
            bh: alloc::vec::Vec::new(),
            tw: alloc::vec::Vec::new(),
            th: alloc::vec::Vec::new(),
            skip_inter: alloc::vec::Vec::new(),
            skip: alloc::vec::Vec::new(),
        }
    }

    /// Record one coded block (in coding order, like the decoder fills
    /// mi_grid_base while parsing).
    pub fn record_block(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        is_inter: bool,
        skip: bool,
    ) {
        debug_assert!(w.is_power_of_two() || w == 4 * (w / 4)); // 4..=64 incl. rects
        let id = ((y / 4) * self.mi_cols + (x / 4)) as u32;
        let skip_inter = is_inter && skip;
        let (c0, c1) = (x / 4, ((x + w) / 4).min(self.mi_cols));
        if c0 >= c1 {
            return;
        }
        // One slice fill per array per row: the per-element form paid seven
        // bounds-checked stores per 4x4 unit.
        for my in y / 4..((y + h) / 4).min(self.mi_rows) {
            let r = my * self.mi_cols + c0..my * self.mi_cols + c1;
            self.block_id[r.clone()].fill(id);
            self.bw[r.clone()].fill(w as u8);
            self.bh[r.clone()].fill(h as u8);
            self.tw[r.clone()].fill(w as u8);
            self.th[r.clone()].fill(h as u8);
            self.skip_inter[r.clone()].fill(skip_inter);
            self.skip[r].fill(skip);
        }
    }

    /// Override the LUMA TX dims over one transform unit's span (called
    /// per txb after `record_block` when the block signals tx_depth > 0
    /// — the decoder's inverse-transform grid the luma edge mask sees).
    pub fn record_tx_dims(&mut self, x: usize, y: usize, tw: usize, th: usize) {
        let (c0, c1) = (x / 4, ((x + tw) / 4).min(self.mi_cols));
        if c0 >= c1 {
            return;
        }
        for my in y / 4..((y + th) / 4).min(self.mi_rows) {
            let r = my * self.mi_cols + c0..my * self.mi_cols + c1;
            self.tw[r.clone()].fill(tw as u8);
            self.th[r].fill(th as u8);
        }
    }

    /// CDEF's per-8x8 skip test: true when all four mi units of the 8x8
    /// whose top-left mi is (mi_row, mi_col) carry the signaled skip flag
    /// (libaom `is_8x8_block_skip`, av1/common/cdef.c:29 — the dlist in
    /// av1_cdef_compute_sb_list excludes exactly these blocks).
    pub fn is_8x8_all_skip(&self, mi_row: usize, mi_col: usize) -> bool {
        for r in mi_row..(mi_row + 2).min(self.mi_rows) {
            for c in mi_col..(mi_col + 2).min(self.mi_cols) {
                if !self.skip[r * self.mi_cols + c] {
                    return false;
                }
            }
        }
        true
    }

    /// True when EVERY 8x8 unit of the frame is all-skip — i.e. every
    /// 64x64 filter block's CDEF dlist is empty. C equivalence: the CDEF
    /// search kernel's `svt_sb_compute_cdef_list` returns 0 for every fb,
    /// so `pcs->skip_cdef_seg[]` is all-1 (cdef_process.c:385-392) and
    /// `finish_cdef_search` runs its strength selection with
    /// `sb_count == 0` (enc_cdef.c:1296-1316).
    pub fn cdef_frame_all_skip(&self) -> bool {
        for r in (0..self.mi_rows).step_by(2) {
            for c in (0..self.mi_cols).step_by(2) {
                if !self.is_8x8_all_skip(r, c) {
                    return false;
                }
            }
        }
        true
    }
}

use crate::lf_levels::EdgeDir;

/// Port of the decoder's `set_lpf_parameters` (libaom
/// av1/common/av1_loopfilter.c:224; SVT deblocking_filter.c:217),
/// specialized to our signaled configuration: segmentation off,
/// mode_ref_delta_enabled=0 — so `get_filter_level` reduces to
/// the frame level per (plane, direction) — C hardwires
/// `delta_lf_present = 0` (resource_coordination_process.c:434-441), so
/// there is no per-block delta.
///
/// (x, y) are PLANE-pixel coords of the 4x4 being visited; `levels` is
/// `(curr_level, pv_level)` — the filter level on each side of the edge
/// (aom `set_lpf_parameters` av1_loopfilter.c:450-490; the two are equal
/// without a per-block delta, but the decoder's rule is kept whole). Returns (advance in
/// plane-mi units, Some((filter_length, level)) when this edge filters)
/// where `level` is `curr != 0 ? curr : pv` — the decoder's "use the
/// not-skipped side's level" rule.
#[allow(clippy::too_many_arguments)]
fn lpf_params(
    geom: &DeblockGeom,
    dir: EdgeDir,
    x: usize,
    y: usize,
    plane: usize,
    ss: usize,
    levels: (u8, u8),
) -> (usize, Option<(u8, u8)>) {
    // Spec 7.14.5 `onScreen`: nothing is filtered at or past the TRUE frame
    // extent. C's identical guard is `set_lpf_parameters`
    // (deblocking_filter.c:225-230) reading `plane_ptr->dst.width/height`,
    // which `svt_av1_setup_dst_planes` fills with the UNPADDED dims; it
    // returns TX_4X4 with `filter_length = 0`, so the caller advances by ONE
    // mi unit and filters nothing. Chroma bound is `true >> ss`, C's own
    // truncating shift (deblocking_filter.c:166), not a ceiling.
    let (true_pw, true_ph) = if geom.decoder_chroma_bounds {
        (geom.true_w.div_ceil(1 << ss), geom.true_h.div_ceil(1 << ss))
    } else {
        (geom.true_w >> ss, geom.true_h >> ss)
    };
    if x >= true_pw || y >= true_ph {
        return (1, None);
    }
    // Chroma maps to the bottom/right mi of the co-located 8x8 luma block
    // (the `scale | ...` trick in C).
    let mi_row = ss | ((y << ss) >> 2);
    let mi_col = ss | ((x << ss) >> 2);
    let idx = mi_row * geom.mi_cols + mi_col;

    // Plane transform dims: LUMA edges walk the per-mi TX grid (quartered
    // at tx_depth 1); CHROMA TX is the plane BLOCK size — chroma never
    // splits with luma tx_depth (av1_get_max_uv_txsize is bsize-based,
    // one (bw/2, bh/2) TX per block, never 64-dim).
    let tx_dims = |i: usize| -> (usize, usize) {
        if plane == 0 {
            let (tw, th) = (geom.tw[i] as usize, geom.th[i] as usize);
            debug_assert!(tw >= 4 && th >= 4, "uncovered mi {i}");
            (tw, th)
        } else {
            let (bw, bh) = (geom.bw[i] as usize, geom.bh[i] as usize);
            debug_assert!(bw >= 4 && bh >= 4, "uncovered mi {i}");
            if ss == 0 {
                // 4:4:4: the chroma plane block is the luma block, but
                // `av1_get_max_uv_txsize` still caps coefficient transforms
                // through `av1_get_adjusted_tx_size` — a >32 dimension tiles
                // the plane block into <=32-pixel chroma TX units.
                let tx = crate::entropy::coeff_c::adjusted_tx_size(
                    crate::entropy::coeff_c::tx_size_from_dims(bw.min(64), bh.min(64)),
                );
                (
                    crate::entropy::coeff_c::TX_SIZE_WIDE[tx],
                    crate::entropy::coeff_c::TX_SIZE_HIGH[tx],
                )
            } else {
                // 4:2:0: chroma TX is never smaller than TX_4X4 —
                // av1_get_max_uv_txsize floors at 4x4 (a 4-wide/tall luma
                // block shares one 4x4 chroma TX across its 2x2 luma group
                // via is_chroma_reference). Without the floor, bw==4 gives a
                // 2-wide chroma dim and advance == 0 in filter_plane's edge
                // walk -> infinite loop.
                ((bw >> 1).max(4), (bh >> 1).max(4))
            }
        }
    };
    let (tw, th) = tx_dims(idx);
    let ts_dim = if dir == EdgeDir::Vert { tw } else { th };
    let advance = ts_dim >> 2;

    let coord = if dir == EdgeDir::Vert { x } else { y };
    // Not a transform edge: no filtering, advance across the TX like C
    // (cannot happen when advancing by whole TX dims from an aligned
    // start — TX dims equal block dims and AV1 blocks are size-aligned —
    // kept for C-faithfulness).
    if coord & (ts_dim - 1) != 0 {
        return (advance, None);
    }
    // Frame/plane boundary edges are never filtered.
    if coord == 0 {
        return (advance, None);
    }

    let prev_idx = match dir {
        EdgeDir::Vert => idx - (1 << ss),
        EdgeDir::Horz => idx - (geom.mi_cols << ss),
    };
    let (ptw, pth) = tx_dims(prev_idx);
    let pv_dim = if dir == EdgeDir::Vert { ptw } else { pth };

    // Uniform level: curr_level == pv_lvl == level (mode_ref_delta_enabled
    // = 0, no segments, no delta_lf — see doc comment).
    let curr_skipped = geom.skip_inter[idx];
    let pv_skip = geom.skip_inter[prev_idx];
    // Block (prediction-unit) edge: different covering blocks. The decoder
    // compares mi_grid pointers (libaom set_one_param_for_line_luma:699);
    // the older mask form tests the same thing for aligned partitions.
    let pu_edge = geom.block_id[prev_idx] != geom.block_id[idx];

    // "if the current and the previous blocks are skipped, deblock the
    // edge if the edge belongs to a PU's edge only." With delta_lf the
    // two sides can carry different levels (aom set_lpf_parameters:
    // `(curr_level || pv_lvl) && skip-gate`, filtered at the current
    // side's level unless it is 0).
    if (levels.0 != 0 || levels.1 != 0) && (!pv_skip || !curr_skipped || pu_edge) {
        let min_dim = ts_dim.min(pv_dim);
        // C: TX_4X4 >= min_ts -> 4; plane != 0 -> 6; TX_8X8 -> 8; else 14
        // (equivalently libaom tx_dim_to_filter_length {4,8,14,14,14}).
        let len = if min_dim == 4 {
            4
        } else if plane != 0 {
            6
        } else if min_dim == 8 {
            8
        } else {
            14
        };
        let level = if levels.0 != 0 { levels.0 } else { levels.1 };
        (advance, Some((len, level)))
    } else {
        (advance, None)
    }
}

/// Filter every deblocking edge of one plane, decoder-exactly.
///
/// Pass order: ALL vertical edges, then ALL horizontal edges. The decoder
/// (libaom loop_filter_rows, thread_common.c:467) interleaves per
/// 128px-tall stripe (vert stripe k -> horz stripe k -> vert stripe k+1
/// ...), which is equivalent: vertical filtering only touches its own
/// 4-row band, and horizontal filtering of an edge only writes/reads
/// within [edge-7, edge + below-TX-height), which never crosses the
/// stripe's bottom SB boundary (the filter length is capped by the
/// adjacent TX dims). Within a pass the orders coincide: vertical edges
/// left-to-right per row band, horizontal edges top-to-bottom per column
/// band, bands independent.
#[allow(clippy::too_many_arguments)]
fn filter_plane(
    buf: &mut [u8],
    stride: usize,
    plane_w: usize,
    plane_h: usize,
    plane: usize,
    ss: usize,
    level_vert: u8,
    level_horz: u8,
    geom: &DeblockGeom,
    sharpness: u8,
) {
    filter_plane_with_stop(
        buf,
        stride,
        plane_w,
        plane_h,
        plane,
        ss,
        level_vert,
        level_horz,
        geom,
        sharpness,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

#[allow(clippy::too_many_arguments)]
fn filter_plane_with_stop(
    buf: &mut [u8],
    stride: usize,
    plane_w: usize,
    plane_h: usize,
    plane: usize,
    ss: usize,
    level_vert: u8,
    level_horz: u8,
    geom: &DeblockGeom,
    sharpness: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<()> {
    let mi_cols_p = plane_w / 4;
    let mi_rows_p = plane_h / 4;

    // Vertical edges (svt_av1_filter_block_plane_vert / libaom
    // av1_filter_block_plane_vert, full-frame extent).
    for my in 0..mi_rows_p {
        if my > 0 && (my & 63) == 0 {
            crate::stop_check(stop)?;
        }
        let mut mx = 0;
        while mx < mi_cols_p {
            let levels_v = (level_vert, level_vert);
            let (adv, filter) =
                lpf_params(geom, EdgeDir::Vert, mx * 4, my * 4, plane, ss, levels_v);
            if let Some((len, level)) = filter {
                let tv = lf::lf_thresholds(level, sharpness);
                let off = (my * 4) * stride + mx * 4;
                match len {
                    4 => lf::lpf_vertical_4(buf, off, stride, tv),
                    6 => lf::lpf_vertical_6(buf, off, stride, tv),
                    8 => lf::lpf_vertical_8(buf, off, stride, tv),
                    _ => lf::lpf_vertical_14(buf, off, stride, tv),
                }
            }
            mx += adv;
        }
    }

    crate::stop_check(stop)?;

    // Horizontal edges.
    for mx in 0..mi_cols_p {
        if mx > 0 && (mx & 63) == 0 {
            crate::stop_check(stop)?;
        }
        let mut my = 0;
        while my < mi_rows_p {
            let levels_h = (level_horz, level_horz);
            let (adv, filter) =
                lpf_params(geom, EdgeDir::Horz, mx * 4, my * 4, plane, ss, levels_h);
            if let Some((len, level)) = filter {
                let th = lf::lf_thresholds(level, sharpness);
                let off = (my * 4) * stride + mx * 4;
                match len {
                    4 => lf::lpf_horizontal_4(buf, off, stride, th),
                    6 => lf::lpf_horizontal_6(buf, off, stride, th),
                    8 => lf::lpf_horizontal_8(buf, off, stride, th),
                    _ => lf::lpf_horizontal_14(buf, off, stride, th),
                }
            }
            my += adv;
        }
    }

    Ok(())
}

/// Highbd twin of [`filter_plane`] — identical edge walk (`lpf_params` is
/// pure geometry, bit-depth independent), dispatching to the
/// `svt_aom_highbd_lpf_*_c` kernel family with `bd`. C takes this arm
/// whenever `is_16bit_pipeline` is set (`svt_av1_loop_filter_block_plane_*`
/// -> the highbd vtable), which is exactly `encoder_bit_depth == 10` for
/// this port's envelope.
#[allow(clippy::too_many_arguments)]
fn filter_plane_hbd(
    buf: &mut [u16],
    stride: usize,
    plane_w: usize,
    plane_h: usize,
    plane: usize,
    ss: usize,
    level_vert: u8,
    level_horz: u8,
    geom: &DeblockGeom,
    sharpness: u8,
    bd: u8,
) {
    filter_plane_hbd_with_stop(
        buf,
        stride,
        plane_w,
        plane_h,
        plane,
        ss,
        level_vert,
        level_horz,
        geom,
        sharpness,
        bd,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

#[allow(clippy::too_many_arguments)]
fn filter_plane_hbd_with_stop(
    buf: &mut [u16],
    stride: usize,
    plane_w: usize,
    plane_h: usize,
    plane: usize,
    ss: usize,
    level_vert: u8,
    level_horz: u8,
    geom: &DeblockGeom,
    sharpness: u8,
    bd: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<()> {
    let mi_cols_p = plane_w / 4;
    let mi_rows_p = plane_h / 4;

    for my in 0..mi_rows_p {
        if my > 0 && (my & 63) == 0 {
            crate::stop_check(stop)?;
        }
        let mut mx = 0;
        while mx < mi_cols_p {
            let levels_v = (level_vert, level_vert);
            let (adv, filter) =
                lpf_params(geom, EdgeDir::Vert, mx * 4, my * 4, plane, ss, levels_v);
            if let Some((len, level)) = filter {
                let tv = lf::lf_thresholds(level, sharpness);
                let off = (my * 4) * stride + mx * 4;
                match len {
                    4 => svtav1_dsp::hbd::lpf_vertical_4_hbd(buf, off, stride, tv, bd),
                    6 => svtav1_dsp::hbd::lpf_vertical_6_hbd(buf, off, stride, tv, bd),
                    8 => svtav1_dsp::hbd::lpf_vertical_8_hbd(buf, off, stride, tv, bd),
                    _ => svtav1_dsp::hbd::lpf_vertical_14_hbd(buf, off, stride, tv, bd),
                }
            }
            mx += adv;
        }
    }

    crate::stop_check(stop)?;

    for mx in 0..mi_cols_p {
        if mx > 0 && (mx & 63) == 0 {
            crate::stop_check(stop)?;
        }
        let mut my = 0;
        while my < mi_rows_p {
            let levels_h = (level_horz, level_horz);
            let (adv, filter) =
                lpf_params(geom, EdgeDir::Horz, mx * 4, my * 4, plane, ss, levels_h);
            if let Some((len, level)) = filter {
                let th = lf::lf_thresholds(level, sharpness);
                let off = (my * 4) * stride + mx * 4;
                match len {
                    4 => svtav1_dsp::hbd::lpf_horizontal_4_hbd(buf, off, stride, th, bd),
                    6 => svtav1_dsp::hbd::lpf_horizontal_6_hbd(buf, off, stride, th, bd),
                    8 => svtav1_dsp::hbd::lpf_horizontal_8_hbd(buf, off, stride, th, bd),
                    _ => svtav1_dsp::hbd::lpf_horizontal_14_hbd(buf, off, stride, th, bd),
                }
            }
            my += adv;
        }
    }

    Ok(())
}

/// Apply the AV1 deblocking filter to a reconstructed frame with the
/// signaled `levels`, exactly as a conforming decoder will (spec 7.14;
/// libaom av1_loop_filter_frame). Must run on the OUTPUT copy of the
/// reconstruction only — intra prediction reads unfiltered pixels.
///
/// `u`/`v` are (w/2 x h/2) planes at stride w/2 when `chroma_420`; ignored
/// otherwise. `sharpness` must match the signaled loop_filter_sharpness.
#[allow(clippy::too_many_arguments)]
pub fn apply_deblock_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    lv: &LfLevels,
    sharpness: u8,
) {
    apply_deblock_frame_with_stop(
        y,
        u,
        v,
        width,
        height,
        chroma_420,
        geom,
        lv,
        sharpness,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

pub(crate) fn apply_deblock_frame_with_stop(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    lv: &LfLevels,
    sharpness: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<()> {
    crate::stop_check(stop)?;
    debug_assert_eq!(geom.mi_cols, width / 4);
    debug_assert_eq!(geom.mi_rows, height / 4);
    let l = lv.levels;
    // Plane gating exactly like svt_aom_loop_filter_sb / libaom
    // check_planes_to_loop_filter: both luma levels zero disables ALL
    // planes; chroma planes need their own level nonzero.
    if l[0] == 0 && l[1] == 0 {
        return Ok(());
    }
    crate::stop_check(stop)?;
    filter_plane_with_stop(
        y, width, width, height, 0, 0, l[0], l[1], geom, sharpness, stop,
    )?;
    if chroma_420 {
        let ss = chroma_shift(width, height, u);
        let (cw, ch) = (width >> ss, height >> ss);
        if l[2] != 0 {
            crate::stop_check(stop)?;
            filter_plane_with_stop(u, cw, cw, ch, 1, ss, l[2], l[2], geom, sharpness, stop)?;
        }
        if l[3] != 0 {
            crate::stop_check(stop)?;
            filter_plane_with_stop(v, cw, cw, ch, 2, ss, l[3], l[3], geom, sharpness, stop)?;
        }
    }

    Ok(())
}

/// Highbd twin of [`apply_deblock_frame`] — same plane gating, same edge
/// walk, the `svt_aom_highbd_lpf_*` kernels. Used at bd10 to produce the
/// POST-DEBLOCK 10-bit recon that the CDEF strength search reads (C's
/// `pcs->cdef_input_recon` at `is_16bit`, cdef_process.c:332). bd8 never
/// reaches this function.
#[allow(clippy::too_many_arguments)]
pub fn apply_deblock_frame_hbd(
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    lv: &LfLevels,
    sharpness: u8,
    bd: u8,
) {
    apply_deblock_frame_hbd_with_stop(
        y,
        u,
        v,
        width,
        height,
        chroma_420,
        geom,
        lv,
        sharpness,
        bd,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

pub(crate) fn apply_deblock_frame_hbd_with_stop(
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    lv: &LfLevels,
    sharpness: u8,
    bd: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<()> {
    crate::stop_check(stop)?;
    debug_assert_eq!(geom.mi_cols, width / 4);
    debug_assert_eq!(geom.mi_rows, height / 4);
    let l = lv.levels;
    if l[0] == 0 && l[1] == 0 {
        return Ok(());
    }
    crate::stop_check(stop)?;
    filter_plane_hbd_with_stop(
        y, width, width, height, 0, 0, l[0], l[1], geom, sharpness, bd, stop,
    )?;
    if chroma_420 {
        let ss = chroma_shift(width, height, u);
        let (cw, ch) = (width >> ss, height >> ss);
        if l[2] != 0 {
            crate::stop_check(stop)?;
            filter_plane_hbd_with_stop(
                u, cw, cw, ch, 1, ss, l[2], l[2], geom, sharpness, bd, stop,
            )?;
        }
        if l[3] != 0 {
            crate::stop_check(stop)?;
            filter_plane_hbd_with_stop(
                v, cw, cw, ch, 2, ss, l[3], l[3], geom, sharpness, bd, stop,
            )?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests;
