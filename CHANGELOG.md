# Changelog

All notable changes for `zenav1-svt`, `zenav1-svt-types`, `zenav1-svt-dsp`, and
`zenav1-svt-encoder`.

The pre-v0.1 development diary is archived verbatim at
[rust/docs/history/CHANGELOG-DEV-DIARY-2026.md](rust/docs/history/CHANGELOG-DEV-DIARY-2026.md).

## [Unreleased]

### Fixed
- **Mainline 8-bit 4:4:4 and monochrome quantization-matrix mismatch (`zenav1-svt-encoder`):**
  - Always stamp resolved `qm_levels` onto `CodingQuantCfg` regardless of `HdrFork` mode. Previously `cfg.qm_levels` was only stamped inside `if self.hdr.is_fork()`, so Mainline paths enabling QM (`SvtTune::Iq`, `SvtTune::MsSsim`, or explicit `enable_qm = true`) wrote `using_qmatrix = 1` in the frame header while non-funnel 8-bit luma paths (4:4:4 and monochrome stills) quantized with identity QM (`15`), corrupting luma reconstruction. Output bytes change on those previously corrupted paths; Mainline default PSNR (`qm_levels == [15; 3]`), 4:2:0 funnel stills, and Ratchet fork encodes are unchanged.

### Added
- **Dependency-injected perceptual RDO (`zenpsy` feature on `zenav1-svt`):**
  - Added `zenav1_svt::psy_rdo` (`PsyRdoConfig`, `PsyRdoRequest`, `PsyRdoStats`, `PsyReconFormat`, `PsySteeringPolicy`, `EncodedAvifWithPsy`) and `AvifEncoder::{encode_planar_with_psy_request, encode_planar_with_cues, encode_planar_with_psy, encode_planar_with_patch_rdo}` against `zenpsy-api 0.1.3`.
  - Supports Tier 1 visual-importance cues (`CueEvaluation`), Tier 2 iterative spatial `delta_q` and 16x16 `SsimRdmult` lambda modulation with optional heterogeneous veto enforcement, and Tier 3 post-filter CDEF and loop-restoration refinement via `PreparePatchSession`, `try_patch`, and `StagedPatchSession`.
  - Defaults to `PsyReconFormat::Auto` driven by `Metric::preferred_input_format()` on 8-bit SDR BT.709 color inputs, preserves exact CICP primaries (mapping unmapped/unspecified codes to `Primaries::Unknown` instead of silently relabeling them BT.709) and 10-/12-bit/HDR precision, selects scalar losses via `EvaluationRef::rdo_score()`, and reports per-stage CDEF and LR loss telemetry.
  - Scales PQ (CICP transfer 16) linear RGB conversions to BT.2408 diffuse-white-relative light (`10000/203`, `DiffuseWhite::BT2408`), refuses PQ to `SrgbU8Packed`, and refuses HLG (CICP transfer 18) and unlisted CICP transfer/matrix codes on RGB recon formats (use `PsyReconFormat::NativePlanar` instead).
  - Added `PostFilterRdoRefiner` (call-scoped via `EncodePipeline::try_encode_planar_with_filter_rdo`, preserving `EncodePipeline: Send`) and `RdmultFactorsOverride` hooks on `zenav1-svt-encoder::pipeline::EncodePipeline`.

## [0.2.0] - 2026-12-14

Version `0.2.0` bumps `zenav1-svt`, `zenav1-svt-encoder`, and `zenav1-svt-dsp` for
public API cleanup (`zenav1-svt-types` remains at `0.1.0`).

### Changed
- **HBD CDEF re-export cleanup (`zenav1-svt-dsp`):**
  - Replaced `pub use cdef::*;` in `hbd` with explicit re-export of `cdef_filter_block_hbd`, keeping unimplemented `dc_quant_qtx`, `ac_quant_qtx`, `dc_qlookup_10`, `ac_qlookup_10`, `dc_qlookup_12`, and `ac_qlookup_12` stubs crate-internal.
- **Public API surface tightening (`zenav1-svt-dsp`, `zenav1-svt-encoder`):**
  - Marked `svtav1_dsp::bench`, encoder test/implementation-internal modules (`bd10`, `cdef`, `chroma_q`, `deblock`, `encode_loop`, `entropy`, `inter_mvp`, `leaf_funnel`, `mode_decision`, `motion_est`, `partition`, `port_picstruct`, `port_preanalysis`, `port_tpl`, `quant`, `sc_detect`, `segmentation`), `EncodePipeline::{last_cdef_stats, last_cdef_signaled}`, and `speed_config::{seq_tools_for_preset, seq_tools_video}` `#[doc(hidden)]`, made `film_grain_config::validate_parameters` private and `parameters_equal` `pub(crate)`, and gated `FilmGrainConfig::with_table` strictly behind `#[cfg(feature = "__expert")]` (matching `table()`).
  - Updated workspace internal dependencies to pin `zenav1-svt-dsp = "=0.2.0"` and `zenav1-svt-encoder = "=0.2.0"`, refreshed standalone probe lockfiles (`dct64_probe`, `dr_zone2_probe`), and included `LICENSE-AGPL3` and `LICENSE-COMMERCIAL` in the `zenav1-svt-dsp` crate archive.

