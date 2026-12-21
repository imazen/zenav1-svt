//! CDEF: frame-level strength/damping selection and (further down, once the
//! application port lands) the decoder-exact frame filter pass.
//!
//! Strength selection: C-exact port of the closed-form QP predictor
//! `svt_pick_cdef_from_qp` (Source/Lib/Codec/enc_cdef.c:849) specialized to
//! its intra branch (`frame_type == KEY_FRAME`), i.e. the C encoder's
//! `use_qp_strength` fast path (enc_cdef.c:1143), which signals
//! `cdef_bits = 0` with a single strength pair — NOT the C default preset
//! policy (the RDO `svt_av1_cdef_search`), which lands with decision parity.
//! Damping: `CDEF_DAMPING_FROM_QP` = `3 + (base_q_idx >> 6)`
//! (enc_cdef.c:923, also inlined at enc_cdef.c:1154/1256/1443).

use svtav1_dsp::quant_tables::AC_QLOOKUP_8;

/// Frame-level CDEF parameters as signaled in `cdef_params()` (spec 5.9.19)
/// with `cdef_bits = 0`: one packed 6-bit strength per plane type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CdefFrameParams {
    /// `cdef_damping`: 3..=6 (`cdef_damping_minus_3` is a 2-bit field).
    pub damping: u8,
    /// Packed luma strength: `pri * 4 + sec_signaled` (0..=63).
    pub y_strength: u8,
    /// Packed chroma strength (ignored / not signaled for monochrome).
    pub uv_strength: u8,
}

impl Default for CdefFrameParams {
    /// All-zero strengths with the minimum legal damping — the decoder's
    /// `do_cdef` gate (libaom decodeframe.c:5417) is then false and the
    /// CDEF pass is skipped entirely on both sides.
    fn default() -> Self {
        Self {
            damping: 3,
            y_strength: 0,
            uv_strength: 0,
        }
    }
}

impl CdefFrameParams {
    /// C's state when the CDEF PICK NEVER RAN for this frame.
    ///
    /// `frm_hdr->cdef_params.cdef_damping` is initialised to **0**
    /// (`resource_coordination_process.c:423`) and is assigned ONLY inside
    /// `finish_cdef_search` (`enc_cdef.c:923` / `:937` / `:1123`). When
    /// `pcs->ppcs->cdef_level == 0` that function is not called at all —
    /// `cdef_process.c:683-696` takes the `else` arm, which zeroes
    /// `cdef_bits` and both strengths and leaves `cdef_damping` alone.
    ///
    /// The writer then emits `cdef_damping - 3` as a 2-BIT literal
    /// (`entropy_coding.c:2349`), and `(uint8_t)0 - 3` promoted to `int` is
    /// `-3`, whose low two bits are **1**. So a frame C decided not to filter
    /// signals `cdef_damping_minus_3 = 1` — not 0, and not the qp-derived
    /// value. See `docs/SUSPECTED-C-BUGS.md`.
    ///
    /// MEASURED on `uniform 64x64 p6 frames=2` at three quantizers whose
    /// `base_q_idx >> 6` are 1, 2 and 3 (80 / 160 / 220): C writes **1** at
    /// all three, which is what rules out the qp derivation as the
    /// explanation.
    #[must_use]
    pub fn never_picked() -> Self {
        Self {
            damping: 0,
            y_strength: 0,
            uv_strength: 0,
        }
    }

    /// True when a conforming decoder will run the CDEF frame pass: libaom
    /// `do_cdef = cdef_bits || cdef_strengths[0] || cdef_uv_strengths[0]`
    /// (decodeframe.c:5417; we always signal cdef_bits = 0). Monochrome
    /// streams never signal uv_strength, so the decoder sees 0 there.
    pub fn any(&self, monochrome: bool) -> bool {
        self.y_strength != 0 || (!monochrome && self.uv_strength != 0)
    }

    /// The `[damping, y_strength, uv_strength]` triple the frame-header
    /// writer takes.
    pub fn signal(&self) -> [u8; 3] {
        [self.damping, self.y_strength, self.uv_strength]
    }
}

/// The full CDEF frame decision: `cdef_bits` + the `1 << bits` strength
/// pairs + the per-64x64-filter-block strength index (`mi_grid
/// cdef_strength`, consumed by the tile writer's per-SB `cdef_idx`
/// literal and by the frame application). `bits = 0` collapses to the
/// single-pair behavior every previously-tracked cell used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdefPick {
    pub damping: u8,
    pub bits: u8,
    /// `(y_strength, uv_strength)` packed pairs; len == `1 << bits`.
    pub strengths: alloc::vec::Vec<(u8, u8)>,
    /// Per-fb (64x64, raster over nhfb columns) strength index; 0 for
    /// all-skip fbs (never transmitted or applied).
    pub fb_idx: alloc::vec::Vec<u8>,
    pub nhfb: usize,
}

impl CdefPick {
    pub fn single(p: CdefFrameParams) -> Self {
        CdefPick {
            damping: p.damping,
            bits: 0,
            strengths: alloc::vec![(p.y_strength, p.uv_strength)],
            fb_idx: alloc::vec::Vec::new(),
            nhfb: 0,
        }
    }

    /// Decoder `do_cdef` gate (libaom decodeframe.c:5417):
    /// `cdef_bits || strengths[0].y || strengths[0].uv`.
    pub fn any(&self, monochrome: bool) -> bool {
        self.bits != 0 || self.strengths[0].0 != 0 || (!monochrome && self.strengths[0].1 != 0)
    }

    pub fn signal(&self) -> crate::entropy::obu::CdefSignal {
        crate::entropy::obu::CdefSignal {
            damping: self.damping,
            bits: self.bits,
            strengths: self.strengths.clone(),
        }
    }

    /// The strength pair a filter block applies (fb in 64x64 raster).
    pub fn fb_strengths(&self, fbr: usize, fbc: usize) -> (u8, u8) {
        if self.bits == 0 {
            return self.strengths[0];
        }
        self.strengths[self.fb_idx[fbr * self.nhfb + fbc] as usize]
    }
}

///
/// C-exact port of `svt_pick_cdef_from_qp` (enc_cdef.c:823) for a KEY frame
/// (`frame_type == KEY_FRAME`, so C's `is_intra` is true and the inter arm at
/// :845-852 is unreachable here), plus the `CDEF_DAMPING_FROM_QP` damping
/// derivation (enc_cdef.c:897).
///
/// `is_screen_content` selects between C's two reachable arms. C computes the
/// flag as `allintra ? ppcs->sc_class5 : ppcs->sc_class1` (enc_cdef.c:913-916)
/// — for this all-intra still encoder that is **`sc_class5`**, the same
/// frame-level derivation that gates palette/IBC (`sc_detect::ScDerivation`).
/// It is only consulted on the `use_qp_strength` fast path (enc_cdef.c:912),
/// i.e. `cdef_search_level == 10` = allintra M7+; screen detection is itself
/// force-disabled at M8+ (enc_handle.c:4641-4651), so at a default config the
/// screen arm is reachable at **preset M7 exactly**, extending to M8-M13 when
/// a tune forces `screen_content_mode = 3`.
///
/// `q = svt_aom_ac_quant_qtx(base_q_idx, 0, bd) >> (bd - 8)` is the AC step
/// normalized back to the 8-bit scale. The two arms differ in BOTH the fit
/// constants and the float semantics, and the port reproduces each exactly:
///
/// - intra arm (:853-861): `f`-suffixed literals, so C evaluates in **f32**,
///   then `roundf` = round-half-away-from-zero = `f32::round`.
/// - screen arm (:837-844): the literals carry **no** `f` suffix, so every
///   product and sum promotes to **f64**, and there is NO `roundf` — the
///   `(int32_t)` cast **truncates toward zero** (`as i32` in Rust does the
///   same, and the value is in range so `as` cannot saturate).
///
/// Both then clamp to the 4-/2-bit field ranges and pack
/// `f1 * CDEF_SEC_STRENGTHS + f2` (`CDEF_SEC_STRENGTHS = 4`,
/// definitions.h:1705).
///
/// Firing profile on the AC table (C-verified in tests +
/// tests/c_parity_cdef_pick.rs):
///
/// - intra: zero at very low qindex (<= ~50, CDEF hurts near-lossless), luma
///   pri kicks in around the qindex-60 knee (y = 4 at qindex 63/80), growing
///   to y = 9/17/43 at qindex 128/172/220 and saturating at 63 (pri 15 / sec
///   field 3) at qindex 255.
/// - screen: a NON-ZERO uv floor everywhere (uv = 1 already at qindex 0, from
///   the `+1.17022324` intercept truncating to 1), far gentler luma growth
///   (y = 1 from qindex ~14 to ~100, 25 at 200, 60 at 255) and a uv strength
///   that peaks at 13 and collapses back to 0 by qindex 255 as the negative
///   quadratic terms take over. MEASURED: the two arms disagree at 252/256
///   bd8 qindexes and 251/256 bd10 qindexes, so this flag is a real
///   frame-header byte divergence, not a rounding nicety.
///
/// C-exact port of `svt_pick_cdef_from_qp` (`enc_cdef.c:837-886`) across all
/// three arms (`is_screen_content`, `!is_intra` inter, `is_intra`), plus the
/// `CDEF_DAMPING_FROM_QP` damping derivation (`enc_cdef.c:909`).
///
/// `is_screen_content` is `allintra ? ppcs->sc_class5 : ppcs->sc_class1`
/// (`enc_cdef.c:930`, `enc_cdef.c:952`).
pub fn pick_cdef_params_from_qp(
    qindex: u8,
    bit_depth: u8,
    is_screen_content: bool,
    is_intra: bool,
) -> CdefFrameParams {
    // C `q = ac_quant_qtx(qindex, 0, bd) >> (bd - 8)` (enc_cdef.c:843-844) --
    // the per-bd AC step normalized back to the 8-bit scale, so the fit
    // constants below stay bit-depth-independent. bd8: AC_QLOOKUP_8 >> 0.
    let q_raw = match bit_depth {
        8 => AC_QLOOKUP_8[qindex as usize] as i32,
        10 => crate::bd10::AC_QLOOKUP_10[qindex as usize] as i32,
        12 => crate::bd10::ac_qlookup_12(qindex) as i32,
        _ => unreachable!("bit_depth must be 8, 10, or 12"),
    };
    let q_i = q_raw >> (bit_depth - 8);

    let (y_f1, y_f2, uv_f1, uv_f2) = if is_screen_content {
        // enc_cdef.c:851-858 (screen-content branch), verbatim constants.
        // NOTE the double-precision evaluation and the TRUNCATING cast --
        // C has no `roundf` on this arm, unlike the other two branches. The
        // expression order is C's: `k * q * q` (left-associated) then
        // `+ k2 * q` then `+ k3`.
        let q = q_i as f64;
        let y_f1 = (5.88217781e-06 * q * q + 6.10391455e-03 * q + 9.95043102e-02) as i32;
        let y_f2 = (-7.79934857e-06 * q * q + 6.58957830e-03 * q + 8.81045025e-01) as i32;
        let uv_f1 = (-6.79500136e-06 * q * q + 1.02695586e-02 * q + 1.36126802e-01) as i32;
        let uv_f2 = (-9.99613695e-08 * q * q - 1.79361339e-05 * q + 1.17022324e+0) as i32;
        (y_f1, y_f2, uv_f1, uv_f2)
    } else if !is_intra {
        // enc_cdef.c:859-866 (Inter branch), verbatim constants. `q * q * k`
        // order, f32 + `roundf`.
        let q = q_i as f32;
        let y_f1 = (q * q * -0.000_002_359_394_6_f32 + q * 0.006_861_518_6_f32 + 0.027_098_86_f32)
            .round() as i32;
        let y_f2 = (q * q * -0.000_000_576_297_34_f32 + q * 0.001_399_334_5_f32 + 0.038_310_67_f32)
            .round() as i32;
        let uv_f1 = (q * q * -0.000_000_709_506_9_f32 + q * 0.003_462_884_6_f32 + 0.008_870_99_f32)
            .round() as i32;
        let uv_f2 = (q * q * 0.000_000_238_740_85_f32 + q * 0.000_282_235_85_f32 + 0.055_763_07_f32)
            .round() as i32;
        (y_f1, y_f2, uv_f1, uv_f2)
    } else {
        // enc_cdef.c:867-875 (Intra branch), verbatim constants. Here C's
        // expression order is `q * q * k` (note: the multiplicand comes
        // LAST, unlike the screen arm) and the literals are `f`-suffixed,
        // so the whole fit is f32 + `roundf`.
        let q = q_i as f32;
        let y_f1 = (q * q * 0.000_003_373_197_4_f32 + q * 0.008_070_594_f32 + 0.018_763_4_f32)
            .round() as i32;
        let y_f2 = (q * q * 0.000_002_916_734_3_f32 + q * 0.002_779_862_4_f32 + 0.007_940_5_f32)
            .round() as i32;
        let uv_f1 = (q * q * -0.000_013_079_099_5_f32 + q * 0.012_892_405_f32 - 0.007_483_88_f32)
            .round() as i32;
        let uv_f2 = (q * q * 0.000_003_265_178_3_f32 + q * 0.000_355_201_83_f32 + 0.002_280_92_f32)
            .round() as i32;
        (y_f1, y_f2, uv_f1, uv_f2)
    };

    // "Clamp to AV1 limits" (enc_cdef.c:878-881).
    let y_f1 = y_f1.clamp(0, 15);
    let y_f2 = y_f2.clamp(0, 3);
    let uv_f1 = uv_f1.clamp(0, 15);
    let uv_f2 = uv_f2.clamp(0, 3);

    CdefFrameParams {
        damping: 3 + (qindex >> 6),
        y_strength: (y_f1 * 4 + y_f2) as u8,
        uv_strength: (uv_f1 * 4 + uv_f2) as u8,
    }
}

