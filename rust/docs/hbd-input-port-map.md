> **Historical source/campaign reference, classified at handoff `0cbd1279`.**
> For live status use [README.md](../../README.md) (support),
> [IDENTITY-STATUS.md](IDENTITY-STATUS.md) (parity) and
> [PLAN-ORACLES-AND-CLEANUP.md](PLAN-ORACLES-AND-CLEANUP.md) (open work).
> “Current”, “next”, “unported”, line numbers and counts below belong to their
> recorded revisions; they are not current completion claims. Where no source
> or retained artifact was recorded, the measurement is unverified historical
> prose. Preserve it, but do not use it as a merge gate or new performance claim.
> Re-locate code by symbol and the named C reference before changing behavior.

# Native 10-bit input (real u16 source) — port map (issue #6)

**2026-11-30 correction:** native 10-bit 4:4:4 input is now exposed as
`EncodePipeline::try_encode_frame_444_hbd` (full-resolution u16 chroma), and
`identity_run` uses it for `SVT_CHROMA=444 SVTAV1_HBD_SRC=1`. This was the
root cause of the Ratchet `grad_64_b10_q35_p6_t3` MDS0 mismatch: the harness
had been reaching the u8 4:4:4 entry, so the funnel saw `src10 == src8 << 2`
rather than the file's low bits. With the native entry the witness's first
MDS0 rows and emitted OBU are byte-identical to Ratchet C. The chunk records
below predate that entry and still describe the 4:2:0/monochrome landings.

**2026-09-07 correction:** the historical 64-alignment requirement below no
longer describes the implementation. Both native level producers support partial
superblocks. Native monochrome now pads both source representations consistently
and accepts odd dimensions at every preset; its mode decision still uses the
upper 8 bits. The native level pass carries coefficient neighbors with tile
resets and the coded parent partition for directional availability. Native color and alpha are exposed by the animation API; see
[ANIMATED-AVIF-PLAN.md](ANIMATED-AVIF-PLAN.md) for current tests and open work.
The earlier chunk records below describe their original landing state.

**Status: CHUNKS 1 + 2 LANDED 2026-07-24 (35743ebd5, f319ec298); chunk 2b (PQ-shaped code values + a photographic gate) 2026-08-28. Chunk 3 (HDR metadata) open.** The port already processes at
**true 10-bit internally** (the u16 MD/recon path exists — `leaf_funnel.rs:2130`, `pipeline.rs:4862+`),
but **source enters as `u8` and is widened `<< 2` at ~43 sites**, so the low 2 bits of a real
10-bit source are never seen. This map threads *real* u16 source into the existing u16 path.

Contract consumer: **zenavif#33** (lift the SvtRs `bit_depth Ten` rejection once chunks 1–2 land).

## The u8→u16 boundary (where real u16 must replace the widening)

| site | file | what it widens today |
|---|---|---|
| MD funnel RD source | `leaf_funnel.rs:3496-3521` (`Bd10Rd` build) | `y_src10[i] = u16::from(y_src[..]) << shift` (+ u/v) |
| deblock (DLF) search | `pipeline.rs:~1955` | `widen(&encode_input)`, `widen(su)`, `widen(sv)` |
| CDEF search | `pipeline.rs` `cdef_search_still_hbd` caller | source widen for distortion |
| LR (Wiener) search | `pipeline.rs` restoration caller | source widen for distortion |
| recon distortion / SSE | funnel + `pipeline.rs` `svt_full_distortion_kernel16_bits` sites | source vs recon |
| 20 more in `leaf_funnel`, 23 in `pipeline` | grep `<< sh`, `<< 2`, `widen` | — |

## Chunk 1 — LANDED (35743ebd5): entry points + funnel + coded levels at real u16

What actually shipped (wider than the original sketch below — the level
re-encode post-pass turned out to be the site that decides the coded bytes, so
it was threaded too):

- `EncodePipeline::try_encode_frame_420_hbd(&[u16] y,u,v, y_stride)` +
  `try_encode_frame_hbd` (mono). The u16 planes are padded TRUE→ALIGNED
  (`pad_plane_replicate_u16`) into the private `hbd_source` field, which
  `encode_frame_impl` **takes** (never clones) so it cannot leak into a
  following u8 frame; the existing core runs on the MSB-truncated u8 planes.
- `FunnelCtx.src10` (`FunnelSrc10`) — the bd10 MD funnel reads real u16 at
  MDS0 SATD, the MDS1/MDS3 `Bd10Rd` luma **and** chroma inputs, `psq_resid10`,
  and the eff-M9 winner re-encode. One per-leaf `blk_y_src10` now feeds all
  four (each widened inline before); `hadamard_satd_hbd` takes the 10-bit
  block source instead of widening internally.
- `bd10_reencode_luma` / `bd10_reencode_chroma` read the real u16 planes, so
  the **coded levels** carry the low 2 bits.