## [0.1.1] - 2026-12-14

Version `0.1.1` bumps `zenav1-svt` and `zenav1-svt-encoder` (`zenav1-svt-types`
and `zenav1-svt-dsp` are unchanged since `0.1.0` and remain at `0.1.0`).

### Added
- **Fast decode filter policy (`FastDecode`):**
  - Added `FastDecode` (`Normal`, `Fast`, `Fastest`) to `zenav1_svt::avif` (always available) and `zenav1_svt::pipeline` (requires `__expert`), along with `AvifEncoder::{with_fast_decode, fast_decode}`, `EncodePipeline::with_fast_decode` (requires `__expert`), `SvtEncodeParams::{with_fast_decode, fast_decode}` (requires `zencodec`), and `AvifEncoder::supported_decode_complexities()` (requires `zencodec`).
  - `FastDecode::Fast` disables loop restoration; `FastDecode::Fastest` disables loop restoration, CDEF, and deblocking. Coded-lossless frames continue to bypass in-loop filters independently.
  - Wired `zencodec` `DecodeComplexity` requests in `AvifEncoder::try_with_params` (requires `zencodec`) to resolve directly to `FastDecode` tiers.
- **Borrowed `how-far` pulse progress & screen-detection cancellation:**
  - Re-exported `how_far` at crate root (`zenav1_svt::how_far`) and added `AvifEncoder::encode_planar_with_pulse` (always available) and `AvifEncoder::encode_pixels_with_pulse` (requires `avif-container`) for call-scoped cancellation and progress reporting.
  - Added grid-row stop polling inside screen-content detection (`sc_detect::derive_sc_with_stop` and `sc_detect::sc_aa_collect_counts_with_stop`), and forwarded the active stop token through random-access TPL screen detection (`run_tpl_stage`).

### Changed
- Set `default-features = false, features = ["alloc"]` on `almost-enough` in `rust/Cargo.toml` (`[workspace.dependencies]`, overriding its upstream `std` default), while `zenav1-svt-encoder/std` (and `zenav1-svt`) enable `almost-enough/std` and gate `EncodePipeline::with_timeout`.
- Rebalanced `.github/workflows/rust-gates.yml` across 8 shards with PR run cancellation and hardened `rust/tools/ci_shard_check.py`.

## [0.1.0] - 2026-12-10

### Highlights & Architecture
- Pure safe Rust (`#![forbid(unsafe_code)]`) port of **SVT-AV1 v4.3.1** (`mainline-4.3.1`, default) with opt-in **SVT-AV1-HDR v4.3.1 ("Ratchet")** (`SvtReference::Ratchet`), MSRV 1.98, `no_std + alloc` types crate (`zenav1-svt-types`), with `std`-gated threading/timeout APIs in `zenav1-svt-encoder` (`archmage`/`magetypes` and float math still pull `std` in `zenav1-svt-dsp` and `zenav1-svt-encoder`), and no C dependency in any shipped library crate.
- Error propagation with source-location tracing via `whereat`, fallible large-buffer allocation behind `fallible-alloc`, and cooperative cancellation via `enough`. A shared `how-far` pulse can drive the encoder's stop token.
- SIMD dispatch powered by `archmage` / `magetypes` `0.9.33` with **0** scalar fallback gaps in `INCANT-TIER-GAPS.tsv` and zero `archmage`/`magetypes` exposure in public crate APIs (`me_sad::with_block_sad` / `BlockSadVisitor` visitor abstraction).

### Still Image, Color & AVIF API
- Import the facade as `zenav1_svt`. The frame-by-frame pipeline and raw
  film-grain tables require `__expert`. Fallible facade calls return
  `At<EncodeError>`, with typed errors and source locations.
- `encode_rgba` and `encode_pixels` write still AVIF files with optional
  lossless alpha. `encode_planar_with_stop` and `encode_pixels_with_stop`
  accept borrowed cancellation sources.
