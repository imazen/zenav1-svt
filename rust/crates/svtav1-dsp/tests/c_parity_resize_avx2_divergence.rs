//! C's AVX2 resize leaf `svt_av1_down2_symeven_avx2` vs its `_c` twin (`docs/SUSPECTED-C-BUGS.md` #26).
//!
//! Historically (measured 2026-08-31 at `42da724d`), `svt_av1_down2_symeven_avx2`
//! opened with a fixed 32-sample / 16-output block, so below length 34 it both
//! wrote past the caller's buffer and skipped the high-edge clamp its `_c` twin
//! applies.
//!
//! Upstream SVT-AV1 `v4.3.1` (`462771f87`) fixed `svt_av1_down2_symeven_avx2`
//! (along with the highbd counterpart `332ff9366`), so this probe now pins
//! exact parity across all even lengths `2..=128` (measured 2026-11-26 on x86-64
//! `i265` against `mainline-4.3.1` `462771f87`).
//!
//! See `docs/SUSPECTED-C-BUGS.md` #26.

#![cfg(target_arch = "x86_64")]

use svtav1_cref::ref_mgmt as cref;

/// Padding the AVX2 kernel's fixed-width access needs so the MEASUREMENT
/// itself stays in bounds. The overrun is the thing being documented; it must
/// not be reproduced by this harness against a too-small buffer.
const IN_PAD: usize = 64;
const OUT_CAP: usize = 64;

fn source(len: usize) -> Vec<u8> {
    (0..len + IN_PAD)
        .map(|i| ((i * 37 + 11) & 0xFF) as u8)
        .collect()
}

/// Which output indices the kernel actually touched.
///
/// Two runs with opposite canaries, unioned: a byte that comes back equal to
/// both `0x00` and `0xFF` cannot exist, so no real output value can be
/// mistaken for an untouched cell.
fn written_extent(len: usize) -> usize {
    let src = source(len);
    let mut lo = vec![0x00u8; OUT_CAP];
    let mut hi = vec![0xFFu8; OUT_CAP];
    cref::avx2_down2_symeven(&src, len, &mut lo);
    cref::avx2_down2_symeven(&src, len, &mut hi);
    let mut last = 0usize;
    for i in 0..OUT_CAP {
        if lo[i] != 0x00 || hi[i] != 0xFF {
            last = i + 1;
        }
    }
    last
}

fn avx2_and_c(len: usize) -> (Vec<u8>, Vec<u8>) {
    let src = source(len);
    let mut a = vec![0u8; OUT_CAP];
    let mut c = vec![0u8; OUT_CAP];
    cref::avx2_down2_symeven(&src, len, &mut a);
    cref::c_down2_symeven(&src, len, &mut c);
    (a, c)
}

/// The positive control (`docs/WORKING-ON-THIS.md` §5: prove the probe fires
/// before you trust anything it reports).
#[test]
fn the_avx2_leaf_is_reachable_on_this_host() {
    assert!(
        std::arch::is_x86_feature_detected!("avx2"),
        "this x86-64 host has no AVX2, so C's own encoder would not take the \
         kernel this file measures — the control cannot run and must not pass \
         silently"
    );
    assert!(
        cref::resize_has_avx2_leaves(),
        "the cref shim did not expose the AVX2 resize leaf on x86-64"
    );
    // A length the two implementations AGREE on, so a green result below is
    // never just "the harness compares nothing".
    let (a, c) = avx2_and_c(64);
    assert_eq!(a[..32], c[..32], "the two kernels disagree at length 64");
    assert_eq!(written_extent(64), 32, "length 64 should write exactly 32");
}

/// Upstream `v4.3.1` fixed the <34 tail write extent: `svt_av1_down2_symeven_avx2`
/// now writes exact `len / 2` outputs across all even lengths `2..=128`.
#[test]
fn the_avx2_leaf_writes_exact_half_length_across_all_even_lengths() {
    for len in (2..=128).step_by(2) {
        assert_eq!(
            written_extent(len),
            len / 2,
            "length {len}: expected exact len/2 outputs"
        );
    }
}

/// Upstream `v4.3.1` also fixed the high-edge clamp for `< 34`: `svt_av1_down2_symeven_avx2`
/// now matches `svt_av1_down2_symeven_c` across all even lengths `2..=128`.
#[test]
fn the_avx2_leaf_matches_c_across_all_even_lengths() {
    let mut diverged = Vec::new();
    for len in (2..=128).step_by(2) {
        let (a, c) = avx2_and_c(len);
        if a[..len / 2] != c[..len / 2] {
            diverged.push(len);
        }
    }
    assert!(
        diverged.is_empty(),
        "expected exact AVX2-vs-C parity across 2..=128, got divergences at {diverged:?}"
    );

    let (a, c) = avx2_and_c(32);
    assert_eq!(a[..16], c[..16], "all 16 outputs should match at length 32");
}