pub fn pick_cdef_params_key_frame(
    qindex: u8,
    bit_depth: u8,
    is_screen_content: bool,
) -> CdefFrameParams {
    pick_cdef_params_from_qp(qindex, bit_depth, is_screen_content, true)
}

/// Whether C's allintra path runs the CDEF RDO *search* (vs the
/// `use_qp_strength` fast path) at this preset.
///
/// C: `svt_aom_sig_deriv_multi_processes_allintra` cdef derivation
/// (enc_mode_config.c:3543-3600, `fast_decode == 0` branch — our configs):
/// MR -> level 1, M0 -> 2, M1..M3 -> 3, M4..M5 -> 5, M6 -> 7, M7+ ->
/// level 10 (OPT_CDEF_PRI_ONLY=1 && FIX_RTC_M13=1, EbDebugMacros.h:59/114).
/// `set_cdef_search_controls`: levels 1..=7 all set
/// `use_qp_strength = false` (search); level 10 sets it true
/// (enc_mode_config.c:1688-1692). So in the u8 preset domain: search for
/// presets 0..=6, qp fast path for 7+ (MR = -1 is unreachable).
/// [SVT_HDR_MODE] fork `--cdef-scaling` (1..15, default 15 = neutral):
/// finish_cdef_search's post-remap strength rescale (enc_cdef.c:1444) —
/// pri/sec split, the sec 3->4 pre-map (sec strengths live in {0,1,2,4}),
/// `(v * scaling + 7) / 15`, the sec 3->2 post-map, clamps to
/// CDEF_PRI_STRENGTHS-1 / CDEF_SEC_STRENGTHS-1. C applies this ONLY on
/// the RDO-search path (the qp fast path never reaches
/// finish_cdef_search), so callers scale only search outcomes.
pub fn scale_strengths(pick: &mut CdefPick, scaling: u8) {
    if scaling == 15 {
        return;
    }
    let sc = u32::from(scaling);
    let scale1 = |packed: u8| -> u8 {
        let mut pri = u32::from(packed) / 4;
        let mut sec = u32::from(packed) % 4;
        sec += u32::from(sec == 3); // {0,1,2,4} domain
        pri = (pri * sc + 7) / 15;
        sec = (sec * sc + 7) / 15;
        sec -= u32::from(sec == 3); // back to the 2-bit field domain
        pri = pri.min(15);
        sec = sec.min(3);
        (pri * 4 + sec) as u8
    };
    for (y, uv) in pick.strengths.iter_mut() {
        *y = scale1(*y);
        *uv = scale1(*uv);
    }
}

pub fn allintra_preset_uses_cdef_search(preset: i8) -> bool {
    preset <= 6
}

/// The C-exact `finish_cdef_search` outcome for a frame in which EVERY
/// 64x64 filter block is CDEF-skipped (`sb_count == 0`) at a search
/// preset — the still/allintra <=M6 case for all-skip content.
///
/// Trace of enc_cdef.c:1129-1449 with `use_qp_strength = false`,
/// `use_reference_cdef_fs = 0` (I_SLICE: case-7 sets it from
/// `is_not_highest_layer`, which is TRUE for a KEY/KF_UPDATE frame —
/// `frame_is_leaf` = LF_UPDATE only, enc_mode_config.h:192 — and
/// `update_cdef_filters_on_ref_info` only mutates non-I slices,
/// md_config_process.c:709-711) and `sb_count == 0`:
///
/// - `joint_strength_search_dual` with 0 filter blocks leaves
///   `best_lev0/1 = {0}` and returns tot_mse 0 (svt_search_one_dual's
///   accumulators stay zero; the argmin lands on (0,0),
///   enc_cdef.c:740-811).
/// - The nb_strength_bits loop then minimizes pure rate:
///   `total_bits = sb_count*i + (1<<i)*CDEF_STRENGTH_BITS*2` — strictly
///   increasing in i at sb_count 0, so `cdef_bits = 0` wins
///   (enc_cdef.c:1368-1388).
/// - The final strength remap `filter_map[best_lev] = pf_gi[0] = 0`
///   (enc_mode_config.c:16), so `cdef_y_strength[0] =
///   cdef_uv_strength[0] = 0`.
/// - `cdef_damping = 3 + (base_q_idx >> 6)` (enc_cdef.c:1446) — same
///   formula as the qp path.
///
/// The outcome is independent of lambda and zero_fs_cost_bias (both only
/// touch per-fb mse rows; there are none). This is the ONLY piece of the
/// RDO search ported so far: frames with any non-skip filter block at a
/// search preset still take the qp fast path and hence still diverge
/// from C's searched strengths (gap 2a, narrowed).
pub fn pick_cdef_params_all_skip_search(qindex: u8) -> CdefFrameParams {
    CdefFrameParams {
        damping: 3 + (qindex >> 6),
        y_strength: 0,
        uv_strength: 0,
    }
}

// ---------------------------------------------------------------------------
// Decoder-exact frame application
// ---------------------------------------------------------------------------

use crate::deblock::DeblockGeom;
use alloc::vec::Vec;
use svtav1_dsp::cdef as k;

/// Chroma subsampling shift for the supported 4:2:0/4:4:4 surfaces. CDEF
/// plane sizing derives it from the actual chroma canvas: 4:4:4 covers the
/// luma-aligned frame area, 4:2:0 a quarter of it.
fn chroma_shift<P>(width: usize, height: usize, chroma: &[P]) -> usize {
    if chroma.len() >= width * height { 0 } else { 1 }
}

/// Evidence counters from one CDEF frame pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CdefStats {
    /// Pixels covered by a filter invocation with nonzero effective
    /// strength (adjusted primary or secondary) — "CDEF did real work".
    pub filtered_px: u64,
    /// Subset of `filtered_px` whose value actually changed.
    pub changed_px: u64,
}

