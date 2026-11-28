//! Fork chroma-qindex derivation (SVT_HDR_MODE=1 `rc_crf_cqp.c` block).
//!
//! The svt-av1-hdr fork applies UNCONDITIONAL chroma boosts on every encode
//! (this was the single largest bitstream divergence in the C hybrid work —
//! it flips `separate_uv_delta_q`/`diff_uv_delta` and adds +4 bytes/frame):
//!
//! * general 4:2:0 boost with ramp-down: `-= CLIP3(0, 8, adj/2)`
//! * PQ transfer (SMPTE 2084):           `-= CLIP3(0, 4, adj/6 - 8)`
//! * P3 primaries (SMPTE 431/432):       `-= CLIP3(0, 4, adj/6 - 8)`
//! * BT.2020 primaries:                  `-= CLIP3(0, 8, adj/6 - 8)`
//! * Cb (U) delta gets a further `+12`.
//!
//! where `adj` = the chroma qindex after per-layer offsets (== `new_qindex`
//! in this port: no chroma offsets configured), and the result clamps to
//! the min/max-QP qindex range ([0,255] at default min/max_qp_allowed).
//!
//! Tune-specific branches (TUNE_SSIM pow-curve, TUNE_IQ) are not reachable
//! in this port's envelope (no tune config; C default tune=1/PSNR hits no
//! case) and are intentionally not carried — revisit if tune lands.
//!
//! ACTIVATION STATUS: LIVE. The pipeline derives the deltas on every
//! encode (`encode_frame_impl`), builds per-plane chroma qindexes
//! (`base + delta`) for BOTH the quantizer and the QM-level derivation,
//! and signals them through the FH (`ChromaQSignal::Shared` in mainline —
//! `separate_uv_delta_q = 0`, one (dc, ac) pair reused for V;
//! `ChromaQSignal::Separate` in the fork, which signals
//! `separate_uv_delta_q = 1` + `diff_uv_delta` + all four). Signal and
//! application agree by construction — the same `ChromaQDeltas` feed
//! both. Remaining gap is upstream, not here: the three tune-IQ cells in
//! `tools/issue9_knobs_gate.sh` still differ by single bytes from the
//! SSIM-rdmult `pow`/`log`/`exp` near-tie flips, not from the delta-q
//! block (its tile payloads are already byte-matched in size).

use crate::entropy::obu::ColorDescription;

/// CICP constants (EbSvtAv1Formats.h).
const EB_CICP_TC_SMPTE_2084: u8 = 16;
const EB_CICP_CP_BT_2020: u8 = 9;
const EB_CICP_CP_SMPTE_431: u8 = 11;
const EB_CICP_CP_SMPTE_432: u8 = 12;

/// Per-plane chroma delta-q set, FH order: [U dc, U ac, V dc, V ac].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChromaQDeltas {
    pub u_dc: i8,
    pub u_ac: i8,
    pub v_dc: i8,
    pub v_ac: i8,
}

impl ChromaQDeltas {
    /// True when every delta is zero (mainline FH bit pattern applies).
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// `__expert`: a fixed per-plane chroma delta-q that REPLACES the derived
/// [`ChromaQDeltas`] (mainline, tune-IQ and fork alike) on every frame that
/// carries chroma planes. Monochrome frames ignore it.
///
/// This exists to decorrelate plane quality for research stimuli (chroma much
/// coarser than luma, or much finer), not as a tuning knob. It has no C
/// counterpart and makes no C-parity claim.
///
/// Each value is a qindex delta applied to BOTH the DC and the AC quantizer
/// of its plane, clamped to the FH `su(1+6)` range `[-64, 63]`: positive is
/// coarser, negative finer. The plane qindex (base + delta) is further clamped
/// to `[0, 255]` exactly as the derived deltas are. One delta per plane — the
/// quantizer consumes a single per-plane qindex, so a split DC/AC delta
/// would signal something the encoder never applied.
///
/// `u != v` forces SH `separate_uv_delta_q = 1` (the fork's four-delta FH
/// form); `u == v` keeps the mainline shared form. Signal and application
/// stay in agreement by construction: both read the same resolved deltas.
#[cfg(feature = "__expert")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChromaQOverride {
    /// U (Cb) plane qindex delta, `[-64, 63]` after clamping.
    pub u: i8,
    /// V (Cr) plane qindex delta, `[-64, 63]` after clamping.
    pub v: i8,
}

#[cfg(feature = "__expert")]
impl ChromaQOverride {
    /// Override with independent U and V deltas.
    pub const fn new(u: i8, v: i8) -> Self {
        Self { u, v }
    }