- **No silent 8-bit fallback.** `hbd_source_consumed()` rejects any config with
  no bd10 consumer (needs 64-aligned dims and either preset ≥ 9 or a
  full-RD-capable preset ≤ 8), and if a runtime-unsupported partition tree
  turns the post-pass off after the fact, the encode returns
  `UnsupportedConfig` rather than emitting the quietly-truncated stream.

The native re-encode now uses the committed 10-bit palette colors and
index map for each luma transform. IntraBC still needs the full-RD path.
A 10-bit 4:2:0 IQ replay recovered 418 distinct previously refused Imazen-26
train operating points, with 63 additional quality aliases after
de-duplicating the M9 wrapper speeds. Every recovered reconstruction
matched libaom 3.15.3's decoded Y, U and V samples exactly.

Gates: `crates/svtav1-encoder/tests/hbd_input_chunk1.rs` 5/5 — EQUIVALENCE
(`widen(u8)` through the hbd entry == the u8 entry byte-for-byte, presets
{6,9} × qp {8,32,55}, plus mono) and WITNESS (a source with non-zero low 2
bits must NOT encode to the truncated stream), plus the rejection cases.
Regression: identity_matrix 54/54, bd10_matrix 36/36, bd10_nonflat 309/309,
bd10_photo 191/191, bd10_recon_parity 13/13 — all byte-identical.

**Remaining band-limit (chunk 2):** the post-filter searches (deblock level,
CDEF strength, Wiener taps) and the recon SSE still read the MSB-truncated u8
planes.

### Original chunk-1 sketch (kept for the site map)

Threads real u16 into the **MD funnel RD only** (the biggest consumer). Post-filters still
widen u8 → chunk-1 real-10-bit source gets real-u16 MD but 8-bit-precision post-filter
distortion (documented band-limit). The `u8` path is byte-unchanged.

1. **Pipeline field** — `pipeline.rs`: add `hbd_source: Option<(Vec<u16>, Vec<u16>, Vec<u16>)>`
   (whole-frame, in the SAME strided layout as `encode_input`).
2. **Entry points** — `pipeline.rs` next to `try_encode_frame_420`:
   - `pub fn try_encode_frame_420_hbd(&mut self, y: &[u16], u: &[u16], v: &[u16], y_stride) -> EncodeResult<Vec<u8>>`
   - `pub fn try_encode_frame_hbd(&mut self, y: &[u16], y_stride) -> EncodeResult<Vec<u8>>` (mono)
   - Store the u16 planes in `hbd_source`; set `encode_input`/chroma = `(v >> shift) as u8`
     (the truncated high bits, for the not-yet-threaded sites); call the existing core.
3. **`FunnelFrame`** — `leaf_funnel.rs:376`: add `pub hbd_y: Option<Vec<u16>>`,
   `pub hbd_u: Option<Vec<u16>>`, `pub hbd_v: Option<Vec<u16>>` (whole-frame).
4. **Populate** — `pipeline.rs:5689` (the `FunnelFrame { .. }` literal): set the three from
   `self.hbd_source` (clone the frame-strided planes; `None` on every u8 path).
5. **Funnel read** — `leaf_funnel.rs:3496-3521`: when `frame.hbd_y.is_some()`, fill
   `y_src10[r*w+c] = frame.hbd_y[y_src_off + r*y_src_stride + c]` (real u16), else the
   existing `u16::from(y_src[..]) << shift`. Same for `u_src10`/`v_src10` via `frame.hbd_u/v`
   at `c_off`.
6. **Gate** (anti-vacuous) — a new `tools`/test:
   - **Equivalence**: `encode_frame_420_hbd(widen(y8) …)` == `encode_frame_420(y8 …)` for
     `widen = |s| (s as u16) << 2`. Proves the threading is correct (identical when the u16
     is just widened u8). MUST pass.
   - **Witness**: a real-10-bit source (low 2 bits set) makes the funnel RD *differ* from the
     truncated-u8 encode (proves the low bits now reach MD). MUST differ.

## Chunk 2 — LANDED (f319ec298): full precision + real-u16 C oracle

The three post-filter searches that still widened `u8 << 2` now read the native
u16 source: the deblock level search's SSE, the CDEF strength search's
distortion, and the Wiener tap search. With chunk 1's MD funnel + level
re-encode, NOTHING on the bd10 path truncates the caller's source.

Oracle: no C-side change was needed — `capture_c_trace` already consumes a
16-bit-LE .yuv at bd10, so `identity_run` gained `SVTAV1_HBD_SRC=1`, which
generates a real 10-bit source (low 2 bits carry a spatial pattern), writes it
to the .yuv the C driver reads, and pushes the same u16 planes through the
port's hbd entry point.

