//! 10-bit (bd10) — task #94. Source translation per docs/bd10-port-map.md.
//!
//! WIRED and LOAD-BEARING. `lib.rs` declares `pub mod bd10;` and production
//! code reads it: `cdef.rs`'s `bd == 10` arm takes `AC_QLOOKUP_10`, and
//! `quant.rs::build_quant_table_bd_sharp` takes `dc_qlookup_10` /
//! `ac_qlookup_10` / `qzbin_factor`. Gated by
//! `tests/c_parity_bd10_quant.rs`.
//!
//! `qzbin_factor` carries BOTH bit depths (`8 => 148`, `10 => 592`); its bd8
//! arm reproduces `quant.rs::build_quant_table`'s own `dc < 148` threshold
//! exactly, so bd8 output is byte-inert BY CONSTRUCTION — which is not the
//! same claim as "unreached", and the difference is what a reader needs.
//!
//! (This header read "UNWIRED (add `pub mod bd10;` when integration
//! starts) ... no build run yet" until 2026-09-02. It described the
//! 2026-07-17 bulk-write directive and was never updated when integration
//! landed; corrected against `lib.rs` + the call sites above, no behaviour
//! change.)
//!
//! Design decisions locked by the map:
//! - Plain u16 planes everywhere; the C 8+2 split is input-buffer memory
//!   layout ONLY — never ported.
//! - PD_PASS_0 is unconditionally 8-bit at every preset: pd0.rs keeps its
//!   u8 path, reading the MSB-TRUNCATED plane built at ingestion.
//! - Our target presets (M0+) run hbd_md = DUAL == true 10-bit for all
//!   intra work (the 8-bit downgrade exists only in IntraBC
//!   compensation); MR-tier = true 10-bit outright.
//! - Precision is RD-VISIBLE: wherever C reads the truncated plane with
//!   8-bit lambdas (PD0, hbd_md=0 pockets, the sc detector), the port
//!   must do exactly that — "more precision" changes the bitstream.

/// C clip_pixel_highbd (definitions.h:725-734).
#[inline]
pub fn clip_pixel_highbd(v: i32, bd: u8) -> u16 {
    let max = (1i32 << bd) - 1;
    v.clamp(0, max) as u16
}

/// The MSB-truncation C applies when an HBD source feeds an 8-bit
/// consumer (svt_unpack_and_2bcompress: out8 = px >> (bd - 8), NO rounding).
/// Consumers: PD0's plane, the sc detector, any hbd_md=0 pocket.
#[inline]
pub fn msb_truncate_plane_bd(src: &[u16], dst8: &mut [u8], bit_depth: u8) {
    let shift = u32::from(bit_depth - 8);
    for (d, &s) in dst8.iter_mut().zip(src.iter()) {
        *d = (s >> shift) as u8;
    }
}

/// 10-bit convenience twin of [`msb_truncate_plane_bd`].
#[inline]
pub fn msb_truncate_plane(src10: &[u16], dst8: &mut [u8]) {
    msb_truncate_plane_bd(src10, dst8, 10);
}

/// Lambda scaling at bd10 (C md_process.c:753-754): the SSD-domain full
/// lambda gets *16 (2^(2*(10-8))) and the SAD-domain fast lambda *4.
/// Applied ON TOP of the qindex->rdmult derivation, which itself does
/// ROUND_POWER_OF_TWO(rdmult, 4) at EB_TEN_BIT (rc_process.c:365-393).
pub const FULL_LAMBDA_BD10_MULT: u64 = 16;
pub const FAST_LAMBDA_BD10_MULT: u64 = 4;

/// Lambda scaling at bd12: SSD-domain full lambda *256 (2^(2*(12-8))) and
/// SAD-domain fast lambda *16 (2^(12-8)).
pub const FULL_LAMBDA_BD12_MULT: u64 = 256;
pub const FAST_LAMBDA_BD12_MULT: u64 = 16;

/// C svt_aom_get_qzbin_factor (inv_transforms.c:3492-3505), VERBATIM:
/// `q == 0 ? 64 : (dc_quant(q,0,bd) < th ? 84 : 80)` with th 148 (bd8) /
/// 592 (bd10) / 2368 (bd12). Takes the QINDEX (for the q==0 lossless
/// special case) and the dc-quant it resolves to. (First draft wrongly
/// returned 64 in the else arm and lacked the q==0 case — caught by the
/// hbd translation cross-check 2026-07-17.)
pub fn qzbin_factor(qindex: u8, dc_quant_qtx: i32, bd: u8) -> i32 {
    if qindex == 0 {
        return 64;
    }
    let th = match bd {
        8 => 148,
        10 => 592,
        _ => 2368,
    };
    if dc_quant_qtx < th { 84 } else { 80 }
}

/// Inverse-transform range check bounds (C check_range/HIGHBD_WRAPLOW,
/// inv_transforms.c:2426-2441): int_max = (1<<(7+bd)) - 1 + (914<<(bd-7)).
pub fn inv_txfm_range_max(bd: u8) -> i32 {
    (1i32 << (7 + bd)) - 1 + (914i32 << (bd - 7))
}

// dc/ac qlookup tables for bd10 (C dc_qlookup_10_QTX / ac_qlookup_10_QTX,
// inv_transforms.c:3373-3506; 256 entries each, qindex 0..255 at every
// bd). Machine-transcribed (xtask/transcribe_bd10_qlookup.py).
// FFI-VERIFIED: tests/c_parity_bd10_quant.rs pins every one of the 256 DC
// and AC entries against the real exported svt_aom_dc_quant_qtx /
// svt_aom_ac_quant_qtx at EB_TEN_BIT (full range, not a spot-check).
include!("bd10_qlookup_tables.rs");

pub fn dc_qlookup_10(qindex: u8) -> i16 {
    DC_QLOOKUP_10[qindex as usize]
}
pub fn ac_qlookup_10(qindex: u8) -> i16 {
    AC_QLOOKUP_10[qindex as usize]
}
pub fn dc_qlookup_12(qindex: u8) -> i16 {
    svtav1_dsp::quant_tables_12::DC_QLOOKUP_12[qindex as usize]
}
pub fn ac_qlookup_12(qindex: u8) -> i16 {
    svtav1_dsp::quant_tables_12::AC_QLOOKUP_12[qindex as usize]
}

/// hbd_md resolution for the allintra path (C enc_mode_config.c:2476-2483
/// + enable_hbd_mode_decision = bd>8 ? DEFAULT : 0). Returns the MD
///   precision the port must replicate per preset. 0 = 8-bit MD (bd8
///   streams), 1 = true 10-bit, 2 = DUAL (== 1 for intra; IntraBC
///   compensation searches at 8-bit).
///   --hbd-mds is NEVER consulted on the allintra path (map §2).
pub fn allintra_hbd_md(encoder_bit_depth: u8, _preset: i8) -> u8 {
    if encoder_bit_depth <= 8 {
        0
    } else {
        // MR-tier (preset < 0 in C's enum) would be 1; our u8 preset
        // surface starts at M0 -> DUAL for every reachable preset.
        2
    }
}