    /// The FH delta set this override signals and the quantizer applies.
    pub fn deltas(self) -> ChromaQDeltas {
        let u = self.u.clamp(-64, 63);
        let v = self.v.clamp(-64, 63);
        ChromaQDeltas {
            u_dc: u,
            u_ac: u,
            v_dc: v,
            v_ac: v,
        }
    }

    /// Whether the sequence header must signal `separate_uv_delta_q = 1`.
    pub fn needs_separate_uv(self) -> bool {
        let d = self.deltas();
        d.u_ac != d.v_ac
    }
}

use svtav1_types::math::shift_u32::clip3_i32 as clip3;

/// MAINLINE v4.2.0's chroma qindex derivation (`rc_crf_cqp.c:592-602`, the
/// `#else /* mainline v4.2.0-rc */` arm — a DIFFERENT block from the fork one
/// above, not a subset of it):
///
/// ```text
/// chroma_qindex = new_qindex + key_frame_chroma_qindex_offset   // 0 by default
/// if (tune == TUNE_IQ) chroma_qindex -= CLIP3(0, 16, new_qindex / 2 - 14);
/// chroma_qindex = clamp_qindex(chroma_qindex);
/// delta_q_dc[1] = delta_q_ac[1] = delta_q_dc[2] = delta_q_ac[2]
///     = CLIP3(-64, 63, chroma_qindex - new_qindex);
/// ```
///
/// Three things differ from the fork arm and each one was a wrong guess
/// waiting to happen: the ramp is off `new_qindex` (not the post-offset
/// `chroma_qindex_adjustment`), the clip ceiling is 16 (not 12), and U gets
/// NO `+12` — both planes carry the SAME delta, so `diff_uv_delta` is 0.
///
/// At any tune but IQ this is all-zero, which is why every non-tune-IQ cell
/// in the gates is unaffected.
///
/// FOUND BY MEASUREMENT (2026-08-28): `tools/issue9_knobs_gate.sh`'s tune-IQ
/// cells were 0/6 byte-identical to the C oracle with the whole tune-IQ
/// override block ported. `tools/identity_diff.sh` on
/// `gradient 128x128 q40 p6 SVT_TUNE=3` put the FIRST divergence at
/// `FH delta_q_u_dc.coded C=1 Rust=0` with the tile payload the same size on
/// both sides (1040 B) — the port emitted no chroma delta because this
/// derivation was gated behind `is_fork()`.
pub fn mainline_chroma_q_deltas(new_qindex: u8, tune: u8) -> ChromaQDeltas {
    let new_qindex = i32::from(new_qindex);
    // `key_frame_chroma_qindex_offset` is 0 by default and this port exposes
    // no chroma qindex offsets, so `chroma_qindex` starts at `new_qindex`.
    let mut chroma_qindex = new_qindex;
    if tune == crate::tune::TUNE_IQ {
        chroma_qindex -= clip3(0, 16, new_qindex / 2 - 14);
    }
    // clamp_qindex at default min/max_qp_allowed = [0, 255].
    chroma_qindex = chroma_qindex.clamp(0, 255);
    let d = clip3(-64, 63, chroma_qindex - new_qindex) as i8;
    ChromaQDeltas {
        u_dc: d,
        u_ac: d,
        v_dc: d,
        v_ac: d,
    }
}

/// The fork's chroma qindex derivation for the port's envelope
/// (no per-layer chroma offsets, no tune, 4:2:0). Returns the FH delta set.
pub fn fork_chroma_q_deltas(new_qindex: u8, color: &ColorDescription) -> ChromaQDeltas {
    fork_chroma_q_deltas_tuned(new_qindex, color, crate::tune::TUNE_PSNR)
}

/// 4:2:0 form of [`fork_chroma_q_deltas_for_format`].
pub fn fork_chroma_q_deltas_tuned(
    new_qindex: u8,
    color: &ColorDescription,
    tune: u8,
) -> ChromaQDeltas {
    fork_chroma_q_deltas_for_format(new_qindex, color, tune, true)
}