- **`zenpixels 0.6` interop (`zenav1_svt::avif::AvifEncoder`, `zenav1_svt::pipeline::EncodePipeline`, `zenav1_svt::rgba`):**
  - Borrowed `PlanarView` / `PixelView` encoding (`encode_planar`, `try_encode_planar`, `encode_animation_planar`, `encode_pixels_animation`) with `Cicp`, `ChromaSubsampling`, `SignalRange`, `BitPacking`, and `AlphaMode` validation.
  - Borrow single-slab Gray8 animation frames at their original row stride. Pack banded input when the encoder needs contiguous storage.
  - Proper CICP handling including `ColorSpace::Gray` matching, `MC_IDENTITY` (sRGB) 4:4:4 enforcement, and omitting zeroed/unverified `AlphaMode::Opaque` tracks.
  - Algebraic `Speed` selector via unified `AvifEncoder::with_speed(impl Into<Speed>)` (`u8`, `NativePreset`, `Effort`, `Speed::{FASTEST,BALANCED,SLOWEST,RESEARCH}`), `with_srgb()`/`with_bt709()` color presets, `speed()`/`quality()`/`bit_depth()`/`lossless()` getters, root `pub use enough`, and public `zenav1_svt::avif::MetadataType`.
  - Resolve still requests and inspect the resulting operating point with published `zencodec 0.2`. Use `AvifEncoder::with_sharpness` to set the native sharpness override.
- **Mainline & Ratchet still parity (`288/288` each):**
  - 8-bit and 10-bit 4:2:0 still grids (`still_grid_gate.sh mainline-4.3.1` `288/288`, `still_grid_gate.sh ratchet` `288/288`), HDR bd10 `64/64`, photo/non-flat/partial-SB/tiles/SB128/superres/screen gates green.
  - **Ratchet High Profile 4:4:4 stills:** 8-bit & native 10-bit `YUV444` support (`AvifEncoder::encode_yuv444`, `encode_planar`, `ratchet_444_still_gate.sh` `14/14` C-exact + 3-way recon).
  - **Ratchet QP 0 coded-lossless stills:** `ratchet_lossless_still_gate.sh` `40/40` C-exact + `aomdec`/`dav1d` verified.
  - **Research presets & quality knobs:** `NativePreset` widened to `-3..=13` (`-1..=13` Mainline, `-3..=13` Ratchet stills), QM-PSNR (`enable_qmpsnr`), `luminance_qp_bias`, explicit `hbd_mds` (`0/1/2`), raw `OBU_METADATA`, `SvtTune::Vmaf` (`--tune 5`), and `SvtTune::FilmGrain`.
- **Animated AVIF (`avif-container` feature):**
  - Animated AVIF (`avif-container` feature): inter-coded color tracks by default (`Keyframes::Every(120)`), including lossy 8-bit monochrome, falling back cleanly to all-intra for 10-bit, coded-lossless, and monochrome QP 0 inputs; alpha tracks stay all-intra. Uses published `zenavif-serialize 0.2.0`.

### Video / Inter Envelope & Post-v0.1 Roadmap
- Decoder-verified low-delay P inter coding (8/10-bit 4:2:0, monochrome, and 8-bit 4:4:4) and hierarchical random-access with temporal filtering (8-bit 4:2:0); Ratchet function-level C parity at **874/874** (`0` pinned divergent).
- Deferred to post-v0.1 (`V2`–`V6` in `rust/docs/GAP-CLOSURE-TRACKER.md`): full mainline video byte-parity (`298/540 -> 540/540`), 2-pass VBR (`firstpass.c`), AQ `1`/`3`, `port_picstruct` scene-change/adaptive GOP, inter superres / 10-bit OBMC / QP0 10-bit+mono+444 inter, and remaining CBR/TPL C parity.

### Packaging & Documentation
- Split large encoder modules (`bd10_reencode`, `tx_pipeline`) into focused submodules (`<= 1,250` lines each).
- Added crates.io metadata, excludes, `[package.metadata.docs.rs]`, per-crate `README.md`s, and marked `svtav1-target` `publish = false`.
- Added `just api-doc` / `just api-doc-check` with committed `< 30 KB` signatures in `rust/docs/public-api/zenav1-svt{,.features}.txt` and made `RUSTDOCFLAGS="-D warnings" cargo doc` clean.

### QUEUED BREAKING CHANGES
- Replaced `SvtReference::{Mainline420, GhostRobot, Hybrid3115}` with `SvtReference::{Mainline431, Ratchet}` (default `Mainline431`).
- Upgraded pixel interop types to `zenpixels 0.6` (`Cicp`, `ChromaSubsampling`, `PlanarView`, `PixelView`, `SignalRange::Narrow`).
- Gated internal subcrate re-exports (`zenav1_svt::{dsp, encoder, entropy, types, tables}`) behind the `__expert` feature and tightened `pub(crate)` visibility on internal parity modules.
- Replaced separate `with_speed` / `with_native_preset` / `with_effort` builders on `AvifEncoder` with one algebraic `with_speed(impl Into<Speed>)` setter (and marked `Speed`, `EncodingPolicy`, `StillSuitability`, `ResolvedStillPolicy` `#[non_exhaustive]`).
- Replaced public archmage-token `svtav1_dsp::me_sad` functions with `BlockSadVisitor` and `with_block_sad` so no SIMD tokens are exposed publicly.