Gate `tools/bd10_hbd_src_gate.sh`: **100/100 cells byte-identical to real C**
(presets {6,8,9,10,13} x qp {8,20,32,40,55} x {64,128} x {uniform,gradient}).
Anti-vacuity is ENFORCED: each cell is also compared against the widened-u8
stream of the same content, and the gate fails if any (content,size,preset)
configuration is vacuous at every qp. MEASURED: qp 55 is vacuous everywhere —
at that quantizer a ±3/1023 perturbation is below the step — which is physics,
not a defect; 20/20 configurations still have a live qp.

### Original chunk-2 scoping (kept for the site map)

Thread `hbd_source` into the remaining sites (deblock/CDEF/LR distortion, recon SSE — the
`pipeline.rs` widen sites) so the low 2 bits survive end-to-end. Then:

- **C oracle**: `capture_c_trace.c` currently writes the C input as `(u8 << shift)`
  (`identity_run.rs:288`). Add a real-u16 source mode (write the actual 10-bit samples) so the
  C reference sees the SAME low bits.
- **Byte-parity gate**: real-10-bit source → port `encode_frame_420_hbd` == C at bd10, across
  the bd10 matrix + a photographic 10-bit corpus (native 10-bit PNG/y4m, not 8-bit widened).

## Chunk 2b — PQ-shaped 10-bit code values (2026-08-28)

Chunk 2's gate proves the caller's low 2 bits survive end-to-end, but its low
bits are a synthetic `(3r + 5c + v) % 4` pattern. Two things that cannot
represent: photographic structure, and a real transfer curve. `identity_run`
gained `SVTAV1_HBD_PQ` for the second: the 8-bit luma is linearized as sRGB,
mapped onto a 1000-nit display, run through the SMPTE ST 2084 (PQ) OETF and
quantized to 10-bit LIMITED range (64..940); chroma is rescaled from 8-bit
limited (16..240) to 10-bit limited (64..960). The low bits are then a
consequence of a nonlinear curve — no `<< 2` produces them — and the
code-value histogram is PQ-shaped, dense in the shadows and sparse in the
highlights, which is what an HDR still hands an encoder.

**Honest scope.** This is a PQ-shaped 10-bit code-value distribution derived
from an 8-bit master, NOT a native HDR capture: highlight detail the 8-bit
master already clipped does not come back. What it tests is the 10-bit SAMPLE
path (u16 entry → MD funnel → coded levels → deblock/CDEF/LR searches) on
realistic code values. CICP is deliberately not varied — in MAINLINE v4.2.0 the
encode is CICP-independent apart from the header bits (the only reads of
`transfer_characteristics` / `color_primaries` are the chroma-q boosts at
rc_crf_cqp.c:573-586, inside `#if SVT_HDR_MODE`), and `capture_c_trace` sets no
CICP either.

Two gates use it:

- **`tools/bd10_hbd_src_gate.sh` PQ tier** — synthetic, therefore corpus-free,
  therefore it RUNS IN CI on the x86-64 reference host. `{64,128}` x qp
  `{8,20,32}` x preset `{6,8,9}`. **18/18 byte-identical**, aarch64 included.
  Preset 6 is in it on purpose: it is the only preset that runs the CDEF
  strength and Wiener LR searches (docs/bd10-port-map.md group E), so it is
  where a 10-bit post-filter precision gap would show.
- **`tools/bd10_hbd_pq_gate.sh`** — real photographic (CID22-512), 5 named
  images x qp `{8,20,32,55}` x preset `{6,8,9}`. NOT in CI: since 2026-09-05
  the `gates` job fetches gb82-sc (screen, 2.9 MB) but not CID22-512 (94 MB),
  which is what this gate needs. **Presets 8 and 9 are 40/40 byte-identical on aarch64.** Preset 6
  carries 12 `uname -m`-scoped aarch64 pins.

**Why those 12 are ISA-scoped rather than recorded as a 10-bit gap.** On this
aarch64 host the C oracle is itself the variable at bd10 on non-flat content —
`bd10_nonflat_gate.sh` is 309/309 in CI and 197/309 locally, and
`bd10_photo_gate.sh` is 53/191 locally including widened-u8 preset-6 cells that
have nothing to do with the low bits. The port side is unchanged (verified
against `bfae1b69` in a sibling workspace) and is dispatch-tier-invariant. The
synthetic PQ tier passing p6 on aarch64 is the discriminator: PQ low bits at p6
are fine, photographic bd10 on this host is not. Full record:
docs/SUSPECTED-C-BUGS.md #9.

## Chunk 3 — HDR static metadata (separate; issue #7, zenavif#33)

Mastering-display (`mdcv`) + content-light (`clli`). Decide port-OBU vs AVIF-box with the
zenavif muxer. CICP (primaries/transfer/matrix) already flows via `with_color_space`.

## Invariants

- `#![forbid(unsafe_code)]`. The `u8` path stays byte-identical (hbd is additive `Option`,
  `None` everywhere today → every existing gate untouched). Chunk 1's equivalence gate is the
  proof. Do NOT truncate the low 2 bits anywhere on the hbd path past chunk 2.