/// Ratchet (`reference/svt-av1-hdr` `Source/Lib/Codec/rc_crf_cqp.c:540-591`)
/// chroma qindex derivation across 4:2:0 and non-4:2:0 formats.
///
/// Key differences vs Chromedome v4.1.0:
/// - `TUNE_SSIM` has no chroma boost (only `TUNE_IQ` adjusts chroma).
/// - No `clip3(0, 8, adj / 2)` global chroma boost; replaced by
///   `global_offset_rampdown = adj / 6` adding `+clip3(0, 4, ...)` to U and
///   subtracting `clip3(0, 8, ...)` from V, clamped per-plane to `[0, 255]`.
/// - When `new_qindex == 0`, all four deltas are forced to `0`.
pub fn fork_chroma_q_deltas_for_format(
    new_qindex: u8,
    color: &ColorDescription,
    tune: u8,
    is_420: bool,
) -> ChromaQDeltas {
    let new_qindex = i32::from(new_qindex);
    // `key_frame_chroma_qindex_offset` / per-layer offsets are 0 in this port.
    let mut chroma_qindex = new_qindex;
    let mut chroma_ac_qindex = new_qindex;
    let adj = chroma_qindex;

    // rc_crf_cqp.c:550-558
    if is_420 {
        let boost = crate::tune::tune_chroma_boost(tune, adj);
        chroma_qindex -= boost;
        chroma_ac_qindex -= boost;
    } else if tune == crate::tune::TUNE_IQ {
        chroma_qindex -= clip3(0, 4, adj / 2);
        chroma_ac_qindex += clip3(0, 20, adj / 2);
    }

    // rc_crf_cqp.c:560-578
    let cicp_rampdown = (adj / 6) - 8;
    if color.transfer_characteristics == EB_CICP_TC_SMPTE_2084 {
        let b = clip3(0, 4, cicp_rampdown);
        chroma_qindex -= b;
        chroma_ac_qindex -= b;
    }
    if color.color_primaries == EB_CICP_CP_SMPTE_431
        || color.color_primaries == EB_CICP_CP_SMPTE_432
    {
        let b = clip3(0, 4, cicp_rampdown);
        chroma_qindex -= b;
        chroma_ac_qindex -= b;
    }
    if color.color_primaries == EB_CICP_CP_BT_2020 {
        let b = clip3(0, 8, cicp_rampdown);
        chroma_qindex -= b;
        chroma_ac_qindex -= b;
    }

    if new_qindex == 0 {
        return ChromaQDeltas::default();
    }

    // rc_crf_cqp.c:580-590 (clamp_qindex at default [0, 255])
    let global_offset_rampdown = adj / 6;
    let u_pos = clip3(0, 4, global_offset_rampdown);
    let v_neg = clip3(0, 8, global_offset_rampdown);
    let u_dc_qindex = (chroma_qindex + u_pos).clamp(0, 255) - new_qindex;
    let u_ac_qindex = (chroma_ac_qindex + u_pos).clamp(0, 255) - new_qindex;
    let v_dc_qindex = (chroma_qindex - v_neg).clamp(0, 255) - new_qindex;
    let v_ac_qindex = (chroma_ac_qindex - v_neg).clamp(0, 255) - new_qindex;

    ChromaQDeltas {
        u_dc: clip3(-64, 63, u_dc_qindex) as i8,
        u_ac: clip3(-64, 63, u_ac_qindex) as i8,
        v_dc: clip3(-64, 63, v_dc_qindex) as i8,
        v_ac: clip3(-64, 63, v_ac_qindex) as i8,
    }
}

/// `TUNE_VMAF` chroma delta override (`rc_crf_cqp.c:556-574` in mainline,
/// `rc_crf_cqp.c:592-611` in Ratchet).
///
/// Mainline applies the override unconditionally (including `new_qindex == 0`);
/// Ratchet guards `new_qindex > 0` and keeps zero deltas at qindex zero.
pub fn vmaf_chroma_q_deltas(new_qindex: u8, sharpening_amount: i32) -> ChromaQDeltas {
    let norm = sharpening_amount as f32 / 32768.0;
    let qp_scale = (f32::from(new_qindex) / 128.0).clamp(0.5, 2.0);
    let d = (-((70.0 * qp_scale * norm + 0.5) as i32)).clamp(-64, 63) as i8;
    ChromaQDeltas {
        u_dc: d,
        u_ac: d,
        v_dc: d,
        v_ac: d,
    }
}

