# Rust SVT-AV1 port

The [root README](../README.md) describes the supported product surface,
reference selection, installation and licensing (including its source-backed
[support table](../README.md#support-status)). Start with [the working guide](docs/WORKING-ON-THIS.md); [CONTEXT-HANDOFF.md](../CONTEXT-HANDOFF.md) routes a question to the document that answers it.

The workspace has **six members**: four publishable libraries (`zenav1-svt`,
`zenav1-svt-encoder`, `zenav1-svt-dsp`, `zenav1-svt-types`), the dev-only
`zenav1-svt-cref` C oracle (`publish = false`), and the `svtav1-target`
research harness (`publish = false`).
Package names and publication flags are authoritative in their manifests;
none of the product libraries needs C to build. The library code forbids unsafe
Rust; SIMD uses `archmage`/`magetypes` 0.9.33 with `0` tier gaps and zero
public SIMD token exposure.

Still encoding supports 8/10-bit 4:2:0, Ratchet High Profile 8/10-bit 4:4:4,
coded-lossless QP 0, monochrome/alpha extensions, and `zenpixels 0.6`
`PlanarView`/`PixelView` interop (including native-u16 pipeline inputs and odd
dimensions). `AvifEncoder` returns OBUs. The `avif-container` animation module
writes inter-coded animated AVIF by default (`Keyframes::Every(120)`), falling
back to all-intra for 10-bit, coded-lossless, or monochrome QP 0 inputs. Unsupported
combinations return errors; the public legacy streaming `Encoder` explicitly
refuses submission, flush and packet retrieval.

Pristine `Mainline431` (`SVT-AV1 v4.3.1`, default) and `Ratchet` (`SVT-AV1-HDR v4.3.1`)
replace legacy `Hybrid3115`/`Mainline420`/`GhostRobot` targets, and strict
`SvtParity` is separate from HDR mode; neutral HDR knobs do not identify a C
source. `NativePreset` supports **−3..=13** (`-1..=13` on `Mainline431`,
`-3..=13` on `Ratchet` stills); effort is checked and bucketed.
The full goal still requires adaptive fractional budgets and calibrated routing.

## Working commands

Use [WORKING-ON-THIS.md](docs/WORKING-ON-THIS.md) for prerequisites, corpus
controls, serialized heavy-job commands and validation scope. The canonical
runner is `cargo nextest run --workspace --locked`; doctests are separate.
Measured 2026-12-03 on `Core Ultra 7 265K`: the workspace nextest suite passed **2,855/2,855**
(+ **3/3** doctests), `mainline-4.3.1` and `ratchet` still grids both passed
**288/288**, `cparity_ratchet.sh` passed **874/874** (`0` divergent), and
`ratchet_444_still_gate.sh` passed **14/14**. Public API snapshots live in
[docs/public-api/zenav1-svt.txt](docs/public-api/zenav1-svt.txt) and
[docs/public-api/zenav1-svt.features.txt](docs/public-api/zenav1-svt.features.txt)
(`just api-doc-check`). The declared MSRV floor is **1.98**, which is what the
aarch64 dotprod intrinsics require.

[Identity status](docs/IDENTITY-STATUS.md) records the four native10 cells,
closed byte-identical on 2026-09-17. [HDR history](docs/HDR-ON-4.2.md) retains feature/kernel evidence, not a
current completeness claim. [The documentation index](docs/DOCUMENTATION-INDEX.md)
separates historical results from live API and handoff documents.

## License

Dual-licensed under **AGPL-3.0-only OR commercial** (permissive commercial
licenses start from $1 at [imazen.io](https://imazen.io)). See
[LICENSE-AGPL3](../LICENSE-AGPL3) and [LICENSE-COMMERCIAL](../LICENSE-COMMERCIAL).