/// Apply the CDEF frame pass to the (already deblocked) output
/// reconstruction, exactly as a conforming decoder does — the authority is
/// libaom `av1_cdef_frame` (av1/common/cdef.c:467; what aomdec runs
/// single-threaded), with SVT's `svt_av1_cdef_frame` (cdef_process.c)
/// carrying the same structure. Specialized to our signaled configuration:
/// 8-bit, 64x64 superblocks (CDEF unit == SB, so the 128x128 sub-unit
/// indexing collapses), `cdef_bits = 0` (every unit uses strength set 0),
/// single tile, 8-aligned frame dims (see the alignment note below).
///
/// EQUIVALENCE TO THE C LINEBUFFER/COLBUF DISCIPLINE: `av1_cdef_frame`
/// assembles each fb's padded 16-bit source from (a) the deblocked frame
/// for the fb itself + not-yet-filtered right/bottom neighbors, (b)
/// `top_linebuf`/`bot_linebuf` (rows saved from the deblocked frame BEFORE
/// the rows above got CDEF-filtered), (c) `colbuf` (the left fb's right
/// edge saved pre-CDEF), and (d) CDEF_VERY_LARGE fills outside the frame.
/// In single-threaded raster order every one of those sources is the
/// post-deblock, PRE-CDEF value of the pixel — the machinery exists only to
/// avoid a full-frame copy (and for MT row sync). We keep an explicit
/// pre-CDEF snapshot instead, so the buffer build reduces to: in-frame ->
/// snapshot pixel, out-of-frame -> CDEF_VERY_LARGE. Region-by-region proof
/// against cdef_prepare_fb (all 13 copy/fill sites) in the port notes of
/// this commit; the recon-parity gate (encoder recon == aomdec, byte-exact,
/// 216 streams with CDEF firing) is the binary judge.
///
/// The per-64x64 skip rule: a unit whose 8x8s are all-skip gets no dlist
/// entries; a fully-skip unit also never had a cdef_idx transmitted
/// (`mbmi->cdef_strength == -1` early-out in libaom cdef_fb_col) — with
/// cdef_bits = 0 both conditions coincide with "dlist empty" (a strength is
/// transmitted iff some block has skip = 0 iff some 8x8 is non-skip).
///
/// Frame dims must be multiples of 8 (asserted): partial 64x64 fbs are
/// handled exactly like C (`nvb = min(16, mi_rows - 16*fbr)` mi units), and
/// 8-alignment guarantees no partial 8x8 blocks exist, sidestepping the
/// C mi-grid over-read semantics for 4px tails (which today's pipeline
/// cannot code anyway — the partition writer has no partial-SB syntax).
pub fn apply_cdef_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    params: &CdefPick,
) -> CdefStats {
    apply_cdef_frame_with_stop(
        y,
        u,
        v,
        width,
        height,
        chroma_420,
        geom,
        params,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

pub(crate) fn apply_cdef_frame_with_stop(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    params: &CdefPick,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<CdefStats> {
    crate::stop_check(stop)?;
    let mut stats = CdefStats::default();
    // Decoder's frame-level gate (libaom decodeframe.c:5417 do_cdef):
    // `cdef_bits || strengths[0]` — with bits > 0 the pass runs even when
    // set 0 is zero (other sets may filter).
    if !params.any(!chroma_420) {
        return Ok(stats);
    }
    assert!(
        width.is_multiple_of(8) && height.is_multiple_of(8),
        "8-aligned frames only"
    );

    let damping = params.damping as i32; // + coeff_shift (=0 at 8-bit)

    let nvfb = height.div_ceil(64);
    let nhfb = width.div_ceil(64);

    // Pre-CDEF (post-deblock) snapshot per plane — see the doc comment.
    let pre_y: Vec<u8> = y.to_vec();
    let (pre_u, pre_v): (Vec<u8>, Vec<u8>) = if chroma_420 {
        crate::stop_check(stop)?;
        let pu = u.to_vec();
        crate::stop_check(stop)?;
        let pv = v.to_vec();
        (pu, pv)
    } else {
        (Vec::new(), Vec::new())
    };

    let mut prep = CdefFbPrep::new();
    for fbr in 0..nvfb {
        crate::stop_check(stop)?;
        for fbc in 0..nhfb {
            if fbc > 0 && (fbc & 7) == 0 {
                crate::stop_check(stop)?;
            }
            if !prep.prepare_8(&pre_y, width, height, geom, fbr, fbc) {
                continue;
            }
            let (fb_y, fb_uv) = params.fb_strengths(fbr, fbc);
            prep.apply_8_inner(
                &pre_y,
                &pre_u,
                &pre_v,
                y,
                u,
                v,
                width,
                height,
                chroma_420,
                damping,
                fb_y,
                fb_uv,
                false,
                Some(&mut stats),
            );
        }
    }
    Ok(stats)
}

/// Reusable per-64x64 filter-block CDEF preparation state (`dlist`, padded
/// luma `src_y`, directions `dir`, and variances `var`).
///
/// Preparing once per filter block lets callers (both full-frame CDEF apply
/// and Tier 3 perceptual CDEF strength search) test multiple `(fb_y, fb_uv)`
/// candidates without reallocating working buffers or recomputing direction
/// search.
pub struct CdefFbPrep {
    src_y: Vec<u16>,
    src_uv: Vec<u16>,
    dlist: Vec<(usize, usize)>,
    dir: [[i32; 8]; 8],
    var: [[i32; 8]; 8],
    fbr: usize,
    fbc: usize,
    vsize: usize,
    hsize: usize,
}

impl Default for CdefFbPrep {
    fn default() -> Self {
        Self::new()
    }
}

impl CdefFbPrep {
    /// Allocate reusable CDEF block scratch once for a frame.
    pub fn new() -> Self {
        Self {
            src_y: alloc::vec![0u16; k::CDEF_INBUF_SIZE],
            src_uv: alloc::vec![0u16; k::CDEF_INBUF_SIZE],
            dlist: Vec::with_capacity(64),
            dir: [[0i32; 8]; 8],
            var: [[0i32; 8]; 8],
            fbr: 0,
            fbc: 0,
            vsize: 0,
            hsize: 0,
        }
    }

    fn prepare_common<P: Copy + Into<u16>>(
        &mut self,
        pre_y: &[P],
        width: usize,
        height: usize,
        geom: &DeblockGeom,
        coeff_shift: i32,
        fbr: usize,
        fbc: usize,
    ) -> bool {
        let vsize = 64.min(height.saturating_sub(fbr * 64));
        let hsize = 64.min(width.saturating_sub(fbc * 64));
        if vsize == 0 || hsize == 0 {
            return false;
        }
        self.dlist.clear();
        for by in 0..vsize / 8 {
            for bx in 0..hsize / 8 {
                if !geom.is_8x8_all_skip(fbr * 16 + by * 2, fbc * 16 + bx * 2) {
                    self.dlist.push((by, bx));
                }
            }
        }
        if self.dlist.is_empty() {
            return false;
        }
        self.fbr = fbr;
        self.fbc = fbc;
        self.vsize = vsize;
        self.hsize = hsize;

        build_src(
            &mut self.src_y,
            pre_y,
            width,
            height,
            fbr * 64,
            fbc * 64,
            vsize,
            hsize,
        );
        let base = k::CDEF_VBORDER * k::CDEF_BSTRIDE + k::CDEF_HBORDER;
        for &(by, bx) in &self.dlist {
            let (d, vr) = k::cdef_find_dir(
                &self.src_y[base + by * 8 * k::CDEF_BSTRIDE + bx * 8..],
                k::CDEF_BSTRIDE,
                coeff_shift,
            );
            self.dir[by][bx] = d as i32;
            self.var[by][bx] = vr;
        }
        true
    }

    /// Prepare an 8-bit 64x64 filter block `(fbr, fbc)` from immutable pre-CDEF
    /// luma. Returns `false` when the block is all-skip (CDEF is a no-op).
    pub fn prepare_8(
        &mut self,
        pre_y: &[u8],
        width: usize,
        height: usize,
        geom: &DeblockGeom,
        fbr: usize,
        fbc: usize,
    ) -> bool {
        self.prepare_common(pre_y, width, height, geom, 0, fbr, fbc)
    }

    /// Prepare a 10/12-bit 64x64 filter block `(fbr, fbc)` from immutable
    /// pre-CDEF luma. Returns `false` when the block is all-skip.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_hbd(
        &mut self,
        pre_y: &[u16],
        width: usize,
        height: usize,
        geom: &DeblockGeom,
        bit_depth: u8,
        fbr: usize,
        fbc: usize,
    ) -> bool {
        self.prepare_common(pre_y, width, height, geom, (bit_depth - 8) as i32, fbr, fbc)
    }

    /// Apply candidate 8-bit CDEF strengths `(fb_y, fb_uv)` to the prepared
    /// 64x64 block, first restoring the block's pre-CDEF samples in `(y, u, v)`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_8(
        &mut self,
        pre_y: &[u8],
        pre_u: &[u8],
        pre_v: &[u8],
        y: &mut [u8],
        u: &mut [u8],
        v: &mut [u8],
        width: usize,
        height: usize,
        filter_chroma: bool,
        damping: u8,
        fb_y: u8,
        fb_uv: u8,
    ) {
        self.apply_8_inner(
            pre_y,
            pre_u,
            pre_v,
            y,
            u,
            v,
            width,
            height,
            filter_chroma,
            damping as i32,
            fb_y,
            fb_uv,
            true,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_8_inner(
        &mut self,
        pre_y: &[u8],
        pre_u: &[u8],
        pre_v: &[u8],
        y: &mut [u8],
        u: &mut [u8],
        v: &mut [u8],
        width: usize,
        height: usize,
        filter_chroma: bool,
        damping: i32,
        fb_y: u8,
        fb_uv: u8,
        restore_from_pre: bool,
        mut stats: Option<&mut CdefStats>,
    ) {
        let (fbr, fbc, vsize, hsize) = (self.fbr, self.fbc, self.vsize, self.hsize);
        if restore_from_pre {
            restore_fb_planes(
                pre_y,
                pre_u,
                pre_v,
                y,
                u,
                v,
                width,
                height,
                filter_chroma,
                fbr,
                fbc,
                vsize,
                hsize,
            );
        }

        let lvl_y = (fb_y / 4) as i32;
        let mut sec_y = (fb_y % 4) as i32;
        sec_y += i32::from(sec_y == 3);
        let (lvl_uv, sec_uv) = if filter_chroma {
            let l = (fb_uv / 4) as i32;
            let mut s = (fb_uv % 4) as i32;
            s += i32::from(s == 3);
            (l, s)
        } else {
            (0, 0)
        };
        let zero_y = lvl_y == 0 && sec_y == 0;
        let zero_uv = lvl_uv == 0 && sec_uv == 0;

        let base = k::CDEF_VBORDER * k::CDEF_BSTRIDE + k::CDEF_HBORDER;
        if !zero_y {
            for &(by, bx) in &self.dlist {
                let t = k::adjust_strength(lvl_y, self.var[by][bx]);
                if t == 0 && sec_y == 0 {
                    continue;
                }
                let px = fbc * 64 + bx * 8;
                let py = fbr * 64 + by * 8;
                let doff = py * width + px;
                let ioff = base + by * 8 * k::CDEF_BSTRIDE + bx * 8;
                let d = if lvl_y != 0 { self.dir[by][bx] } else { 0 };
                if let Some(st) = stats.as_deref_mut() {
                    filter_and_count(
                        y,
                        doff,
                        width,
                        &self.src_y,
                        ioff,
                        t,
                        sec_y,
                        d,
                        damping,
                        k::BLOCK_8X8,
                        st,
                    );
                } else {
                    k::cdef_filter_block(
                        y,
                        doff,
                        width,
                        &self.src_y,
                        ioff,
                        t,
                        sec_y,
                        d,
                        damping,
                        damping,
                        k::BLOCK_8X8,
                        0,
                        1,
                    );
                }
            }
        }

        if filter_chroma && !zero_uv {
            let ss = chroma_shift(width, height, u);
            let (cw, ch) = (width >> ss, height >> ss);
            let (fbstep, bstep) = (64usize >> ss, 8usize >> ss);
            let bsize = if ss == 0 { k::BLOCK_8X8 } else { k::BLOCK_4X4 };
            for (pre_c, buf) in [(pre_u, &mut *u), (pre_v, &mut *v)] {
                build_src(
                    &mut self.src_uv,
                    pre_c,
                    cw,
                    ch,
                    fbr * fbstep,
                    fbc * fbstep,
                    vsize >> ss,
                    hsize >> ss,
                );
                for &(by, bx) in &self.dlist {
                    let px = fbc * fbstep + bx * bstep;
                    let py = fbr * fbstep + by * bstep;
                    let doff = py * cw + px;
                    let ioff = base + by * bstep * k::CDEF_BSTRIDE + bx * bstep;
                    let d = if lvl_uv != 0 { self.dir[by][bx] } else { 0 };
                    if let Some(st) = stats.as_deref_mut() {
                        filter_and_count(
                            buf,
                            doff,
                            cw,
                            &self.src_uv,
                            ioff,
                            lvl_uv,
                            sec_uv,
                            d,
                            damping - 1,
                            bsize,
                            st,
                        );
                    } else {
                        k::cdef_filter_block(
                            buf,
                            doff,
                            cw,
                            &self.src_uv,
                            ioff,
                            lvl_uv,
                            sec_uv,
                            d,
                            damping - 1,
                            damping - 1,
                            bsize,
                            0,
                            1,
                        );
                    }
                }
            }
        }
    }

    /// Apply candidate 10/12-bit CDEF strengths `(fb_y, fb_uv)` to the prepared
    /// 64x64 block, first restoring the block's pre-CDEF samples in `(y, u, v)`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_hbd(
        &mut self,
        pre_y: &[u16],
        pre_u: &[u16],
        pre_v: &[u16],
        y: &mut [u16],
        u: &mut [u16],
        v: &mut [u16],
        width: usize,
        height: usize,
        filter_chroma: bool,
        damping: u8,
        bit_depth: u8,
        fb_y: u8,
        fb_uv: u8,
    ) {
        let coeff_shift = (bit_depth - 8) as i32;
        self.apply_hbd_inner(
            pre_y,
            pre_u,
            pre_v,
            y,
            u,
            v,
            width,
            height,
            filter_chroma,
            damping as i32 + coeff_shift,
            coeff_shift,
            fb_y,
            fb_uv,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hbd_inner(
        &mut self,
        pre_y: &[u16],
        pre_u: &[u16],
        pre_v: &[u16],
        y: &mut [u16],
        u: &mut [u16],
        v: &mut [u16],
        width: usize,
        height: usize,
        filter_chroma: bool,
        damping: i32,
        coeff_shift: i32,
        fb_y: u8,
        fb_uv: u8,
        restore_from_pre: bool,
    ) {
        let (fbr, fbc, vsize, hsize) = (self.fbr, self.fbc, self.vsize, self.hsize);
        if restore_from_pre {
            restore_fb_planes(
                pre_y,
                pre_u,
                pre_v,
                y,
                u,
                v,
                width,
                height,
                filter_chroma,
                fbr,
                fbc,
                vsize,
                hsize,
            );
        }

        let lvl_y = ((fb_y / 4) as i32) << coeff_shift;
        let sec_y = {
            let mut s = (fb_y % 4) as i32;
            s += i32::from(s == 3);
            s << coeff_shift
        };
        let (lvl_uv, sec_uv) = if filter_chroma {
            let l = ((fb_uv / 4) as i32) << coeff_shift;
            let mut s = (fb_uv % 4) as i32;
            s += i32::from(s == 3);
            (l, s << coeff_shift)
        } else {
            (0, 0)
        };
        let zero_y = lvl_y == 0 && sec_y == 0;
        let zero_uv = lvl_uv == 0 && sec_uv == 0;

        let base = k::CDEF_VBORDER * k::CDEF_BSTRIDE + k::CDEF_HBORDER;
        if !zero_y {
            for &(by, bx) in &self.dlist {
                let t = k::adjust_strength(lvl_y, self.var[by][bx]);
                if t == 0 && sec_y == 0 {
                    continue;
                }
                let px = fbc * 64 + bx * 8;
                let py = fbr * 64 + by * 8;
                svtav1_dsp::hbd::cdef_filter_block_hbd(
                    y,
                    py * width + px,
                    width,
                    &self.src_y,
                    base + by * 8 * k::CDEF_BSTRIDE + bx * 8,
                    t,
                    sec_y,
                    if lvl_y != 0 { self.dir[by][bx] } else { 0 },
                    damping,
                    damping,
                    k::BLOCK_8X8,
                    coeff_shift,
                    1,
                );
            }
        }

        if filter_chroma && !zero_uv {
            let ss = chroma_shift(width, height, u);
            let (cw, ch) = (width >> ss, height >> ss);
            let (fbstep, bstep) = (64usize >> ss, 8usize >> ss);
            let bsize = if ss == 0 { k::BLOCK_8X8 } else { k::BLOCK_4X4 };
            for (pre_c, buf) in [(pre_u, &mut *u), (pre_v, &mut *v)] {
                build_src(
                    &mut self.src_uv,
                    pre_c,
                    cw,
                    ch,
                    fbr * fbstep,
                    fbc * fbstep,
                    vsize >> ss,
                    hsize >> ss,
                );
                for &(by, bx) in &self.dlist {
                    let px = fbc * fbstep + bx * bstep;
                    let py = fbr * fbstep + by * bstep;
                    svtav1_dsp::hbd::cdef_filter_block_hbd(
                        buf,
                        py * cw + px,
                        cw,
                        &self.src_uv,
                        base + by * bstep * k::CDEF_BSTRIDE + bx * bstep,
                        lvl_uv,
                        sec_uv,
                        if lvl_uv != 0 { self.dir[by][bx] } else { 0 },
                        damping - 1,
                        damping - 1,
                        bsize,
                        coeff_shift,
                        1,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_fb_planes<P: Copy>(
    pre_y: &[P],
    pre_u: &[P],
    pre_v: &[P],
    y: &mut [P],
    u: &mut [P],
    v: &mut [P],
    width: usize,
    height: usize,
    filter_chroma: bool,
    fbr: usize,
    fbc: usize,
    vsize: usize,
    hsize: usize,
) {
    for row in 0..vsize {
        let off = (fbr * 64 + row) * width + fbc * 64;
        y[off..off + hsize].copy_from_slice(&pre_y[off..off + hsize]);
    }
    if filter_chroma {
        let ss = chroma_shift(width, height, u);
        let cw = width >> ss;
        let fbstep = 64usize >> ss;
        let ch_rows = vsize >> ss;
        let ch_cols = hsize >> ss;
        for row in 0..ch_rows {
            let off = (fbr * fbstep + row) * cw + fbc * fbstep;
            u[off..off + ch_cols].copy_from_slice(&pre_u[off..off + ch_cols]);
            v[off..off + ch_cols].copy_from_slice(&pre_v[off..off + ch_cols]);
        }
    }
}

/// Build one plane's padded fb source: `src[r][c]` = snapshot pixel when
/// (plane_y0 + r - VBORDER, plane_x0 + c - HBORDER) is inside the plane,
/// else CDEF_VERY_LARGE — exactly what cdef_prepare_fb assembles for a
/// 64-aligned frame (see apply_cdef_frame docs).
///
/// Generic over the plane's pixel type: the CDEF working buffer is u16 in
/// BOTH pipelines (C's `in`/`inbuf` is `uint16_t` regardless of bit depth —
/// cdef_process.c:315), so the 8-bit arm widens on read and the 10-bit arm
/// copies. This mirrors C's single `svt_aom_copy_sb8_16(.., is_16bit)`.
fn build_src<P: Copy + Into<u16>>(
    src: &mut [u16],
    pre: &[P],
    plane_w: usize,
    plane_h: usize,
    y0: usize,
    x0: usize,
    vsize: usize,
    hsize: usize,
) {
    for r in 0..(vsize + 2 * k::CDEF_VBORDER) {
        let gy = y0 as isize + r as isize - k::CDEF_VBORDER as isize;
        let row = &mut src[r * k::CDEF_BSTRIDE..r * k::CDEF_BSTRIDE + hsize + 2 * k::CDEF_HBORDER];
        if gy < 0 || gy >= plane_h as isize {
            row.fill(k::CDEF_VERY_LARGE);
            continue;
        }
        let gy = gy as usize;
        // Per-row interior span: the columns whose `gx` lands in the plane.
        // Edges get VERY_LARGE; the middle is one widen-copy LLVM vectorizes.
        let rowlen = hsize + 2 * k::CDEF_HBORDER;
        let c0 = k::CDEF_HBORDER.saturating_sub(x0).min(rowlen);
        let c1 = (k::CDEF_HBORDER + plane_w)
            .saturating_sub(x0)
            .min(rowlen)
            .max(c0);
        row[..c0].fill(k::CDEF_VERY_LARGE);
        let gx0 = x0 + c0 - k::CDEF_HBORDER;
        for (out, &p) in row[c0..c1].iter_mut().zip(&pre[gy * plane_w + gx0..]) {
            *out = p.into();
        }
        row[c1..].fill(k::CDEF_VERY_LARGE);
    }
}

/// Highbd twin of [`apply_cdef_frame`] — the same decoder-exact frame pass on
/// the 10-bit planes, with `coeff_shift = bit_depth - 8` threaded exactly as
/// in [`cdef_search_still_hbd`] (strengths shifted left, damping raised,
/// `cdef_find_dir` and the block kernel both given the shift).
///
/// This does NOT produce output pixels — the u8 chain still does that. It
/// exists so the bd10 Wiener LR search reads a genuinely POST-CDEF 10-bit
/// recon, which is C's pipeline order (rest_process runs after cdef_process,
/// reading the same 16-bit recon picture CDEF just filtered in place).
#[allow(clippy::too_many_arguments)]
pub fn apply_cdef_frame_hbd(
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    params: &CdefPick,
    bit_depth: u8,
) {
    apply_cdef_frame_hbd_with_stop(
        y,
        u,
        v,
        width,
        height,
        chroma_420,
        geom,
        params,
        bit_depth,
        &enough::Unstoppable,
    )
    .expect("Unstoppable cannot cancel")
}

pub(crate) fn apply_cdef_frame_hbd_with_stop(
    y: &mut [u16],
    u: &mut [u16],
    v: &mut [u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    params: &CdefPick,
    bit_depth: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<()> {
    crate::stop_check(stop)?;
    if !params.any(!chroma_420) {
        return Ok(());
    }
    assert!(
        width.is_multiple_of(8) && height.is_multiple_of(8),
        "8-aligned frames only"
    );
    assert!(
        matches!(bit_depth, 10 | 12),
        "apply_cdef_frame_hbd_with_stop requires bit_depth 10 or 12"
    );
    let coeff_shift = (bit_depth - 8) as i32;
    let damping = params.damping as i32 + coeff_shift;

    let nvfb = height.div_ceil(64);
    let nhfb = width.div_ceil(64);

    let pre_y: Vec<u16> = y.to_vec();
    let (pre_u, pre_v): (Vec<u16>, Vec<u16>) = if chroma_420 {
        crate::stop_check(stop)?;
        let pu = u.to_vec();
        crate::stop_check(stop)?;
        let pv = v.to_vec();
        (pu, pv)
    } else {
        (Vec::new(), Vec::new())
    };

    let mut prep = CdefFbPrep::new();
    for fbr in 0..nvfb {
        crate::stop_check(stop)?;
        for fbc in 0..nhfb {
            if fbc > 0 && (fbc & 7) == 0 {
                crate::stop_check(stop)?;
            }
            if !prep.prepare_hbd(&pre_y, width, height, geom, bit_depth, fbr, fbc) {
                continue;
            }
            let (fb_y, fb_uv) = params.fb_strengths(fbr, fbc);
            prep.apply_hbd_inner(
                &pre_y,
                &pre_u,
                &pre_v,
                y,
                u,
                v,
                width,
                height,
                chroma_420,
                damping,
                coeff_shift,
                fb_y,
                fb_uv,
                false,
            );
        }
    }

    Ok(())
}

/// Run the C-exact block kernel into `buf` and account evidence counters.
#[allow(clippy::too_many_arguments)]
fn filter_and_count(
    buf: &mut [u8],
    doff: usize,
    dstride: usize,
    src: &[u16],
    ioff: usize,
    pri: i32,
    sec: i32,
    dir: i32,
    damping: i32,
    bsize: i32,
    stats: &mut CdefStats,
) {
    let dim = if bsize == k::BLOCK_8X8 { 8 } else { 4 };
    let mut before = [0u8; 64];
    for r in 0..dim {
        before[r * dim..r * dim + dim]
            .copy_from_slice(&buf[doff + r * dstride..doff + r * dstride + dim]);
    }
    k::cdef_filter_block(
        buf, doff, dstride, src, ioff, pri, sec, dir, damping, damping, bsize, 0, 1,
    );
    stats.filtered_px += (dim * dim) as u64;
    for r in 0..dim {
        for c in 0..dim {
            if buf[doff + r * dstride + c] != before[r * dim + c] {
                stats.changed_px += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CDEF RDO strength search (svt_av1_cdef_search + finish_cdef_search)
// ---------------------------------------------------------------------------

/// Outcome of the live-block CDEF search.
pub enum CdefSearchPick {
    /// Every 64x64 filter block is all-skip (`sb_count == 0`): the caller
    /// takes `pick_cdef_params_all_skip_search` (already C-exact).
    AllSkip,
    /// The RD pick: `cdef_bits` strength sets + the per-fb indices
    /// (finish_cdef_search, enc_cdef.c:1369-1435).
    Picked {
        pick: CdefPick,
        /// C `pcs->cdef_dist_dev` (`enc_cdef.c:1057`): the per-mille RD-cost
        /// improvement the search measured, BEFORE the all-zero-strengths
        /// override to 0 (`cdef_process.c:699-702`) — the caller applies
        /// that once the final pick is known.
        dist_dev: i32,
    },
}

/// Chroma second-pass rows carry the `default_mse_uv * 64` sentinel
/// (`default_second_pass_fs_uv = -1`, cdef_process.c:494/569).
const DEFAULT_MSE_UV: u64 = 1_040_400; // enc_cdef.c / cdef_process.c:240

/// One preset's CDEF search candidate set — the projection of C's
/// `CdefSearchControls` (`set_cdef_search_controls`, enc_mode_config.c:891)
/// that the RD search reads. Built by [`cdef_search_cfg_from_ctrls`].
pub struct CdefSearchCfg {
    /// Candidate strengths in C slot order: `default_first_pass_fs[..n]`
    /// then `default_second_pass_fs[..m]` (gi domain: pri*4 + sec-code).
    pub fs: Vec<i32>,
    /// Number of first-pass entries, before the second-pass slots.
    pub first_pass_num: usize,
    /// C's per-slot UV mask: `default_*_pass_fs_uv != -1`.
    /// Research mode searches chroma in both passes. Strengths still come
    /// from `fs`, as in C; the UV arrays are masks, not alternate strengths.
    pub chroma_search: Vec<bool>,
    /// `subsampling_factor` (row subsampling for the mse; per-plane caps
    /// applied at use: BLOCK_8X8 -> min(.,4), BLOCK_4X4 -> min(.,1),
    /// cdef_process.c:467-486).
    pub subsampling: usize,
    /// C `cdef_recon_ctrls.zero_fs_cost_bias` (`set_cdef_recon_controls`,
    /// enc_mode_config.c:1200), applied by `finish_cdef_search`
    /// (enc_cdef.c:986-1027) as an `x/64` scale-down of the ZERO-strength
    /// candidate's mse — a deliberate bias toward switching CDEF off, since
    /// "off" also saves the cost of applying it. 0 = no scaling.
    ///
    /// **A frame-level ARM ladder, not a constant.** `cdef_recon_level` is
    /// `enc_mode <= M7 ? 0 : 1` on the allintra arm (`:2432`) and
    /// `<= M8 ? 0 : <= M10 ? 1 : 2` on the video arm (`:2102`), both at
    /// `fast_decode == 0`. The other two fields the controls carry
    /// (`zero_filter_strength_lvl`, `prev_cdef_dist_th`) are read only by
    /// `me_based_cdef_skip`, which returns false immediately on an I_SLICE
    /// (md_config_process.c:781) — inert on every frame this port encodes.
    pub zero_fs_cost_bias: u16,
}

/// The candidate set a `CdefSearchControls` (C `set_cdef_search_controls`,
/// enc_mode_config.c:891) presents to the RD search, in C's slot order:
/// `default_first_pass_fs[..first_pass_fs_num]` then
/// `default_second_pass_fs[..default_second_pass_fs_num]`.
///
/// The controls also carry `use_reference_cdef_fs`, `search_best_ref_fs`,
/// `skip_th` and `uv_from_y`. Every one of them is INERT on a key frame at
/// every level a key frame can reach: levels 1..=6 leave `use_reference_cdef_fs`
/// 0 and set `search_best_ref_fs` from `!is_not_highest_layer` (false for a
/// KEY frame), level 7 sets both from the KEY-frame-true `is_base` /
/// `is_not_highest_layer` and so also lands on 0, and `skip_th` is
/// `is_base ? 0 : 80`. `uv_from_y` is set only by levels 8/9, which are
/// exclusive to the RTC arm. So this projection is lossless HERE and will need
/// widening when the inter arms land — not silently, because those fields are
/// asserted inert by `key_frame_ref_fields_are_inert`.
#[must_use]
pub fn cdef_search_cfg_from_ctrls(
    ctrls: &crate::port_enc_mode_config::cdef_search::CdefSearchControls,
    zero_fs_cost_bias: u16,
) -> CdefSearchCfg {
    let first_pass_num = ctrls.first_pass_fs_num as usize;
    let mut fs: Vec<i32> = ctrls.default_first_pass_fs[..first_pass_num]
        .iter()
        .map(|&v| i32::from(v))
        .collect();
    fs.extend(
        ctrls.default_second_pass_fs[..ctrls.default_second_pass_fs_num as usize]
            .iter()
            .map(|&v| i32::from(v)),
    );
    let chroma_search = ctrls.default_first_pass_fs_uv[..first_pass_num]
        .iter()
        .chain(ctrls.default_second_pass_fs_uv[..ctrls.default_second_pass_fs_num as usize].iter())
        .map(|&v| v != -1)
        .collect();
    CdefSearchCfg {
        fs,
        first_pass_num,
        chroma_search,
        subsampling: ctrls.subsampling_factor as usize,
        zero_fs_cost_bias,
    }
}

/// C `RDCOST` (identical macro to rd_cost.h).
#[inline]
fn rdc(lambda: u64, rate: u64, dist: u64) -> u64 {
    ((rate * lambda + 256) >> 9) + (dist << 7)
}

/// One filter block's mse rows: `[0]` = luma, `[1]` = joint U+V, indexed
/// by candidate slot (0..n_cand).
type MseRow = [Vec<u64>; 2];

/// `svt_search_one_dual_c` (enc_cdef.c:740), `start_gi = 0`,
/// `end_gi = n_cand` (`total_strengths`).
fn search_one_dual(
    lev0: &mut [i32; 16],
    lev1: &mut [i32; 16],
    nb_strengths: usize,
    mse: &[MseRow],
    n_cand: usize,
) -> u64 {
    let mut tot_mse = alloc::vec![0u64; n_cand * n_cand];
    for row in mse {
        let mut best_mse = 1u64 << 63;
        for gi in 0..nb_strengths {
            let curr = row[0][lev0[gi] as usize] + row[1][lev1[gi] as usize];
            if curr < best_mse {
                best_mse = curr;
            }
        }
        for j in 0..n_cand {
            for kk in 0..n_cand {
                let curr = row[0][j] + row[1][kk];
                tot_mse[j * n_cand + kk] += curr.min(best_mse);
            }
        }
    }
    let mut best_tot = 1u64 << 63;
    let (mut best_id0, mut best_id1) = (0usize, 0usize);
    for j in 0..n_cand {
        for kk in 0..n_cand {
            let t = tot_mse[j * n_cand + kk];
            if t < best_tot {
                best_tot = t;
                best_id0 = j;
                best_id1 = kk;
            }
        }
    }
    lev0[nb_strengths] = best_id0 as i32;
    lev1[nb_strengths] = best_id1 as i32;
    best_tot
}

/// `joint_strength_search_dual` (enc_cdef.c:813): greedy + 4*nb rotation
/// refinement.
fn joint_strength_search_dual(
    best_lev0: &mut [i32; 16],
    best_lev1: &mut [i32; 16],
    nb_strengths: usize,
    mse: &[MseRow],
    n_cand: usize,
) -> u64 {
    let mut best_tot = 1u64 << 63;
    for i in 0..nb_strengths {
        best_tot = search_one_dual(best_lev0, best_lev1, i, mse, n_cand);
    }
    for _ in 0..4 * nb_strengths {
        for j in 0..nb_strengths - 1 {
            best_lev0[j] = best_lev0[j + 1];
            best_lev1[j] = best_lev1[j + 1];
        }
        best_tot = search_one_dual(best_lev0, best_lev1, nb_strengths - 1, mse, n_cand);
    }
    best_tot
}

/// C `finish_cdef_search`'s zero-strength cost bias (enc_cdef.c:986-1027):
/// scale the ZERO-filter-strength slot's mse down by `factor/64`, per filter
/// block and per plane, before the joint RD search. "Off" is cheaper than any
/// non-zero strength because the encoder then skips applying CDEF at all, and
/// this is how C prices that.
///
/// The 8-bit arm (the only one a `u8` mse row can be) nudges the factor UP for
/// a noisy block: `+2` above 25000, `+1` above 10000, capped at 64. The 16-bit
/// arm has a different, wider ladder; when a bd10 search needs it, port it
/// beside this rather than folding the two.
///
/// `bias == 0` (`cdef_recon_level` 0 — allintra <= M7, video <= M8) is C's
/// `if (cdef_recon_ctrls->zero_fs_cost_bias)` guard: no scaling at all.
///
/// **NOT called from [`cdef_search_still_hbd`], and that is a recorded gap,
/// not an oversight.** C selects its ladder on
/// `scs->static_config.encoder_bit_depth > EB_EIGHT_BIT`, so a bd10 encode
/// takes the 16-bit arm — different thresholds (5000 / 10000 / 25000) and a
/// factor that moves DOWN (`factor - 10` / `- 5`) as well as up. Wiring the
/// 8-bit ladder there would be a guess; bd10 keeps the unscaled mse it has
/// always used until the 16-bit arm is ported with its own evidence.
fn apply_zero_fs_cost_bias(mse: &mut [MseRow], bias: u16) {
    if bias == 0 {
        return;
    }
    for row in mse.iter_mut() {
        for plane in 0..2 {
            let m = row[plane][0];
            let factor = if m > 25000 {
                u64::from(bias.saturating_add(2)).min(64)
            } else if m > 10000 {
                u64::from(bias.saturating_add(1)).min(64)
            } else {
                u64::from(bias)
            };
            row[plane][0] = (factor * m) >> 6;
        }
    }
}

/// The `finish_cdef_search` RD half (enc_cdef.c:1063-1127) over already
/// computed per-fb mse rows (zero_fs_cost_bias = 0 at allintra <= M7 —
/// cdef_recon_level 0 — so no mse scaling). Returns (cdef_bits,
/// y_strength, uv_strength) in the SEARCH-INDEX domain for bits = 0, or
/// the bits count when > 0.
/// `finish_cdef_search`'s nb_strengths loop (enc_cdef.c:1369-1391):
/// returns (nb_strength_bits, lev0[1<<bits], lev1[1<<bits]) in the
/// candidate-slot domain. `zero_fs_cost_bias = 0` at allintra <= M7
/// (cdef_recon_level 0, enc_mode_config.c:3602-3607) so the mse rows are
/// used raw.
fn finish_cdef_rd(
    mse: &[MseRow],
    n_cand: usize,
    qindex: u8,
) -> (usize, alloc::vec::Vec<usize>, alloc::vec::Vec<usize>, i32) {
    finish_cdef_rd_bd(mse, n_cand, qindex, 8)
}

/// [`finish_cdef_rd`] with the bit depth of `svt_aom_lambda_assign`'s
/// `bit_depth` argument. C: `svt_aom_lambda_assign(pcs, &fast, &full,
/// pcs->ppcs->enhanced_pic->bit_depth, base_q_idx, /*multiply_lambda*/
/// false)` (enc_cdef.c:958-964) — note `multiply_lambda = false`, so the
/// bd10 lambda is `compute_rd_mult(EB_TEN_BIT)` WITHOUT the `*= 16` that
/// the MD lambda carries (rc_process.c:476-481).
fn finish_cdef_rd_bd(
    mse: &[MseRow],
    n_cand: usize,
    qindex: u8,
    bit_depth: u8,
) -> (usize, alloc::vec::Vec<usize>, alloc::vec::Vec<usize>, i32) {
    let sb_count = mse.len();
    debug_assert!(sb_count > 0);
    let lambda = match bit_depth {
        8 => crate::pd0::kf_full_lambda_8bit_unweighted(qindex) as u64,
        10 => crate::pd0::kf_full_lambda_bd10_unweighted(qindex) as u64,
        12 => crate::pd0::kf_full_lambda_bd12_unweighted(qindex),
        _ => unreachable!("bit_depth must be 8, 10, or 12"),
    };
    // C `enc_cdef.c:1030-1034`: the zero-strength cost feeds this picture's
    // `cdef_dist_dev`, read by a LATER frame's `me_based_cdef_skip` through
    // its reference object. `mse[..][0]` is candidate slot 0 = strength 0,
    // already `zero_fs_cost_bias`-scaled by the caller exactly like C's
    // in-place update.
    let zero_dist: u64 = mse.iter().map(|row| row[0][0] + row[1][0]).sum();
    let zero_cost = rdc(lambda, (6 * 2) << 9, zero_dist << 4);
    let mut best_cost = 1u64 << 63;
    let mut best_bits = 0usize;
    let mut best_lev0: alloc::vec::Vec<usize> = alloc::vec![0];
    let mut best_lev1: alloc::vec::Vec<usize> = alloc::vec![0];
    for i in 0..=3usize {
        let nb = 1usize << i;
        let mut lev0 = [0i32; 16];
        let mut lev1 = [0i32; 16];
        let tot = joint_strength_search_dual(&mut lev0, &mut lev1, nb, mse, n_cand);
        // CDEF_STRENGTH_BITS = 6, two planes; av1_cost_literal = n << 9.
        let total_bits = (sb_count * i + nb * 6 * 2) as u64;
        let cost = rdc(lambda, total_bits << 9, tot * 16);
        if cost < best_cost {
            best_cost = cost;
            best_bits = i;
            best_lev0 = lev0[..nb].iter().map(|&v| v as usize).collect();
            best_lev1 = lev1[..nb].iter().map(|&v| v as usize).collect();
        }
    }
    // C `enc_cdef.c:1057`: `1000 - 1000 * best_tot_mse / zero_cost` (both are
    // RDCOST values despite the `mse` name), 0 when `zero_cost` is 0.
    let dist_dev = (1000u64 * best_cost)
        .checked_div(zero_cost)
        .map_or(0, |q| (1000 - q) as i32);
    (best_bits, best_lev0, best_lev1, dist_dev)
}

/// One fb's packed filter pass: C `svt_cdef_filter_fb` with `dstride = 0`
/// (search mode): each dlist block lands at `bi << (bsizex + bsizey)` with
/// row stride `1 << bsizex`, rows stepped by `subsampling` (unfiltered rows
/// keep stale bytes exactly like C's tmp_dst — the dist reads the same
/// subsampled rows only).
#[allow(clippy::too_many_arguments)]
fn filter_fb_packed(
    tmp: &mut [u8],
    src_pad: &[u16],
    dlist: &[(usize, usize)],
    strength: i32,
    damping: i32,
    pli: usize,
    chroma_ss: usize,
    subsampling: usize,
    dir: &mut [[i32; 8]; 8],
    var: &mut [[i32; 8]; 8],
    dirinit: &mut bool,
) {
    let pri_strength = strength / 4;
    let sec = strength % 4;
    let sec_strength = sec + i32::from(sec == 3);
    let damping = damping - i32::from(pli != 0);
    let (bsizex, bsizey, bsize) = if pli == 0 {
        (3usize, 3usize, k::BLOCK_8X8)
    } else {
        let log = 3usize - chroma_ss;
        (
            log,
            log,
            if chroma_ss == 0 {
                k::BLOCK_8X8
            } else {
                k::BLOCK_4X4
            },
        )
    };
    let base = k::CDEF_VBORDER * k::CDEF_BSTRIDE + k::CDEF_HBORDER;

    if strength == 0 {
        // Copy path (svt_cdef_filter_fb, cdef.c:336-364).
        for (bi, &(by, bx)) in dlist.iter().enumerate() {
            let ioff = base + ((by << bsizey) * k::CDEF_BSTRIDE) + (bx << bsizex);
            let doff = bi << (bsizex + bsizey);
            let mut iy = 0usize;
            while iy < (1 << bsizey) {
                for ix in 0..(1 << bsizex) {
                    tmp[doff + (iy << bsizex) + ix] =
                        src_pad[ioff + iy * k::CDEF_BSTRIDE + ix] as u8;
                }
                iy += subsampling;
            }
        }
        return;
    }

    if pli == 0 && !*dirinit {
        for &(by, bx) in dlist {
            let (d, vr) = k::cdef_find_dir(
                &src_pad[base + by * 8 * k::CDEF_BSTRIDE + bx * 8..],
                k::CDEF_BSTRIDE,
                0,
            );
            dir[by][bx] = d as i32;
            var[by][bx] = vr;
        }
        *dirinit = true;
    }

    for (bi, &(by, bx)) in dlist.iter().enumerate() {
        let t = if pli != 0 {
            pri_strength
        } else {
            k::adjust_strength(pri_strength, var[by][bx])
        };
        let doff = bi << (bsizex + bsizey);
        let ioff = base + ((by << bsizey) * k::CDEF_BSTRIDE) + (bx << bsizex);
        k::cdef_filter_block(
            tmp,
            doff,
            1 << bsizex,
            src_pad,
            ioff,
            t,
            sec_strength,
            if pri_strength != 0 { dir[by][bx] } else { 0 },
            damping,
            damping,
            bsize,
            0,
            subsampling,
        );
    }
}

/// Highbd twin of [`filter_fb_packed`] — C `svt_cdef_filter_fb` at
/// `is_16bit` (`dst8 = NULL, dst16 = tmp_dst`, cdef_process.c:527-528),
/// i.e. cdef.c:326-330 + :396 with a live `coeff_shift`:
/// ```text
/// pri_strength = (cdef_strength / CDEF_SEC_STRENGTHS) << coeff_shift;
/// sec          = cdef_strength % CDEF_SEC_STRENGTHS;
/// sec_strength = (sec + (sec == 3)) << coeff_shift;
/// damping     += coeff_shift - (pli != PLANE_Y);
/// ```
/// and `coeff_shift` threaded into both `cdef_find_dir` (which subtracts
/// `128 << coeff_shift` worth of DC via `(img[..] >> coeff_shift) - 128`)
/// and the block kernel (whose tap-parity select reads
/// `pri_strength >> coeff_shift`).
#[allow(clippy::too_many_arguments)]
fn filter_fb_packed_hbd(
    tmp: &mut [u16],
    src_pad: &[u16],
    dlist: &[(usize, usize)],
    strength: i32,
    damping: i32,
    pli: usize,
    chroma_ss: usize,
    subsampling: usize,
    coeff_shift: i32,
    dir: &mut [[i32; 8]; 8],
    var: &mut [[i32; 8]; 8],
    dirinit: &mut bool,
) {
    let pri_strength = (strength / 4) << coeff_shift;
    let sec = strength % 4;
    let sec_strength = (sec + i32::from(sec == 3)) << coeff_shift;
    let damping = damping + coeff_shift - i32::from(pli != 0);
    let (bsizex, bsizey, bsize) = if pli == 0 {
        (3usize, 3usize, k::BLOCK_8X8)
    } else {
        let log = 3usize - chroma_ss;
        (
            log,
            log,
            if chroma_ss == 0 {
                k::BLOCK_8X8
            } else {
                k::BLOCK_4X4
            },
        )
    };
    let base = k::CDEF_VBORDER * k::CDEF_BSTRIDE + k::CDEF_HBORDER;

    if strength == 0 {
        // Copy path (svt_cdef_filter_fb, cdef.c:336-364) — the dst16 arm
        // memcpy's whole rows; unfiltered rows keep stale contents exactly
        // like C's tmp_dst (the dist reads only the subsampled rows).
        for (bi, &(by, bx)) in dlist.iter().enumerate() {
            let ioff = base + ((by << bsizey) * k::CDEF_BSTRIDE) + (bx << bsizex);
            let doff = bi << (bsizex + bsizey);
            let mut iy = 0usize;
            while iy < (1 << bsizey) {
                for ix in 0..(1 << bsizex) {
                    tmp[doff + (iy << bsizex) + ix] = src_pad[ioff + iy * k::CDEF_BSTRIDE + ix];
                }
                iy += subsampling;
            }
        }
        return;
    }

    if pli == 0 && !*dirinit {
        for &(by, bx) in dlist {
            let (d, vr) = k::cdef_find_dir(
                &src_pad[base + by * 8 * k::CDEF_BSTRIDE + bx * 8..],
                k::CDEF_BSTRIDE,
                coeff_shift,
            );
            dir[by][bx] = d as i32;
            var[by][bx] = vr;
        }
        *dirinit = true;
    }

    for (bi, &(by, bx)) in dlist.iter().enumerate() {
        let t = if pli != 0 {
            pri_strength
        } else {
            k::adjust_strength(pri_strength, var[by][bx])
        };
        let doff = bi << (bsizex + bsizey);
        let ioff = base + ((by << bsizey) * k::CDEF_BSTRIDE) + (bx << bsizex);
        svtav1_dsp::hbd::cdef_filter_block_hbd(
            tmp,
            doff,
            1 << bsizex,
            src_pad,
            ioff,
            t,
            sec_strength,
            if pri_strength != 0 { dir[by][bx] } else { 0 },
            damping,
            damping,
            bsize,
            coeff_shift,
            subsampling,
        );
    }
}

/// `svt_aom_compute_cdef_dist_8bit_c` (enc_cdef.c): SSE between the SOURCE
/// plane and the packed filtered blocks over the subsampled rows.
fn dist_packed(
    tmp: &[u8],
    src_plane: &[u8],
    plane_w: usize,
    fb_y0: usize,
    fb_x0: usize,
    dlist: &[(usize, usize)],
    dim: usize,
    subsampling: usize,
) -> u64 {
    k::cdef_dist_packed(
        src_plane,
        fb_y0 * plane_w + fb_x0,
        plane_w,
        tmp,
        dlist,
        dim,
        subsampling,
    )
}

/// The full still-frame CDEF strength search at allintra search presets
/// (levels 2/3/5/7 per preset — [`cdef_search_cfg_for_preset`]): per
/// 64x64 filter block, filter the POST-DEBLOCK recon at each candidate
/// strength and measure SSE against the source over the level's row
/// subsampling (chroma 4x4 blocks cap the subsampling at 1), then run
/// the C RD pick over signal-bit counts.
///
/// C references: svt_av1_cdef_search (cdef_process.c:300-640, damping
/// `3 + (qindex >> 6)`, `mse *= subsampling_factor`, V accumulates into
/// the joint uv row) + finish_cdef_search (enc_cdef.c:925-1127).
#[allow(clippy::too_many_arguments)]
pub fn cdef_search_still(
    cfg: &CdefSearchCfg,
    recon_y: &[u8],
    recon_u: &[u8],
    recon_v: &[u8],
    src_y: &[u8],
    src_u: &[u8],
    src_v: &[u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    qindex: u8,
) -> crate::EncodeResult<CdefSearchPick> {
    cdef_search_still_with_stop(
        cfg,
        recon_y,
        recon_u,
        recon_v,
        src_y,
        src_u,
        src_v,
        width,
        height,
        chroma_420,
        geom,
        qindex,
        &enough::Unstoppable,
    )
}

pub(crate) fn cdef_search_still_with_stop(
    cfg: &CdefSearchCfg,
    recon_y: &[u8],
    recon_u: &[u8],
    recon_v: &[u8],
    src_y: &[u8],
    src_u: &[u8],
    src_v: &[u8],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    qindex: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<CdefSearchPick> {
    crate::stop_check(stop)?;
    assert!(
        width.is_multiple_of(8) && height.is_multiple_of(8),
        "8-aligned frames only"
    );
    let damping = 3 + (qindex as i32 >> 6);
    let nvfb = height.div_ceil(64);
    let nhfb = width.div_ceil(64);
    let n_cand = cfg.fs.len();
    assert_eq!(cfg.chroma_search.len(), n_cand, "CDEF chroma mask length");
    // Per-plane caps (cdef_process.c:467-486): BLOCK_8X8 -> min(., 4),
    // BLOCK_4X4 -> min(., 1).
    let sub_y = cfg.subsampling.min(4);
    // Plane-block caps (Ratchet cdef_process.c:524-542): 8x8 caps at 4,
    // 4x4 caps at 1. The actual chroma shift is known per frame below;
    // computing it there keeps monochrome/420 behavior unchanged.

    let mut mse: Vec<MseRow> = Vec::new();
    let mut fb_addr: Vec<(usize, usize)> = Vec::new();
    let mut src_pad = alloc::vec![0u16; k::CDEF_INBUF_SIZE];
    let mut tmp = alloc::vec![0u8; 64 * 64];
    let mut dlist: Vec<(usize, usize)> = Vec::with_capacity(64);

    for fbr in 0..nvfb {
        crate::stop_check(stop)?;
        let vsize = 64.min(height - fbr * 64);
        for fbc in 0..nhfb {
            if fbc > 0 && (fbc & 7) == 0 {
                crate::stop_check(stop)?;
            }
            let hsize = 64.min(width - fbc * 64);
            dlist.clear();
            for by in 0..vsize / 8 {
                for bx in 0..hsize / 8 {
                    if !geom.is_8x8_all_skip(fbr * 16 + by * 2, fbc * 16 + bx * 2) {
                        dlist.push((by, bx));
                    }
                }
            }
            if dlist.is_empty() {
                continue;
            }
            let mut row: MseRow = [alloc::vec![0u64; n_cand], alloc::vec![0u64; n_cand]];
            let mut dir = [[0i32; 8]; 8];
            let mut var = [[0i32; 8]; 8];
            let mut dirinit = false;

            // ---- Luma
            build_src(
                &mut src_pad,
                recon_y,
                width,
                height,
                fbr * 64,
                fbc * 64,
                vsize,
                hsize,
            );
            for (gi, &fs) in cfg.fs.iter().enumerate() {
                filter_fb_packed(
                    &mut tmp,
                    &src_pad,
                    &dlist,
                    fs,
                    damping,
                    0,
                    0,
                    sub_y,
                    &mut dir,
                    &mut var,
                    &mut dirinit,
                );
                let d = dist_packed(&tmp, src_y, width, fbr * 64, fbc * 64, &dlist, 8, sub_y);
                row[0][gi] = d * sub_y as u64;
            }

            // ---- Chroma: U then V ACCUMULATE into the joint uv row.
            if chroma_420 {
                let ss = chroma_shift(width, height, recon_u);
                let sub_uv = cfg.subsampling.min(if ss == 0 { 4 } else { 1 });
                let (cw, ch) = (width >> ss, height >> ss);
                let (fbstep, bdim) = (64usize >> ss, 8usize >> ss);
                for (gi, &enabled) in cfg.chroma_search.iter().enumerate() {
                    if !enabled {
                        row[1][gi] = DEFAULT_MSE_UV * 64;
                    }
                }
                for (rec_c, src_c) in [(recon_u, src_u), (recon_v, src_v)] {
                    build_src(
                        &mut src_pad,
                        rec_c,
                        cw,
                        ch,
                        fbr * fbstep,
                        fbc * fbstep,
                        vsize >> ss,
                        hsize >> ss,
                    );
                    for (gi, &fs) in cfg
                        .fs
                        .iter()
                        .enumerate()
                        .filter(|(gi, _)| cfg.chroma_search[*gi])
                    {
                        filter_fb_packed(
                            &mut tmp,
                            &src_pad,
                            &dlist,
                            fs,
                            damping,
                            1,
                            ss,
                            sub_uv,
                            &mut dir,
                            &mut var,
                            &mut dirinit,
                        );
                        let d = dist_packed(
                            &tmp,
                            src_c,
                            cw,
                            fbr * fbstep,
                            fbc * fbstep,
                            &dlist,
                            bdim,
                            sub_uv,
                        );
                        row[1][gi] += d * sub_uv as u64;
                    }
                }
            } else {
                // Monochrome: the C search still runs pli 0 only; the uv
                // rows stay zero, making uv candidate 0 free like C's
                // num_planes=1 loop bound.
            }
            mse.push(row);
            fb_addr.push((fbr, fbc));
        }
    }

    if mse.is_empty() {
        return Ok(CdefSearchPick::AllSkip);
    }
    apply_zero_fs_cost_bias(&mut mse, cfg.zero_fs_cost_bias);
    let (bits, lev0, lev1, dist_dev) = finish_cdef_rd(&mse, n_cand, qindex);
    // Diagnostic aid (SVTAV1_CDEF_DBG): dump the per-fb candidate-slot mse
    // rows (luma + joint UV) + the aggregate sums + the RD pick, to diff
    // against the instrumented C `cdef_seg_search`/`finish_cdef_search`
    // (C_CDEF_FB/SUM/FINAL). Used to verify the search is C-exact on real
    // content: at every fb whose post-deblock recon matches C the mse rows
    // are byte-identical. No effect on the encoded stream.
    #[cfg(feature = "std")]
    if crate::dbgenv::cdef_dbg() {
        let mut ysum = alloc::vec![0u64; n_cand];
        let mut uvsum = alloc::vec![0u64; n_cand];
        for (i, &(fbr, fbc)) in fb_addr.iter().enumerate() {
            eprintln!(
                "RS_CDEF_FB fbr={fbr} fbc={fbc} Y={:?} UV={:?}",
                mse[i][0], mse[i][1]
            );
            for gi in 0..n_cand {
                ysum[gi] += mse[i][0][gi];
                uvsum[gi] += mse[i][1][gi];
            }
        }
        eprintln!(
            "RS_CDEF_SUM sb_count={} fs={:?} Ysum={ysum:?} UVsum={uvsum:?}",
            mse.len(),
            cfg.fs
        );
        eprintln!("RS_CDEF_PICK bits={bits} lev0={lev0:?} lev1={lev1:?}");
    }
    // Per-fb best strength index (finish_cdef_search, enc_cdef.c:
    // 1397-1412): min over gi of luma+uv candidate-slot mse; skip fbs
    // keep index 0 (never transmitted or applied).
    let nb = 1usize << bits;
    let mut fb_idx = crate::vecpool::try_zeroed_vec::<u8>(nvfb * nhfb)?;
    for (i, &(fbr, fbc)) in fb_addr.iter().enumerate() {
        let mut best_gi = 0usize;
        let mut best_mse = u64::MAX;
        for gi in 0..nb {
            let cur = mse[i][0][lev0[gi]] + mse[i][1][lev1[gi]];
            if cur < best_mse {
                best_gi = gi;
                best_mse = cur;
            }
        }
        fb_idx[fbr * nhfb + fbc] = best_gi as u8;
    }
    // filter_map translation: slot -> packed gi strength (the fs table
    // IS the map, enc_cdef.c:1414-1424).
    let strengths: alloc::vec::Vec<(u8, u8)> = (0..nb)
        .map(|gi| (cfg.fs[lev0[gi]] as u8, cfg.fs[lev1[gi]] as u8))
        .collect();
    Ok(CdefSearchPick::Picked {
        pick: CdefPick {
            damping: 3 + (qindex >> 6),
            bits: bits as u8,
            strengths,
            fb_idx,
            nhfb,
        },
        dist_dev,
    })
}

/// Highbd twin of [`cdef_search_still`] — C `cdef_seg_search` with
/// `is_16bit = 1` (cdef_process.c:268-640).
///
/// Structurally identical to the 8-bit search; every delta is a
/// `coeff_shift = bit_depth - 8` (`AOMMAX(encoder_bit_depth - 8, 0)`,
/// cdef_process.c:335) threading through the four places C uses it:
/// 1. `svt_cdef_filter_fb` shifts both strengths left by it and adds it to
///    the damping (cdef.c:326-330) — see [`filter_fb_packed_hbd`];
/// 2. `cdef_find_dir` right-shifts each pixel by it before the -128 DC
///    removal (cdef.c:113);
/// 3. `svt_cdef_filter_block` selects its tap parity from
///    `pri_strength >> coeff_shift` (cdef.c:196-197);
/// 4. `svt_aom_compute_cdef_dist_16bit` normalizes the SSE by
///    `>> 2 * coeff_shift` (enc_cdef.c:112) so the RD lambda stays on the
///    8-bit scale.
///    The recon/source planes are the TRUE 10-bit ones (C: `cdef_input_recon`
///    from the 16-bit recon picture, `cdef_input_source` from
///    `pcs->input_frame16bit`, cdef_process.c:330-332), and the RD lambda is
///    `svt_aom_lambda_assign(.., EB_TEN_BIT, .., multiply_lambda = false)`.
#[allow(clippy::too_many_arguments)]
pub fn cdef_search_still_hbd(
    cfg: &CdefSearchCfg,
    recon_y: &[u16],
    recon_u: &[u16],
    recon_v: &[u16],
    src_y: &[u16],
    src_u: &[u16],
    src_v: &[u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    qindex: u8,
    bit_depth: u8,
) -> crate::EncodeResult<CdefSearchPick> {
    cdef_search_still_hbd_with_stop(
        cfg,
        recon_y,
        recon_u,
        recon_v,
        src_y,
        src_u,
        src_v,
        width,
        height,
        chroma_420,
        geom,
        qindex,
        bit_depth,
        &enough::Unstoppable,
    )
}

pub(crate) fn cdef_search_still_hbd_with_stop(
    cfg: &CdefSearchCfg,
    recon_y: &[u16],
    recon_u: &[u16],
    recon_v: &[u16],
    src_y: &[u16],
    src_u: &[u16],
    src_v: &[u16],
    width: usize,
    height: usize,
    chroma_420: bool,
    geom: &DeblockGeom,
    qindex: u8,
    bit_depth: u8,
    stop: &dyn enough::Stop,
) -> crate::EncodeResult<CdefSearchPick> {
    crate::stop_check(stop)?;
    assert!(
        width.is_multiple_of(8) && height.is_multiple_of(8),
        "8-aligned frames only"
    );
    assert!(
        matches!(bit_depth, 10 | 12),
        "apply_cdef_frame_hbd_with_stop requires bit_depth 10 or 12"
    );
    let coeff_shift = (bit_depth - 8) as i32;
    let damping = 3 + (qindex as i32 >> 6);
    let nvfb = height.div_ceil(64);
    let nhfb = width.div_ceil(64);
    let n_cand = cfg.fs.len();
    assert_eq!(cfg.chroma_search.len(), n_cand, "CDEF chroma mask length");
    let sub_y = cfg.subsampling.min(4);

    let mut mse: Vec<MseRow> = Vec::new();
    let mut fb_addr: Vec<(usize, usize)> = Vec::new();
    let mut src_pad = alloc::vec![0u16; k::CDEF_INBUF_SIZE];
    let mut tmp = alloc::vec![0u16; 64 * 64];
    let mut dlist: Vec<(usize, usize)> = Vec::with_capacity(64);
    let mut dlist_byx: Vec<(u8, u8)> = Vec::with_capacity(64);

    for fbr in 0..nvfb {
        crate::stop_check(stop)?;
        let vsize = 64.min(height - fbr * 64);
        for fbc in 0..nhfb {
            if fbc > 0 && (fbc & 7) == 0 {
                crate::stop_check(stop)?;
            }
            let hsize = 64.min(width - fbc * 64);
            dlist.clear();
            dlist_byx.clear();
            for by in 0..vsize / 8 {
                for bx in 0..hsize / 8 {
                    if !geom.is_8x8_all_skip(fbr * 16 + by * 2, fbc * 16 + bx * 2) {
                        dlist.push((by, bx));
                        dlist_byx.push((by as u8, bx as u8));
                    }
                }
            }
            if dlist.is_empty() {
                continue;
            }
            let mut row: MseRow = [alloc::vec![0u64; n_cand], alloc::vec![0u64; n_cand]];
            let mut dir = [[0i32; 8]; 8];
            let mut var = [[0i32; 8]; 8];
            let mut dirinit = false;

            // ---- Luma
            build_src(
                &mut src_pad,
                recon_y,
                width,
                height,
                fbr * 64,
                fbc * 64,
                vsize,
                hsize,
            );
            for (gi, &fs) in cfg.fs.iter().enumerate() {
                filter_fb_packed_hbd(
                    &mut tmp,
                    &src_pad,
                    &dlist,
                    fs,
                    damping,
                    0,
                    0,
                    sub_y,
                    coeff_shift,
                    &mut dir,
                    &mut var,
                    &mut dirinit,
                );
                let d = svtav1_dsp::cdef::compute_cdef_dist_16bit(
                    src_y,
                    (fbr * 64) * width + fbc * 64,
                    width,
                    &tmp,
                    &dlist_byx,
                    k::BLOCK_8X8,
                    coeff_shift,
                    sub_y,
                );
                row[0][gi] = d * sub_y as u64;
            }

            // ---- Chroma: U then V ACCUMULATE into the joint uv row.
            if chroma_420 {
                let ss = chroma_shift(width, height, recon_u);
                let sub_uv = cfg.subsampling.min(if ss == 0 { 4 } else { 1 });
                let (cw, ch) = (width >> ss, height >> ss);
                let fbstep = 64usize >> ss;
                let bsize = if ss == 0 { k::BLOCK_8X8 } else { k::BLOCK_4X4 };
                for (gi, &enabled) in cfg.chroma_search.iter().enumerate() {
                    if !enabled {
                        row[1][gi] = DEFAULT_MSE_UV * 64;
                    }
                }
                for (rec_c, src_c) in [(recon_u, src_u), (recon_v, src_v)] {
                    build_src(
                        &mut src_pad,
                        rec_c,
                        cw,
                        ch,
                        fbr * fbstep,
                        fbc * fbstep,
                        vsize >> ss,
                        hsize >> ss,
                    );
                    for (gi, &fs) in cfg
                        .fs
                        .iter()
                        .enumerate()
                        .filter(|(gi, _)| cfg.chroma_search[*gi])
                    {
                        filter_fb_packed_hbd(
                            &mut tmp,
                            &src_pad,
                            &dlist,
                            fs,
                            damping,
                            1,
                            ss,
                            sub_uv,
                            coeff_shift,
                            &mut dir,
                            &mut var,
                            &mut dirinit,
                        );
                        let d = svtav1_dsp::cdef::compute_cdef_dist_16bit(
                            src_c,
                            (fbr * fbstep) * cw + fbc * fbstep,
                            cw,
                            &tmp,
                            &dlist_byx,
                            bsize,
                            coeff_shift,
                            sub_uv,
                        );
                        row[1][gi] += d * sub_uv as u64;
                    }
                }
            }
            mse.push(row);
            fb_addr.push((fbr, fbc));
        }
    }

    if mse.is_empty() {
        return Ok(CdefSearchPick::AllSkip);
    }
    let (bits, lev0, lev1, dist_dev) = finish_cdef_rd_bd(&mse, n_cand, qindex, bit_depth);
    #[cfg(feature = "std")]
    if crate::dbgenv::cdef_dbg() {
        let mut ysum = alloc::vec![0u64; n_cand];
        let mut uvsum = alloc::vec![0u64; n_cand];
        for (i, &(fbr, fbc)) in fb_addr.iter().enumerate() {
            eprintln!(
                "RS_CDEF_FB fbr={fbr} fbc={fbc} Y={:?} UV={:?}",
                mse[i][0], mse[i][1]
            );
            for gi in 0..n_cand {
                ysum[gi] += mse[i][0][gi];
                uvsum[gi] += mse[i][1][gi];
            }
        }
        eprintln!(
            "RS_CDEF_SUM sb_count={} fs={:?} Ysum={ysum:?} UVsum={uvsum:?}",
            mse.len(),
            cfg.fs
        );
        eprintln!("RS_CDEF_PICK bits={bits} lev0={lev0:?} lev1={lev1:?}");
    }
    let nb = 1usize << bits;
    let mut fb_idx = crate::vecpool::try_zeroed_vec::<u8>(nvfb * nhfb)?;
    for (i, &(fbr, fbc)) in fb_addr.iter().enumerate() {
        let mut best_gi = 0usize;
        let mut best_mse = u64::MAX;
        for gi in 0..nb {
            let cur = mse[i][0][lev0[gi]] + mse[i][1][lev1[gi]];
            if cur < best_mse {
                best_gi = gi;
                best_mse = cur;
            }
        }
        fb_idx[fbr * nhfb + fbc] = best_gi as u8;
    }
    let strengths: alloc::vec::Vec<(u8, u8)> = (0..nb)
        .map(|gi| (cfg.fs[lev0[gi]] as u8, cfg.fs[lev1[gi]] as u8))
        .collect();
    Ok(CdefSearchPick::Picked {
        pick: CdefPick {
            damping: 3 + (qindex >> 6),
            bits: bits as u8,
            strengths,
            fb_idx,
            nhfb,
        },
        dist_dev,
    })
}

#[cfg(test)]
mod tests;