/// Reference-aware wrapper for [`vmaf_chroma_q_deltas`]: Ratchet clears the
/// override at `new_qindex == 0` (`rc_crf_cqp.c:592`), whereas Mainline431
/// keeps the unconditional delta.
pub fn vmaf_chroma_q_deltas_for_ref(
    new_qindex: u8,
    sharpening_amount: i32,
    reference: crate::reference::SvtReference,
) -> ChromaQDeltas {
    if new_qindex == 0 && reference == crate::reference::SvtReference::Ratchet {
        return ChromaQDeltas::default();
    }
    vmaf_chroma_q_deltas(new_qindex, sharpening_amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cd(cp: u8, tc: u8) -> ColorDescription {
        ColorDescription {
            color_primaries: cp,
            transfer_characteristics: tc,
            matrix_coefficients: 2,
            full_range: false,
        }
    }

    #[test]
    fn sdr_srgb_boost_only_general() {
        // qindex 100: global_offset_rampdown = 100/6 = 16 -> u_pos=4, v_neg=8; U = +4, V = -8.
        let d = fork_chroma_q_deltas(100, &cd(1, 13));
        assert_eq!((d.u_dc, d.u_ac, d.v_dc, d.v_ac), (4, 4, -8, -8));
    }

    #[test]
    fn low_qindex_ramp_down() {
        // qindex 10: 10/6 = 1 -> U = +1, V = -1.
        let d = fork_chroma_q_deltas(10, &cd(1, 13));
        assert_eq!((d.u_dc, d.v_dc), (1, -1));
        // qindex 0: new_qindex == 0 forces all four deltas to 0.
        let d = fork_chroma_q_deltas(0, &cd(1, 13));
        assert_eq!((d.u_dc, d.u_ac, d.v_dc, d.v_ac), (0, 0, 0, 0));
    }

    #[test]
    fn qindex_255_clamp_and_non420_tune_iq() {
        // qindex 255 SDR PSNR 4:2:0: u_pos=4 clamps to 255 -> 255 - 255 = 0; v_neg=8 -> -8.
        let d = fork_chroma_q_deltas(255, &cd(1, 13));
        assert_eq!((d.u_dc, d.u_ac, d.v_dc, d.v_ac), (0, 0, -8, -8));
        // non-4:2:0 TUNE_IQ at qindex 100: dc -= 4 (adj/2=50->cap 4), ac += 20;
        // then +4/-8 -> u_dc=0, u_ac=24, v_dc=-12, v_ac=12.
        let d444 = fork_chroma_q_deltas_for_format(100, &cd(1, 13), crate::tune::TUNE_IQ, false);
        assert_eq!(
            (d444.u_dc, d444.u_ac, d444.v_dc, d444.v_ac),
            (0, 24, -12, 12)
        );
    }

    #[test]
    fn pq_and_wide_gamut_stack() {
        // qindex 240, PQ + BT.2020: adj/6-8 = 32 -> CICP caps 4 (PQ) + 8 (BT.2020) = -12;
        // u_pos = +4 -> U = -8, v_neg = -8 -> V = -20.
        let d = fork_chroma_q_deltas(240, &cd(EB_CICP_CP_BT_2020, EB_CICP_TC_SMPTE_2084));
        assert_eq!((d.u_dc, d.v_dc), (-8, -20));
        // P3 caps at 4: CICP -4 -> U = 0, V = -12.
        let d = fork_chroma_q_deltas(240, &cd(EB_CICP_CP_SMPTE_431, 13));
        assert_eq!((d.u_dc, d.v_dc), (0, -12));
    }

    #[test]
    fn vmaf_zero_qindex_follows_reference_rule() {
        let ml0 =
            vmaf_chroma_q_deltas_for_ref(0, 8192, crate::reference::SvtReference::Mainline431);
        assert_eq!((ml0.u_dc, ml0.u_ac, ml0.v_dc, ml0.v_ac), (-9, -9, -9, -9));
        let rat0 = vmaf_chroma_q_deltas_for_ref(0, 8192, crate::reference::SvtReference::Ratchet);
        assert_eq!((rat0.u_dc, rat0.u_ac, rat0.v_dc, rat0.v_ac), (0, 0, 0, 0));
        let pos = vmaf_chroma_q_deltas(128, 16384);
        assert_eq!(
            (pos.u_dc, pos.u_ac, pos.v_dc, pos.v_ac),
            (-35, -35, -35, -35)
        );
    }

    #[cfg(feature = "__expert")]
    #[test]
    fn override_clamps_to_fh_range_and_ties_dc_to_ac() {
        let d = ChromaQOverride::new(100, -100).deltas();
        assert_eq!((d.u_dc, d.u_ac, d.v_dc, d.v_ac), (63, 63, -64, -64));
        let d = ChromaQOverride::new(-5, 17).deltas();
        assert_eq!((d.u_dc, d.u_ac, d.v_dc, d.v_ac), (-5, -5, 17, 17));
    }

    #[cfg(feature = "__expert")]
    #[test]
    fn override_separate_uv_only_when_planes_differ() {
        assert!(!ChromaQOverride::new(20, 20).needs_separate_uv());
        assert!(ChromaQOverride::new(20, 0).needs_separate_uv());
        // Distinct raw values that clamp to the same delta are NOT separate.
        assert!(!ChromaQOverride::new(90, 70).needs_separate_uv());
        assert!(ChromaQOverride::default().deltas().is_zero());
    }
}
