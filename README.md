# <img src="https://raw.githubusercontent.com/imazen/zenav1-svt/main/assets/icon.svg" width="32" height="32" align="absmiddle" alt=""> zenav1-svt

<!-- crates.io:skip-start -->
[![CI](https://img.shields.io/github/actions/workflow/status/imazen/zenav1-svt/mirror-svt-av1.yml?branch=main&style=flat-square&label=CI)](https://github.com/imazen/zenav1-svt/actions/workflows/mirror-svt-av1.yml)
[![Rust Gates](https://img.shields.io/github/actions/workflow/status/imazen/zenav1-svt/rust-gates.yml?branch=main&style=flat-square&label=rust-gates)](https://github.com/imazen/zenav1-svt/actions/workflows/rust-gates.yml)
<!-- crates.io:skip-end -->

<a href="#license--support">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://www.imazen.io/badges/zenav1-svt-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://www.imazen.io/badges/zenav1-svt-light.svg">
    <img alt="Imazen-Supported zenav1-svt spec plate" src="https://www.imazen.io/badges/zenav1-svt.svg">
  </picture>
</a>

[![License](https://img.shields.io/badge/license-AGPL--3.0--only%20OR%20commercial-blue)](#license--support)

zenav1-svt encodes AV1 still images, animations, and video. It is a Rust port
of the SVT-AV1 encoder.

It encodes 8/10-bit 4:2:0 stills and animated AVIF, and **video in a measured
envelope: 8/10-bit 4:2:0, presets -1..13, flat low-delay-P**. Outside that
envelope an inter frame is refused rather than approximated. Monochrome and
alpha are Rust extensions beyond C's envelope.

**The support tables below are the answer to "does it do X?"** — every row
names the gate that backs it; most run in CI
(`.github/workflows/rust-gates.yml`), and local-only gates/sweeps are labeled
inline. Remaining work is tracked in [issue 21](https://github.com/imazen/zenav1-svt/issues/21).

## Choosing the C target

The port targets two C encoders: pristine **SVT-AV1 v4.3.1** (the default,
`462771f87694e959cc1d3f9addde23d7015662e3`) and the **SVT-AV1-HDR v4.3.1
"Ratchet"** fork (`421c65909eeb3703d5e8a7fda21a38374dc7565d`). One call selects
either, on either API:

```rust
use zenav1_svt::pipeline::{EncodePipeline, SvtReference};
let p = EncodePipeline::new(w, h, 8, rc, 0, 1).with_reference(SvtReference::Ratchet);
// or: zenav1_svt::avif::AvifEncoder::new().with_reference(SvtReference::Ratchet)
```

`with_reference` also loads that target's fork defaults. The test tools
switch the same way with one variable, `SVT_ORACLE=mainline-4.3.1` or
`SVT_ORACLE=ratchet`, which drives both the port and the pinned C build
([rust/docs/ORACLES.md](rust/docs/ORACLES.md)). Byte parity status differs:
mainline stills are byte-identical (below), mainline video is ratcheted
cell by cell against C (`tools/video_census_gate.sh`, 298 of 540 real-video
cells identical through 8 frames on `Core Ultra 7 265K` on 2026-11-26, 0 TU0), and
**Ratchet** is at full still & function-level C parity (**function-level
suite 874/874 with 0 divergent**, **still grid 288/288**, **High Profile
4:4:4 stills 18/18**, **QP 0 coded-lossless stills 40/40**, HDR bd10
64/64; [ORACLES.md](rust/docs/ORACLES.md) has the full table).

## References, policy and coverage

- Constructors default to **Mainline431** (pristine v4.3.1); legacy
  `Mainline420`, `GhostRobot`, and `Hybrid3115` targets are retired. The Rust
  extensions (monochrome, 4:4:4, alpha) encode under either; only `SvtParity`
  refuses them.
- `SvtReference::Mainline431` names pristine v4.3.1. `SvtParity(reference)`
  restricts the request to the named C envelope and rejects Zen enhancements.
  It does not certify every untested combination or erase known divergences.
- Checked native presets span **−3 through 13** (`-1..=13` on `Mainline431`,
  `-3..=13` on `Ratchet` stills). Effort currently resolves to native
  buckets; fractional adaptive search is not implemented.
- Grain modeling/denoising/tables/synthesis are wired in their documented
  envelopes. Two opt-in Zen enhancements remain: `AomScreenTools` (screen content:
  -23% ssim2 BD-rate at preset 8 and -29% at 10/12, 9/10 images better and none
  worse, 31-98% slower; byte-identical below preset 8 and under tune IQ;
  `benchmarks/aom_keep_or_drop_2026-09-25.meta`) and `DeepSearch`. Six others were removed on 2026-09-25 for showing no gain.
- 4:4:4 chroma ships on a measured decoder-verified envelope: 8-bit key and
  inter frames (`sb_size 64`, no superres; legacy Mainline chroma loop
  filters off) and native 10-bit Ratchet High Profile stills (`hbd_mds != 0`,
  `sb_size 64`, no superres, lossy through M9 or lossless;
  `tools/ratchet_444_still_gate.sh` 18/18 C-exact with reconstruction parity).
  Mainline C refuses non-4:2:0 (`enc_settings.c:542`); Ratchet C accepts
  4:4:4 at `enc_settings.c:548-558` (forcing `sb_size 64` at `enc_handle.c:4220-4222`,
  with IntraBC disabled by derivation). 4:2:2, explicit `with_sb_size(128)` on
  4:4:4, 4:4:4 superres, Mainline 10/12-bit 4:4:4, Ratchet 10/12-bit 4:4:4 video,
  and `hbd_mds = 0` on 10/12-bit 4:4:4 remain rejected. With explicit
  `SvtParity`, lossy native 10-bit 4:4:4 remains limited to M8 and 12-bit is refused.

Measured 2026-12-03 on `Core Ultra 7 265K`: the workspace nextest suite passed
**2,855/2,855, zero skips** (+ **3/3** doctests, with
`SVT_CREF_REQUIRE_ME_STATICS=1`); `still_grid_gate.sh mainline-4.3.1`
**288/288**, `still_grid_gate.sh ratchet` **288/288**,
`ratchet_444_still_gate.sh` **14/14**, `ratchet_lossless_still_gate.sh`
**40/40**, `cparity_ratchet.sh ratchet` **874/874** (`0` divergent),
`identity_full_8bit.sh` **1100/1100**, `bd10_photo_gate.sh` **191/191**,
`bd10_nonflat_gate.sh` **309/309**, `real_video_inter_gate.sh` **24/24**, and
`bd10_video_gate.sh` **24/24** byte-identical to their C oracle;
`tools/review/incant_tiers.py --check` reports **0** SIMD tier gaps in
`INCANT-TIER-GAPS.tsv` and public crate APIs expose **0** `archmage`/`magetypes`
tokens. CI (`.github/workflows/rust-gates.yml`) runs the same suites; read
`gh run list` for its current state rather than this paragraph. ARM:
archmage/magetypes **0.9.33**;
[verification and pre-existing ARM Clippy/MSRV debt](rust/benchmarks/arm_pairwise_release_2026-09-08.md). The four formerly deferred **native10 parity cells closed
byte-identical on 2026-09-17**. See
[identity status](rust/docs/IDENTITY-STATUS.md).
HDR MODE=ON has a standing 10-bit gate; older 8-bit 48/48 prose is historical,
without a corresponding retained standing gate. Per-reference, per-ISA and
corpus boundaries matter. No universal C parity or calibrated RD/time routing
is claimed.

## Convert a GIF to an animated AVIF

```rust
use zenav1_svt::{avif::AvifEncoder, rgba::RgbaFrame};

let (meta, gif, _) = zengif::decode_gif(&bytes, Default::default(), &zengif::Unstoppable)?;
let frames: Vec<RgbaFrame> = /* full-canvas RGBA + duration_ms per frame */;
let avif = AvifEncoder::new()
    .with_quality(70.0)
    .encode_rgba_animation(&frames, meta.width.into(), meta.height.into())?;
std::fs::write("out.avif", &avif)?;
```

Runnable end to end, decode included:

```sh
cargo run --release --features avif-container --example gif_to_avif -- in.gif out.avif 70
```

`encode_rgba_animation` does the BT.601 conversion, the 4:2:0 subsampling, the
alpha-plane decision (a plane is written only if some pixel is non-opaque) and
the container muxing. The output carries a still poster image and a timed AV1
sequence track, and decodes in `avifdec`, `dav1d` and `ffmpeg`.

Animated AVIF inter-codes by default (`Keyframes::Every(120)`), including lossy
8-bit monochrome (`monochrome_inter_codes`), and falls back to all-intra for
10-bit, coded-lossless, or monochrome QP 0 inputs. `examples/gif_to_avif.rs`
and `examples/mp4_to_avif.rs` are included; see the support table below for
current video and container limits.

## Support status

The four columns mean exactly this, and the distinction is the point:

| status | meaning |
|---|---|
| **Validated** | Implemented AND held by a standing gate that would fail if it broke. The gate is named. |
| **Supported** | Implemented and exercised, but without a gate that isolates *this* feature — a regression could hide inside a broader byte-identity run. |
| **Partial** | Implemented for part of its envelope. The rest REFUSES rather than emitting a guess; the limit is named. |
| **Not supported** | Refused at the API with a message naming the gap. Some of it is ported but unwired — that is listed too, because "the code exists" and "the encoder uses it" are different facts. |

A refusal is a deliberate design choice in this port: an out-of-envelope
configuration is rejected rather than encoded as a plausible-but-wrong stream.
`rust/docs/REFUSED-CONFIGS.md` is the generated inventory, split into
CAPABILITY (debt) and CONTRACT (permanent caller misuse).

### Still image — the product path

| Feature | Status | Evidence / limit |
|---|---|---|
| 8-bit 4:2:0 still, presets −1…13 (`-3..=13` Ratchet), full qp range | **Validated** | `identity_full_8bit.sh` — 1100/1100 (Mainline); `still_grid_gate.sh mainline-4.3.1` 288/288; `still_grid_gate.sh ratchet` 288/288; `still_knobs_iqa_gate.sh` (local gate) presets `-3..-2`, `qmpsnr`, `luma-hbd`, `vmaf` |
| 10-bit 4:2:0 still (photographic & HDR) | **Validated** | `bd10_photo_gate.sh` 191/191, `bd10_nonflat_gate.sh` 309/309 (Mainline); `still_grid_gate.sh ratchet` 288/288 & `hdr_bd10_gate.sh` (local gate) 64/64 (Ratchet); `ratchet_lossless_still_gate.sh` 40/40 (QP 0 coded-lossless) |
| 12-bit AV1 Profile 2 stills (4:2:0, 4:4:4 incl. RGB identity, monochrome; lossy & QP 0 coded-lossless) | **Validated (decoder)** | Zen extension (`EncodingPolicy::Zen` only; C rejects 12-bit at init so `SvtParity` refuses it, along with 12-bit video, animation, superres, film grain, and VMAF tune). `profile2_12bit_gate` (`source == recon12 == aomdec == dav1d` on QP 0 lossless and `recon12 == aomdec == dav1d` on lossy with DLF + CDEF + Wiener LR across M0/M4/M6/M9, QPs 1..63, odd dims, multi-tile) and `profile2_12bit_avif` (`BitPacking::U12_LSB`, `zenavif-serialize` strict `av1C` `seq_profile = 2`, `rav1d-safe`, and `avifdec -c dav1d` vs `-c aom` byte-exact PNG parity) |
| Non-64-aligned / partial superblocks | **Validated** | `bd10_partial_sb_gate.sh` 159/159, `partial_sb_gate.sh`, `alignment_gate.sh` |
| Palette (screen content) | **Validated** | `screen_palette_gate.sh` 50/50, `screen_palette_bd_gate.sh` |
| Intra block copy | **Validated** | `screen_ibc_byte_gate.sh` 152/152 |
| Tiles, SB128, lossless | **Validated** | `tile_gate.sh`, `sb128_gate.sh`, `lossless_gate.sh`, `ratchet_lossless_still_gate.sh` (40/40) |
| Superres | **Validated** | 8-bit: `superres_gate.sh`. 10-bit: `superres_bd10_gate.sh` — byte-identical to C AND `last_recon10_final` == `aomdec` at the upscaled size (u16 downscale + u16 normative upscale, both C-pinned). Stills/KEY frames only: mono, inter frames and bd10+film-grain-denoise refuse |
| Film grain | **Supported** | 8/10-bit 4:2:0 only (C's own limit) |
| **`zenpixels 0.6` interop** | **Validated** | `AvifEncoder::{encode_planar, with_cicp, encode_yuv444}`, `EncodePipeline::try_encode_planar`, and `avif-container` `encode_pixels_animation` / `encode_animation_planar` support `zenpixels 0.6` `PlanarView`/`PixelView`/`Cicp`/`ChromaSubsampling` (8/10/12-bit 4:2:0, mono, 8/10/12-bit Ratchet 4:4:4 stills, RGB `MC_IDENTITY`, alpha association checks; 8/10-bit 4:4:4 planar animations code all-intra sync samples with `av1C` `seq_profile = 1`) |
| Animated AVIF, inter-coded | **Validated** | `AnimationOptions::keyframes` defaults to one key frame every 120 pictures; only key frames are marked `stss`. MEASURED on eight 256x256 frames of `fourpeople` at quality 70: 58,823 B all-intra against 21,104 B as one closed GOP. Lossy 8-bit monochrome inter-codes; 10-bit, lossless, and monochrome QP 0 animations fall back to all-intra rather than failing |
| Animated AVIF container muxing | **Validated** | CI `animation` job with a PINNED decoder (libavif 1.3.0): in-module tests (`animation::tests`), `tests/animation_e2e.rs`, and `tests/svtav1_suite.rs` (`zenpixels_interop`), re-parsing written files with `zenavif-parse` and checking frame count, durations, alpha track, CICP/alpha metadata, and pixels |
| Monochrome / alpha | **Supported** | Rust extension beyond C's envelope |
| Per-plane chroma delta-q override (`__expert`: `AvifEncoder::with_chroma_q_override`, `EncodePipeline::chroma_q_override`) | **Validated (decoder)** | Zen extension with no C byte oracle: fixed U/V qindex deltas replace the derived chroma delta-q, for decorrelated-plane research stimuli (not a quality knob). `tools/chroma_q_override_gate.sh` (local gate) 73/73 (2026-09-24) — recon == `aomdec` == `dav1d` across mainline, tune IQ and the fork, including U != V (`separate_uv_delta_q = 1` on a mainline stream); anti-vacuity on per-plane chroma error; monochrome and a mid-sequence U/V-separation flip are refused. Gated on 8-bit 4:2:0 stills plus a 2-frame low-delay decode; 10-bit and 4:4:4 take the same qindex path without an isolating cell |

### Inter / video — validated in a measured envelope

**Inter frames ship, in a measured envelope: 4:2:0 at 8 and 10 bits, plus
monochrome.** 8-bit covers presets -1..13; 10-bit covers -1..13 at 256x256
and -1..5 at 128x128 (the measured grid — wider cells are untested, not
refused). `EncodePipeline`'s 4:2:0 entry points encode video for every
caller inside it. Monochrome inter is decoder-verified on its own gate
(`tools/mono_inter_gate.sh`) at 8-aligned AND unaligned sizes (the
unaligned legs cover the 2026-09-25 defect table: 65x64..100x96).
Monochrome qp0 inter also refuses — no inter WHT residual path exists
for it yet.

**The guarantee is different from the still one, and the difference is the
point.** Still images are byte-identical to C. Video is verified against a
DECODER — the encoder's own reconstruction must equal `aomdec`'s, frame for
frame — because that is the property a wrong stream actually violates, and
because the port's inter search does not track C's byte-for-byte on all
content. Both claims are measured below; neither is inferred from the other.

| Feature | Status | Evidence / limit |
|---|---|---|
| Inter frame coding, low-delay P, 8-bit, presets -1..13 | **Validated** | `video_selfcheck_gate.sh` — 270/270 cells (six derf clips x qp {20,40,55} x presets -1..13), all 8 frames of each byte-identical to `aomdec`'s reconstruction; presets -1..5 also clean at 128x128. The preset-6 floor came off on 2026-09-15 when the OBMC neighbour-prediction stale-cache fix swept the ladder — the drift the 2026-09-11 measurement recorded below preset 6 was that cache serving one frame's neighbour predictions to the next |
| 10-bit inter video | **Validated** | `bd10_video_selfcheck_gate.sh` — 396/396 cells (six derf clips x qp {20,40,55} x presets -1..13 at 256x256 + -1..5 at 128x128), all 8 frames byte-identical to `aomdec`'s reconstruction, 2026-09-18. Bitstream byte-identical to C on the 2-frame gate (`bd10_video_gate.sh` 24/24) via the `hbd_md = 2` MDS3 mirror. AVIF animation still codes 10-bit all-intra — a `animation_keyframes` policy, not a correctness fallback |
| Byte-identity to C on inter frames | **Partial** | `inter_byte_gate.sh` 108/108 on its curated grid. On the 96-cell frontier grid at frames=4 (MEASURED 2026-09-11): f0 95, f1 95, f2 60, f3 58 identical. The chain gap concentrates in 72x72 (a partial superblock — 17 of 24 differ at f2) and `gradient` content (19 of 24); `uniform` is 24/24 on every frame |
| Real-video inter (derf clips) | **Validated** | `real_video_inter_gate.sh` 24/24 against a pinned per-cell table |
| Decoder conformance of inter streams | **Validated** | `inter_decode_gate.sh`; the warped/global-motion/OBMC gates below each compare RECON against dav1d, which is stronger than parsing |
| **Global motion** | **Validated** | `global_motion_gate.sh` — recon byte-identical to dav1d on every frame; anti-vacuity: fails if no cell fits a non-identity model |
| **Warped motion** | **Validated** | `warped_motion_gate.sh` 8/8 — selects it where C does, recon matches dav1d. MDS1 MV refinement wired |
| **OBMC** | **Validated** | `obmc_gate.sh` 6/6 — selects it where C does (22 % of blocks at preset 0), recon matches dav1d. MD-stage MV refinement wired; the injection-time one (preset MR only) is not |
| Interpolation-filter search | **Validated** | `ifs_join_gate.sh` |
| Motion estimation / MVP | **Validated** | `inter_me_join_gate.sh`, `fctx_gate.sh` |
| Sub-8 inter chroma (`inter_chroma_4xn_pred`) | **Supported** | Ported 2026-09-10; covered by the inter recon gates, no isolating gate |
| Compound / bipred | **Validated** | two-reference prediction wired end to end (`predict_inter_yuv_compound`, `allow_bipred`, skip-mode signalling); compound blocks code where C enables them and the video gates' decoder comparison covers them |
| Masked compound (diffwtd/wedge) / inter-intra | **Validated** | Search + prediction + packing wired end to end (`inter_intra_search`, `calc_pred_masked_compound`, `search_compound_diff_wedge`, `predict_inter_yuv_compound_md` incl. per-ref warp + distwtd, `IiPreds` precompute, IFS/MDS3 rebuild). `tools/inter_intra_masked_census.sh` (local census; the CI video selfcheck matrices cover masked compound and inter-intra on every preset) — 44 inter-intra and 138 compound coded blocks (incl. COMPOUND_WEDGE + COMPOUND_DIFFWTD) over 3 real-video cells at preset 0, every frame recon-identical to `aomdec` |
| Hierarchical (random-access) GOP | **Validated (decoder); byte-identical to C on unambiguous synthetic cells** | `ra_selfcheck_gate.sh` — 11/11 cells at 256x256 p6 q40 across hierarchical_levels 1..5, complete mini-GOPs plus trailing partial windows: every display frame's reconstruction byte-identical to `aomdec`, with a hidden-frame (`show_existing`) anti-vacuity pin. Byte-identity vs C (`aq_mode 0`): measured 2026-09-24 — `uniform`/`screen` streams byte-identical end-to-end at hier 1..5 incl. TU batching, `show_existing` OBUs and the reordered CDF chain; real video keeps the generic inter envelope (docs/IDENTITY-STATUS.md §2026-09-24) |
| Temporal filtering | **Validated (decoder)** | Live under random access: `derive_tf_params`/`tf_params_per_type`, TF-window assembly (`calc_ahd`, noise carry), the full subpel-ladder driver, and filtered-source substitution into the encode + decimated PA refs. Key frames take C's delayed-intra path — held until the next buffer is available, filtered with `tf_params_per_type[0]` against future POC-matched members, emitted ahead of that window. Covered by `ra_selfcheck_gate.sh` (TF is on at these presets) and the `tf_traced`/`c_parity_port_tf_pred` unit tests. BD-rate vs C's own RA+TF output on the 2026-09-24 sweep (pd-derf-720p 256x256, p6, qp {25,40,55}, hier 3, one complete GOP): johnny +0.37%, vidyo4 -0.03%, fourpeople +0.55% |
| Scene change / adaptive GOP | **Not supported** | `port_picstruct.rs`, ~85 of 119 items unwired |
| CBR rate control, low delay | **Validated (decoder); not byte-identical to C** | Accepted under low delay (C's own envelope; refused under random access), with `aq_mode` 2 as C requires. `tools/rc_tpl_gate.sh`: recon == `aomdec` == `dav1d` on every frame, and the target reaches the rate control; against mainline C every measured cell (0/34, 2026-09-26) differs from the KEY frame on, where C spends more bits |
| VBR rate control | **Not supported** | Refused at the API: the two-pass arm needs first-pass statistics, and firstpass.c is not ported; use CQP, CRF or low-delay CBR |
| TPL (random access, `aq_mode` 2) | **Validated (decoder); byte-identical to C on 5 of 8 measured cells** | C's default TPL-gated per-SB delta-q under random access. `tools/rc_tpl_gate.sh` pins each cell's C verdict and requires recon == `aomdec` == `dav1d` and a stream different from `aq_mode` 0 on both sides |
| `aq_mode != 0`, TPL r0 | **Not supported** | TPL is structurally off; `use_ref_frame_mvs` at `mfmv_level >= 2` refuses |
| QP 0 (coded-lossless) on inter | **Validated, 8-bit 4:2:0** | Real inter-coded blocks + WHT residuals; `tools/qp0_inter_gate.sh` 7/7 — every frame byte-identical to source in `aomdec`, presets {0,6,13}, sb64+sb128, with an inter-usage anti-vacuity leg. 10-bit and 4:4:4 qp0 inter still refuse |
| 10-bit OBMC | **Not supported** | `bd10_tree_supported` drops such a frame back to the 8-bit output rather than miscoding it |
| Monochrome inter | **Validated** | `tools/mono_inter_gate.sh` — encoder recon == `aomdec` == `dav1d`, all frames byte-identical across {diag,screen,gradient} content x {64x64..256x128} x presets {0,6,8,13} under a 13-px-per-frame shift, plus the unaligned defect table (65x64, 64x67, 65x67, 66x66, 70x64, 64x70, 96x100, 100x96, a 64x65 control and a 6-frame unaligned chain), sb64+sb128, bd10 legs and a real-clip leg (fourpeople), with anti-vacuity legs requiring real inter blocks and nonzero MVs. The earlier mono streams both decoders rejected were produced before the format-agnostic inter correctness landings (write-time `overlappable_neighbors`/`num_proj_ref`, recon-only eob preservation, OBMC on `SimpleTranslation`). Mono qp0 inter refuses (no inter WHT residual arm); a mono animation that hits that refusal is coded all-intra |
| **4:4:4 chroma, 8-bit key/inter & native 10-bit Ratchet stills** | **Validated** | Mainline C refuses non-4:2:0 (`enc_settings.c:542`); Ratchet C accepts 4:4:4 (`enc_settings.c:548-558`, forcing `sb_size 64` at `enc_handle.c:4220-4222`) with IntraBC disabled by derivation. Envelope: `sb_size 64` (derived `sb_size` clamps to 64; explicit `with_sb_size(128)` overrides refuse), no superres, 8-bit key/inter (legacy Mainline 4:4:4 keeps chroma loop filters off) plus native 10-bit Ratchet stills (`hbd_mds != 0`, `preset <= 9` or coded-lossless QP 0); Mainline 10-bit 4:4:4, Ratchet 10-bit 4:4:4 video, `hbd_mds = 0`, raw lossy `preset > 9`, explicit SB128, and superres refuse. Explicit `SvtParity` limits lossy native 10-bit 4:4:4 to M8 because some M9 inputs differ in bytes from Ratchet C. Ratchet High Profile 8/10-bit stills: `tools/ratchet_444_still_gate.sh` (18/18 C byte-identical and `recon == aomdec == dav1d`, run in CI shard 1; monotonic `zenmetrics` scores validated locally via `--iqa`). Legacy 8-bit stills: byte-identical to `aomdec` AND `dav1d` on 10/10 cells (36..200 px, qp 0/20/30/35/45, incl. coded-lossless). 8-bit inter (non-funnel arm: luma-ME MV + motion-compensated chroma prediction, no `uv_mode`): byte-identical to `aomdec` on 45/45 matrix cells (dup/rand/shift × 64x64..256x128 × p{0,6,13}) + 4/4 moving-content + 6/6 inter-chain frames, all planes — `tools/chroma_444_inter_gate.sh` (local gate) over `examples/probe_444*.rs`. RD quality measured locally (`tools/rd_ext_sweep.sh`, local RD sweep, SSIMULACRA2 + per-plane PSNR vs `aomenc --i444 --profile=1`) — 396 cells, 0 failures, monotonic RD everywhere; chroma earns its bits (U/V PSNR +1.3..+15.3 dB vs own 4:2:0 at matched qp); frontier x1.74 vs libaom vs the 4:2:0 baseline's x1.46 |

### Outside the envelope by design

4:2:2 and 12-bit are rejected by C SVT v4.3.1 itself, so they are not missing
translations — they are alternate-backend work. 4:2:2, 12-bit and fractional
adaptive effort are all rejected at the API.

### How to read a "Validated" row

Every CI gate named above runs in `.github/workflows/rust-gates.yml`
(local-only gates, `--iqa` (`zenmetrics`), and RD sweeps are marked explicitly
in their rows) and asserts one of two things: **byte-identity with the C
reference**, or, where
the port deliberately diverges from C's search, **reconstruction identical to
an independent decoder** (dav1d/aomdec). The second is not weaker for the
tools it covers — a motion-mode blend depends on neighbour state that is never
re-transmitted, so only a decoder comparison can catch a wrong derivation.
Gates that could pass vacuously carry an explicit anti-vacuity check and fail
if they measured nothing.

## Use

Add `zenav1-svt` to your `Cargo.toml` (enable `avif-container` for AVIF container output or `zencodec` for codec-trait integration):

```toml
[dependencies]
zenav1-svt = "0.2"
```

```rust
use zenav1_svt::avif::AvifEncoder;
let pixels = vec![128u8; 16 * 16];
let encoded = AvifEncoder::new().with_quality(80.0).with_speed(6)
    .encode_y8(&pixels, 16, 16, 16).unwrap();
// encoded.data() borrows the raw AV1 OBU sequence.
```

Or encode a `zenpixels 0.6` `PlanarView` directly — configure `with_chroma_subsampling` and `with_bit_depth` to match the view (defaults are 8-bit 4:2:0; monochrome 1-plane views auto-detect):

```rust,no_run
use zenav1_svt::avif::{AvifEncoder, ChromaSubsampling, SvtReference};
use zenav1_svt::zenpixels::PlanarView;

# fn encode_444_10bit(view: &PlanarView<'_>) -> Result<Vec<u8>, zenav1_svt::At<zenav1_svt::avif::EncodeError>> {
let encoded = AvifEncoder::new()
    .with_reference(SvtReference::Ratchet)
    .with_chroma_subsampling(ChromaSubsampling::Yuv444)
    .with_bit_depth(10)
    .with_quality(75.0)
    .encode_planar(view)?;
Ok(encoded.into_data())
# }
```

Use `encode_rgba` or `encode_pixels` with `avif-container` for packed stills
with optional lossless alpha. The same feature adds inter-coded animated AVIF muxing
(falling back to all-intra for 10-bit, lossless, or monochrome QP 0 inputs).
Raw native-u16 inputs are available through `AvifEncoder::encode_planar` and
`EncodePipeline`'s HBD methods; do not infer a Gray16 `zenavif` entry point
from that raw support.

## Develop

Read [the working guide](rust/docs/WORKING-ON-THIS.md) and [Rust rules](rust/CLAUDE.md).
From `rust/`, run `cargo nextest run --workspace --locked` under the shared
heavy-job wrapper. C-oracle tests need the `reference/svt-av1` submodule and
C build tools; product consumers do not. Mainline and HDR oracle builds are
owned by the dev-only `zenav1-svt-cref` build script. Fresh-machine timing and
portability acceptance remains tracked in issue #4.

[Package/source map](PORTING.md) · [full policy goal](ENCODER-POLICY-GOAL.md) ·
[documentation index and historical records](rust/docs/DOCUMENTATION-INDEX.md).

## Production Supply Chain

The workspace's product crates handle encoding and pixel interchange with
`zenav1-svt-types`, `zenav1-svt-dsp`, `zenav1-svt-encoder`, and `zenpixels`.
`archmage` and `magetypes` provide safe SIMD dispatch. `enough`,
`almost-enough`, `how-far`, and `whereat` provide cooperative cancellation,
progress pulses, and error locations. The optional `zencodec` and `zenavif-serialize` dependencies provide
shared still parameters and AVIF animation muxing.

The encoder also uses `bytemuck` for checked byte conversion and `smallvec`
for stack-backed temporaries. The optional serializer uses `arrayvec` for
fixed-capacity buffers. The C reference encoder and decoder oracles run in
development and tests.

## License & Support
**Imazen-Supported:** Tier 1 — Core Production · **API (Semver):** Evolving

Sustainably maintained by [Imazen](https://www.imazen.io). Our business, for the last 15 years, has been entirely focused on providing reliable OSS libraries, tools, and imaging servers to developers. Your support, through commercial licenses and support plans, enables this.

Dual-licensed under a [commercial permissive license](https://github.com/imazen/zenav1-svt/blob/main/LICENSE-COMMERCIAL) or [AGPL-3.0](https://github.com/imazen/zenav1-svt/blob/main/LICENSE-AGPL3):

- **Commercial permissive — All Products Pack ($1+):** For as little as $1 (startup/OSS tiers, sliding scale by org size, 40% off for charities), buy a permissive-style (Apache-ish) license to use **ALL** of our products — every `zen*` crate, [Imageflow](https://github.com/imazen/imageflow), and [ImageResizer](https://github.com/imazen/resizer) — in closed-source and SaaS projects with no source-sharing requirement. [Pricing & 60-day free trial →](https://www.imazen.io/pricing)
- **AGPL-3.0:** Free for open use; requires sharing source if you distribute or serve over a network/SaaS.

The Rust port (`rust/`, and everything outside the submodule) is dual-licensed
under **AGPL-3.0-only OR a commercial license** — the standard Imazen "zen" model
(same as `zenavif` et al.): [LICENSE-AGPL3](https://github.com/imazen/zenav1-svt/blob/main/LICENSE-AGPL3) /
[LICENSE-COMMERCIAL](https://github.com/imazen/zenav1-svt/blob/main/LICENSE-COMMERCIAL). Use it under the AGPL, or
[contact Imazen](https://imazen.io) for a commercial license.

**If someone covers Imazen's 2026 AI + server costs, we'll release the port
under MIT or the original upstream license.**

The SVT-AV1 **C tree** (the `reference/svt-av1` submodule) keeps its upstream
licensing: BSD-3-Clause-Clear plus the Alliance for Open Media Patent License
1.0 — see `LICENSE.md` / `PATENTS.md` *inside the submodule*. The Rust port is
a derivative work of that BSD-licensed C source; its upstream attribution and
patent terms are preserved, and relicensing the derivative is permitted by
BSD-3-Clause-Clear.

## Acknowledgments

- [SVT-AV1](https://gitlab.com/AOMediaCodec/SVT-AV1) (Intel / Alliance for Open
  Media) — the battle-tested C encoder this port is built on
- [svt-av1-hdr](https://github.com/juliobbv-p/svt-av1-hdr) (juliobbv-p) — the
  perceptual/HDR feature set ported in fork mode
- [rav1d](https://github.com/memorysafety/rav1d) — safe Rust AV1 decoder
- [archmage](https://github.com/imazen/archmage) — safe SIMD dispatch via CPU
  feature tokens

## Part of the Imazen Ecosystem

| | |
|:--|:--|
| **Codecs** ¹ | [zenjpeg] · [zenpng] · [zenwebp] · [zengif] · [zenavif] · [zenjxl] · [zenjxl-decoder] · [jxl-encoder] · [zenbitmaps] · [zentiff] · [ultrahdr] |
| Internals & compression | [rav1d-safe] · [zenavif-parse] · [zenavif-serialize] · **zenav1-svt** · [zenflate] · [zenzstd] · [zenhash] |
| Processing & color | [zenresize] · [zenquant] · [zenblend] · [zenfilters] · [zensally] · [zentone] · [zenpixels] · [zenpixels-convert] · [linear-srgb] · [garb] · [zenyuv] · [lcms] |
| Pipeline, metrics & ML | [zenpipe] · [zencodec] · [zencodecs] · [zenlayout] · [zennode] · [zenwasm] · [zensim] · [zensim-regress] · [fast-ssim2] · [butteraugli] · [zenanalyze] · [zenpredict] · [zenpicker] · [zenanalyze-api] · [imazen-26] |
| Rust foundations | [archmage] · [magetypes] · [magemath] · [enough] · [how-far] · [how-far-really] · [whereat] · [zenbench] · [winarm-cpufeatures] · [cargo-copter] · [cargo-read] |
| Products & catalog | [Imageflow] ([.NET][imageflow-dotnet] · [Node][imageflow-node] · [Go][imageflow-go]) · [Imageflow Server] · [ImageResizer] (C#) · [All 80+ crates & support tiers](https://www.imazen.io/open-source) · [All Products Pack](https://www.imazen.io/pricing) |

<sub>¹ 100% safe, pure-Rust codecs</sub>

[Imazen Open Source](https://www.imazen.io/open-source) · [All Products Pack ($1+)](https://www.imazen.io/pricing) · [@imazen](https://github.com/imazen) · [@lilith](https://github.com/lilith) · [lib.rs/~lilith](https://lib.rs/~lilith)

[zenjpeg]: https://github.com/imazen/zenjpeg
[zenpng]: https://github.com/imazen/zenpng
[zenwebp]: https://github.com/imazen/zenwebp
[zengif]: https://github.com/imazen/zengif
[zenavif]: https://github.com/imazen/zenavif
[zenjxl]: https://github.com/imazen/zenjxl
[zenjxl-decoder]: https://github.com/imazen/zenjxl-decoder
[jxl-encoder]: https://github.com/imazen/jxl-encoder
[zenbitmaps]: https://github.com/imazen/zenbitmaps
[zentiff]: https://github.com/imazen/zenextras
[ultrahdr]: https://github.com/imazen/ultrahdr
[rav1d-safe]: https://github.com/imazen/rav1d-safe
[zenavif-parse]: https://github.com/imazen/zenavif
[zenavif-serialize]: https://github.com/imazen/zenavif
[zenflate]: https://github.com/imazen/zenflate
[zenzstd]: https://github.com/imazen/zenzstd
[zenhash]: https://github.com/imazen/zenhash
[zenresize]: https://github.com/imazen/zenresize
[zenquant]: https://github.com/imazen/zenquant
[zenblend]: https://github.com/imazen/zenblend
[zenfilters]: https://github.com/imazen/zenpipe
[zensally]: https://github.com/imazen/zensally
[zentone]: https://github.com/imazen/zentone
[zenpixels]: https://github.com/imazen/zenpixels
[zenpixels-convert]: https://github.com/imazen/zenpixels
[linear-srgb]: https://github.com/imazen/linear-srgb
[garb]: https://github.com/imazen/garb
[zenyuv]: https://github.com/imazen/zenjpeg
[lcms]: https://github.com/imazen/lcms
[zenpipe]: https://github.com/imazen/zenpipe
[zencodec]: https://github.com/imazen/zencodec
[zencodecs]: https://github.com/imazen/zenpipe
[zenlayout]: https://github.com/imazen/zenpipe
[zennode]: https://github.com/imazen/zennode
[zenwasm]: https://github.com/imazen/zenwasm
[zensim]: https://github.com/imazen/zensim
[zensim-regress]: https://github.com/imazen/zensim
[fast-ssim2]: https://github.com/imazen/fast-ssim2
[butteraugli]: https://github.com/imazen/butteraugli
[zenanalyze]: https://github.com/imazen/zenanalyze
[zenpredict]: https://github.com/imazen/zenanalyze
[zenpicker]: https://github.com/imazen/zenanalyze
[zenanalyze-api]: https://github.com/imazen/zenanalyze
[imazen-26]: https://github.com/imazen/imazen-26
[archmage]: https://github.com/imazen/archmage
[magetypes]: https://github.com/imazen/archmage
[magemath]: https://github.com/imazen/archmage
[enough]: https://github.com/imazen/enough
[how-far]: https://github.com/imazen/how-far
[how-far-really]: https://github.com/imazen/how-far
[whereat]: https://github.com/lilith/whereat
[zenbench]: https://github.com/imazen/zenbench
[winarm-cpufeatures]: https://github.com/imazen/winarm-cpufeatures
[cargo-copter]: https://github.com/imazen/cargo-copter
[cargo-read]: https://github.com/imazen/cargo-read
[Imageflow]: https://github.com/imazen/imageflow
[Imageflow Server]: https://github.com/imazen/imageflow-dotnet-server
[ImageResizer]: https://github.com/imazen/resizer
[imageflow-dotnet]: https://github.com/imazen/imageflow-dotnet
[imageflow-node]: https://github.com/imazen/imageflow-node
[imageflow-go]: https://github.com/imazen/imageflow-go
