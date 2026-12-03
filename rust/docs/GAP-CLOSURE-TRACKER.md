# Gap Closure Tracker — `SVT-AV1 v4.3.1` & `SVT-AV1-HDR v4.3.1 "Ratchet"`

Live tracker for closing every remaining C parity, capability, and SIMD gap in `zenav1-svt`.
**Priority order:** **Phase 1: Stills first (`S1`–`S7`)**, followed by **Phase 2: Video/Inter & Rate Control (`V1`–`V6`)**, followed by **Phase 3: SIMD `incant!` tiers (`P1`)**.

IQA evaluations across still tunes and bit depths use [`zenmetrics`](file:///home/lilith/work/zen/zenmetrics/README.md) `master` (`afcf16efa20838c914bb46977ff5d8ff47517320`, `zenmetrics-cli 0.6.0 --features nr`, built in `$HOME/tmp/zenmetrics-main-snap` via `scripts/ci/export-snapshot.py` + `ci/sibling-pins.tsv` without mutating any dev checkout). Harnesses invoke scalar score-only `zenmetrics compare --display-model standard_fhd` outputs (`vmaf`, `vmaf-neg`, `vmaf-4k`, `vmaf-v1`, `cambi`, `ssim2`, `zensim`, `butteraugli`, `dssim`, `cvvdp`, `ciede2000`, `flip`, `psnrhvs`, `psnrhvs-daala`, `msssim`, `msssim-libvmaf`, `fsim`, `vif`, `gmsd`, `haarpsi`, `mdctpsnr`, `psnr-ycbcr611`, `psnr-cb`, `psnr-cr`) — spatial maps remain off by default.

---

## Live Wave & Lane Status

| ID | Gap | Scope | Target / Gate | Owner Lane | Workspace / Tab | Current Status |
|---|---|---|---|---|---|---|
| **S1** | Ratchet 4:2:0 still grid (`70/288 -> 288/288`) | `bd8 144/144`, `bd10 144/144` on private `main` | `tools/still_grid_gate.sh ratchet` | `svt-s1-sol-1202` | `zenav1-svt--ratchet-stills` | **LANDED (`288/288` on private `main`)** |
| **S2** | Ratchet QM-PSNR (`aee5bd370`) + `dist_facade` | Transform search, video winner spatial recompute, RDOQ, `full_distortion32` | `tools/still_knobs_iqa_gate.sh --leg qmpsnr` + `cparity_ratchet` | `svt-ratchet-stills-v2` | `zenav1-svt--ratchet-stills` | **LANDED (`3/3 PASS` byte-identical: `490B`, `499B`, `813B`)** |
| **S3** | Ratchet `QP 0` coded-lossless stills (`47b7f021c`) | Safe `delta_q=0`, `md_skip_blk=0`, `lpd1=0` at qp0 | `tools/ratchet_lossless_still_gate.sh` | `svt-ratchet-stills` | `zenav1-svt--ratchet-stills` | **LANDED** (`40/40 PASS`, tune-6 CDEF decode OK) |
| **S4** | Research presets `-3` (`ENC_MRS`) & `-2` (`ENC_MRP`) | Widen `NativePreset` `-3..=13`, per-ref bounds | `tools/still_knobs_iqa_gate.sh --leg presets` | `svt-still-knobs-444` | `zenav1-svt--still-knobs-444` | **LANDED** (`presets` 2/2, `288/288` mainline) |
| **S5** | `luminance_qp_bias`, explicit `hbd_mds`, raw `OBU_METADATA` | `rc_crf_cqp.c:515-522`, `hbd_mds 0/1/2`, `metadata.rs` | `tools/still_knobs_iqa_gate.sh --leg luma-hbd` + OBU/hbd_mds tests | `svt-still-knobs-444` | `zenav1-svt--still-knobs-444` | **LANDED** (`luminance_qp_bias`, raw `OBU_METADATA`, & explicit `hbd_mds` `0/1/2` control/validation wired; Ratchet 10-bit `luma-hbd` strict parity gated on `S1` `30e2e5efe`/`8dd708449` in `svt-ratchet-stills`) |
| **S6** | `--tune 5` (`TUNE_VMAF`) + `SvtTune::FilmGrain` + `zenmetrics` VMAF suite | Wire `port_tune_vmaf.rs`, `rc_crf_cqp.c:556-592`, RA/still policy | `tools/still_knobs_iqa_gate.sh --leg vmaf` & `--leg iqa` | `svt-still-knobs-444` | `zenav1-svt--still-knobs-444` | **LANDED** (`--leg vmaf` `1/1` byte-identical `8571B`; `--leg iqa` `iqa_fail=0` across 24 `zenmetrics` metrics) |
| **S7** | Ratchet High Profile `YUV444` 8/10-bit stills (`87c311a86`, `eb4354d81`) | 4:4:4 chroma geometry, DLF/CDEF/LR, 10b 4:4:4, IQ/MS-SSIM 4:4:4 | `tools/ratchet_444_still_gate.sh --iqa` | `svt-still-knobs-444` | `zenav1-svt--still-knobs-444` | **LANDED (`14/14` C-exact + 3-way recon + `<=16.353 ms` cancel on private `main`)** |
| **V1** | Ratchet `c_parity_setup_ref_mv_list_inter` & `calc_qindex_rc` | `temporal_mv.h` / `6b9bc0b94` MV reuse + RC pin (`871 -> 874/874`) | `tools/cparity_ratchet.sh ratchet` | `wip/neon-integration` | `zenav1-svt--still-knobs-444` | **LANDED (`874/874` passed, `0` failing, `0` pinned divergent on Ratchet via `tools/cparity_ratchet.sh ratchet`)** |
| **V2** | Mainline inter video parity (`298/540 -> 540/540`) | `TU1..TU7` inter signalling/residual + p-1 video IFS (`mds_do_ifs`) | `tools/video_census_gate.sh` | Wave 2 | `—` | Planned |
| **V3** | 2-pass VBR (`firstpass.c` + `pass2_strategy.c`), AQ `1`/`3`, `max_hierarchical_levels` | First-pass stats collection, variance/complexity AQ, RTC MG resizing | `tools/rc_tpl_gate.sh` + VBR/AQ gates | Wave 2 | `—` | Planned |
| **V4** | Scene-change / adaptive GOP (`port_picstruct.rs`), S-frames, ROI, resize, overlays | ~85/119 `picstruct` items + `frame_scale_evts` + `resize.c` | New video/GOP feature gates | Wave 2 | `—` | Planned |
| **V5** | Inter superres, SB128 non-split root, 10-bit OBMC, QP0 10b/444/mono inter | `sb128_geom` wiring, HBD OBMC, ref-geometry rescaled inter | `superres` / `sb128` / `qp0` inter gates | Wave 3 | `—` | Planned |
| **V6** | TPL `mfmv_level >= 2` (`r0` header), Low-delay CBR (`0/34`), RA TPL (`5/8`) | `rc_tpl_gate.sh` C-parity closure + Dolby Vision/HDR10+ metadata helper | `tools/rc_tpl_gate.sh` | Wave 3 | `—` | Planned |
| **P1** | SIMD `incant!` tier parity (`23` post-S7 sites -> `0` left in `INCANT-TIER-GAPS.tsv`) | `21` x86 AVX2/AVX-512 tiers + `2` NEON tiers (`23/23` landed) | `python3 tools/review/incant_tiers.py --check` + `just pins` | `wip/neon-integration` | `zenav1-svt--still-knobs-444` | **LANDED (`0` gaps remaining in `INCANT-TIER-GAPS.tsv`; all 23 post-S7 sites closed on private `main`: 21 x86 + 2 NEON)** |

---

## Phase 1: Stills First — Strategy & Exact C Algorithms

### S1 — Ratchet 4:2:0 Still Grid (`288/288` on private `main`)
- **Wave 1 landed (`2026-11-29`, `i265`):** `191/288` identical (`bd8 113/144`, `bd10 78/144`, `+121` promotions, `0` regressions via sharp-tx 10-bit TX search + HBD MD + bd10 encode pass, 8-bit PD0 frame QM, allintra `hbd_md` ladder, delta-q all-skip `8dd708449`, plus `hbd_mds 3/3 PASS`; `luma_qp_bias_50_ra` tracked to Phase 2 Ratchet CRF video rate control). `97/288` remaining (`bd8 31`, `bd10 66`: bd10 luma noise normalization + bypass-adjusted `enc_pass <= M7`, bd8 `p2` split drill, FH-diff bucket).
- **Wave 2 checkpoint (`2026-12-01`):** Aligned 10-bit chroma light RDOQ and luma noise normalization with Ratchet. Active all-intra EncDec uses the signaled per-SB quantization inputs and the picture-based block lambda when applicable. Ratchet reached `213/288` identical (+22 10-bit promotions, zero regressions), and Mainline held `288/288`.
- **Wave 2 partition checkpoint (`2026-12-01`):** The refined-depth scan and PD1 partition search use the planned 10-bit superblock lambda in their supported Ratchet still paths. Tuned leaves retain their picture-based, per-block lambda. Ratchet reached `225/288` identical (+12 10-bit promotions, zero regressions), and Mainline held `288/288`.
- **Wave 2 leaf checkpoint (`2026-12-01`):** The 10-bit Ratchet still leaf funnel consumes the resolved superblock lambda in the supported mode-decision path. Tune-IQ leaves retain their picture-based weighting. Ratchet reached `235/288` identical (+10 10-bit promotions, zero regressions), and Mainline held `288/288`.
- **PD0 4×4 partition-rate checkpoint (`2026-12-01`):** Ratchet omits the PARTITION_NONE rate on square 4×4 leaves. The 10-bit 64×64 photo at QP20, preset 2, now matches the pinned C stream. Ratchet reached `236/288`, and Mainline held `288/288`.
- **Configured-QP transform screen (2026-12-02):** Ratchet all-intra uses the original configured QP for transform SATD screening. The 256×256 Q45 preset 6 photo now matches pinned C at 8 and 10 bits. Ratchet reached `238/288` on private `main` and Mainline held `288/288`.
- **Configured-QP candidate counts (2026-12-02):** Ratchet all-intra scales mode-decision candidate counts and pruning thresholds with the configured QP. Eleven 256×256 photo and gradient cells now byte-match C across 8 and 10 bits. Ratchet reached `249/288` on private `main` and Mainline held `288/288`.
- **10-bit still MDS0 rate lambda (2026-12-02):** Ratchet all-intra fast costs use the resolved superblock lambda for the mode-rate term. Seven 10-bit photo cells now match pinned C. Ratchet reached `256/288` on private `main`, and Mainline held `288/288`.
- **8-bit still chroma trellis (2026-12-02):** Ratchet EncDec uses native chroma coefficient contexts and light RDOQ for sparse low-DC chroma. Three 8-bit preset-2 photos now match pinned C. Ratchet reached `259/288` on private `main`, and Mainline held `288/288`.
- **8-bit luma reconstruction across superblocks (2026-12-02):** Ratchet stills retain the mode-decision predictor edges while the encode pass writes its own luma reconstruction. Three 8-bit preset-2 gradient cells now match pinned C. Ratchet reached `262/288` on private `main`, and Mainline held `288/288`.
- **8-bit intra re-quantization (2026-12-02):** Ratchet EncDec recomputes ordinary intra luma residuals when mode decision finds zero coefficients. The 256×256 Q32/p2 gradient now matches pinned C. Ratchet reached `263/288` on private `main`, and Mainline held `288/288`.
- **Configured-QP fast partitions (2026-12-02):** The fast all-intra partition search and transform-size gate use the configured QP. Eight 8-bit 256×256 photo cells at presets 10 and 13 now match pinned C. Ratchet reached `271/288` on private `main`, and Mainline held `288/288`.
- **Separate chroma prediction canvases (2026-12-02).** Ordinary 8-bit Ratchet all-intra mode decision and the encode pass retain their own chroma reconstruction edges. Four 8-bit preset-2 photo cells now match pinned C. Ratchet reached `275/288` on private `main`, and Mainline held `288/288`.
- **Chroma ownership in the encode pass (2026-12-02).** Only the owning 4:2:0 leaf updates the Ratchet still chroma samples and coefficient neighbors. Three more 8-bit preset-2 photo cells now match pinned C. Ratchet reached `278/288` on private `main`, and Mainline held `288/288`.
- **Native 10-bit luma reuse (2026-12-02).** Ratchet reuses the native still encode pass's luma output and coefficient context. The 128×128 and 256×256 Q32 preset-2 gradients now match pinned C. Ratchet reached `280/288` on private `main`, and Mainline held `288/288`. The accompanying monochrome header fix restored exact decoding of four Ratchet matrix-on stills with aomdec and dav1d.
- **Native 10-bit chroma contexts and trellis rates (2026-12-02).** Ratchet stills adapt chroma coefficient contexts from the native encode pass and use incoming superblock rates for 4×4 and 8×8 chroma trellis decisions. The 128×128 Q20 and 256×256 Q55 preset-2 photos now match pinned C. Ratchet reached `282/288` on private `main` and Mainline held `288/288`. The encode pipeline publishes reconstruction and diagnostics only after the frame succeeds.
- **Native still transform-type and block-skip contexts (2026-12-02).** The selected native tiles carry the luma transform-type and all-plane block-skip contexts into the next superblock's mode decision. The 256×256 Q20 preset-2 10-bit gradient now matches pinned C. Ratchet reached `283/288` on private `main` and Mainline held `288/288`.
- **Native 10-bit rectangular chroma trellis rates (2026-12-02).** Ratchet uses the incoming superblock context and EOB rate bucket for 8×4 and 4×8 chroma transforms. Four 10-bit preset-2 photo cells now match pinned C. Ratchet reached `287/288` on private `main` and Mainline held `288/288`. The 256×256 Q45 preset-2 photo was at 2,313 B against 2,326 B for pinned C. All five changed streams reconstruct exactly with aomdec and dav1d.
- **Native 10-bit 16×16 chroma trellis rates (2026-12-02).** Ratchet uses incoming superblock rates for 16×16 chroma transforms. The last named 256×256 Q45 preset-2 photo now matches pinned C at 2,326 B and reconstructs exactly with aomdec and dav1d. Ratchet and Mainline both pass `288/288` on private `main`.
- **Diagnostic harness:** `tools/ratchet_still_diag.py` (separates `FH_DIFF` vs `TILE_DIFF` and summarizes per `(bd, preset)`).
- **Exact C commits & algorithms (`reference/svt-av1-hdr`):**
  1. **`9ff70375f` ("Generate 10-bit final coefficients without a reconstruction", fixes most of the `140/144` bd10 diffs):**
     In `Source/Lib/Codec/product_coding_loop.c:9566,10134,10215,11285,11393`: when `bit_depth > 8 && bypass_encdec` (`pd_pass == PD_PASS_1`), force `hbd_md = 2`, `need_hbd_comp_mds3 = 1`, `scale_palette = 1` **unconditionally, dropping the `perform_md_recon` guard**, and compute `used_10bit_at_mds3 = (bit_depth > 8 && bypass_encdec && pd_pass == PD_PASS_1)` so `full_lambda` in `update_skip_nsq_based_on_split_rate`, `test_split_partition`, and `test_depth` uses `full_sb_lambda_md[EB_10_BIT_MD]` whenever `bypass_encdec` runs.
     - *Rust sites:* `crates/svtav1-encoder/src/pipeline/tile_walk/{cu.rs,tile_body.rs}`, `leaf_funnel/light.rs`, `leaf_funnel/mds3/*`, `pipeline/bd10_post.rs` (gate behind `SvtReference::Ratchet` so `Mainline431` stays `288/288`).
  2. **`34cd59599` ("Generate the recon read by the sub-depth skip decision"):**
     In `Source/Lib/Codec/product_coding_loop.c`: generate block recon whenever per-quadrant distortion pruning (`sub-depth` / NSQ skip) reads it.
  3. **`8dd708449` ("Optimize delta-q all-skip signaling"):**
     Track `sb.all_skip = true` cleared via `sb.all_skip &= !blk.block_has_coeff` (`coding_loop.c:1680`, `enc_dec_process.c:3140`). In entropy coding (`entropy_coding.c:4988,5133`), when writing the superblock's delta-q index, if `all_skip` is true, emit `reduced_delta_qindex = 0` and leave `prev_qindex[tile_idx]` unchanged!
     - *Rust sites:* `pipeline/block_syntax.rs` / `pipeline/pack_phase.rs` / `entropy/` under `SvtReference::Ratchet`.
  4. **Additional Ratchet MDS0 / AC-bias / Lambda commits:**
     - `587e76f27`: `ac_bias.c` `get_effective_ac_bias_mds0` (`0.05` on I-slices vs `0.3` on SSD MDS0 arm).
     - `68530f3b9` & `00ae0aaa5`: `complex_hvs` SSD-Psy (`<< 4` shift + `get_svt_psy_full_dist`), permitted in `ALL_INTRA`.
     - `8db02c3ab`: `enc_inter_prediction.c` effective `ac_bias` application.
     - `625682681`: ensure `sharp_tx` applies on every tune.
     - `7504506db`: retuned intra lambda RDO values (compare against `port_md_lambda.rs` / `enc_mode_config.c`).

### S2 — Ratchet QM-PSNR (`aee5bd370`, `qm_psnr.h`) & `c_parity_dist_facade`
- **C source:** `reference/svt-av1-hdr/Source/Lib/Codec/{qm_psnr.h, full_loop.c, pic_operators.c, md_config_process.c}`, `Globals/{enc_handle.c, enc_settings.c}`.
- **Algorithm:**
  - `svt_av1_init_qmpsnr_weights()` / `svt_av1_get_qmpsnr_weights(level, plane, tx_size)` precomputes QM-weighted inverse scale tables per quant matrix level and transform size.
  - Under `enable_qmpsnr == 1` (or `enable_qmpsnr == -1` auto when `tune == TUNE_IQ`, resolved in `enc_handle.c` / `md_config_process.c`), `full_loop.c` transform search and RDOQ (`optimize_b`) and `pic_operators.c` (`full_distortion_kernel32(..., const QmVal* qm)`) weight each coefficient squared error by `qm` with C's exact rounding before summation.
- **Rust targets:** `port_qm_psnr` / `qm.rs`, `leaf_funnel/{tx_pipeline.rs, coeff_rate.rs}`, `svtav1-dsp` 32-bit distortion facade, lift refusal in `reference.rs:150`, remove `full_distortion32_facade_matches_c_over_every_mode_pair` from `oracles/divergent/ratchet.txt` (`870 -> 871/873`).
- **Gates:** `tools/cparity_ratchet.sh ratchet`, `tools/still_knobs_iqa_gate.sh --leg qmpsnr`.

### S3 — Ratchet Coded-Lossless `QP 0` Stills (`47b7f021c` + `rc_crf_cqp.c:587-590`)
- **C source:** `reference/svt-av1-hdr/Source/Lib/Codec/{rc_crf_cqp.c:587-590, rc_aq.c:100,143, coding_loop.c:1838, enc_mode_config.c:7300,7348, entropy_coding.c:363, pic_analysis_process.c:1906}` & `Globals/enc_handle.c:3387`.
- **Algorithm:**
  - In `svt_av1_rc_calc_qindex_crf_cqp` (`rc_crf_cqp.c:587-590`), whenever `new_qindex == 0`, force `delta_q_dc[1..2] = 0` and `delta_q_ac[1..2] = 0` so `CodedLossless` (AV1 spec 5.9.2) holds even under Ratchet's CICP/IQ chroma offsets.
  - `variance_adjust_qp` and `rc_init_sb_qindex` exit early when `base_q_idx == 0` with `delta_q_present = 0` and all `sb.qindex = 0`.
  - When `mimic_only_tx_4x4` is active (`coded_lossless`), `lpd1_lvl = 0` and `pd1_lvl_refinement = 0`; transform type is pinned to `(DCT_DCT, TX_4X4)`; `md_skip_blk` is disabled on lossless segments so 10-bit residuals are always recomputed.
- **Rust targets:** `chroma_q.rs` (zero deltas at `base_q_idx == 0` on `Ratchet`), `pipeline/config_check.rs:44` (lift refusal + regenerate `REFUSED-CONFIGS.md`), `pipeline/lpd1.rs`, `leaf_funnel/`.
- **Gate:** `tools/ratchet_lossless_still_gate.sh` (strict `rc=0`, `aomdec == dav1d == rs.yuv`).

### S4 — Research Presets `-3` (`ENC_MRS`) & `-2` (`ENC_MRP`) (`0d5f33645`)
- **Algorithm:** Widen `NativePreset` in `crates/svtav1-encoder/src/speed_config.rs` (`-3..=13`) and `identity_run/main.rs:64`; validate preset floor per reference (`Mainline431`: `-2..=13`, `Ratchet`: `-3..=13`) in `reference.rs` / `config_check.rs`; confirm every `port_enc_mode_config` ladder (`MRS`/`MRP` arms already largely ported) matches C on stills.
- **Gate:** `tools/still_knobs_iqa_gate.sh --leg presets`.

### S5 — `luminance_qp_bias`, Explicit `hbd_mds` (`0/1/2`), & Raw `OBU_METADATA` Wiring
- **`luminance_qp_bias` (`rc_crf_cqp.c:515-522`):**
  `new_qindex += rint(-pow((255 - avg_luma) / (1024.0 / (temporal_layer_index * 4 * (0.01 * luminance_qp_bias))), 0.5) * (new_qindex / 8.0))`, clamped to `[1, MAXQ]` (note `temporal_layer_index == 0` divides by `0.0 -> +inf -> -pow(0, 0.5) = 0`, matching C!). Lift refusal in `reference.rs:153`.
- **Explicit `hbd_mds` (`0/1/2`, `e6d891103`):** propagate `HdrForkConfig.hbd_mds` (`-1` auto, `0` 8-bit MD, `1` 10-bit MD, `2` hybrid MD at MDS3) into `LeafBd10` / `build_inter_md_frame` / `tile_body.rs` and lift refusal in `reference.rs:152`.
- **Raw `OBU_METADATA` (`port_entropy_inter/metadata.rs`):** wire optional HDR CLL / MDCV / ITU-T T.35 `MetadataObu` items on `EncodePipeline` / `AvifEncoder` raw OBU output so raw AV1 streams carry HDR metadata without re-implementing writers.
- **Gate:** `tools/still_knobs_iqa_gate.sh --leg luma-hbd` + unit/roundtrip tests.

### S6 — `--tune 5` (`TUNE_VMAF`), `SvtTune::FilmGrain`, & `zenmetrics` Multi-Metric IQA Suite
- **C algorithm (`enc_settings.c:635,656`, `rc_crf_cqp.c:556-592`, `pic_analysis_process.c:2021`, `port_tune_vmaf.rs`):**
  - `port_tune_vmaf::preprocess_frame` is **already ported** (`c_parity_tune_vmaf.rs` passes against C's exported kernels!). Wire it at full `upscaled_width` before input film-grain/superres/padding on 8-bit color luma (`pipeline/entry.rs`, `pipeline/ra.rs`), saving `vmaf_sharpening_amount`. (10-bit, monochrome, CBR, and `SvtParity` still/all-intra refuse cleanly up front.)
  - In chroma QP derivation (`rc_crf_cqp.c:556-574`, guarded by `new_qindex > 0` on Ratchet `:592`):
    ```c
    norm = vmaf_sharpening_amount / 32768.0f;
    qp_scale = clamp(new_qindex / 128.0f, 0.5f, 2.0f);
    d = base_chroma_offset - (int)(70.0f * qp_scale * norm + 0.5f);
    delta_q_dc/ac[1..2] = clamp(d, -64, 63);
    ```
  - Enforce C's envelope under `SvtParity`: `TUNE_VMAF` only allowed under `RANDOM_ACCESS` + `CRF` (`enc_settings.c:635,656`). Outside `SvtParity` (Zen extension), also permit `SvtTune::Vmaf` on stills/all-intra and measure perceptual trade-offs across `vmaf`, `ssim2`, `zensim`, `butteraugli`, `psnrhvs`, `msssim` via `zenmetrics`.
  - Expose `SvtTune::Vmaf` (when enabled) and `SvtTune::FilmGrain` (`6`, `Ratchet`-only under `SvtParity`).
- **Gate:** `tools/still_knobs_iqa_gate.sh --leg vmaf` & `--leg iqa`.

### S7 — Ratchet High Profile `YUV444` 8/10-Bit Still Byte-Parity (`87c311a86`, `eb4354d81`)
- **C source:** `reference/svt-av1-hdr` commits `87c311a86` ("High profile support") and `eb4354d81` ("Tune IQ/MS-SSIM adjustments for 4:4:4").
- **Algorithm:** Propagate `subsampling_x == 0, subsampling_y == 0` through chroma DLF / CDEF / LR (`loop_filters.rs`, `cdef.rs`, `restoration.rs`), 4:4:4 CfL / `uv_stage` / IntraBC chroma prediction, SB128 4:4:4 geometry, native 10-bit 4:4:4 pipeline (`try_encode_frame_444_hbd`), and Tune IQ 4:4:4 chroma delta-Q (`rc_crf_cqp.c:555-556`).
- **Gate:** `tools/ratchet_444_still_gate.sh --iqa` (`C byte-identical`, `recon == aomdec == dav1d`, monotonic `zenmetrics` scores).

---

## Phase 2 & Phase 3 Backlog (Queued After Phase 1 Stills)
- **V1 (LANDED):** `874/874` Ratchet function parity (`0` pinned divergent in `rust/oracles/divergent/ratchet.txt`), plus `c_parity_generate_av1_mvp_table_symmetric_multi_ref` covering multi-ref symmetric parity on both Mainline and Ratchet (`calc_qindex_rate_control_matches_c` fixed in `rc_vbr_cbr_shims.c`).
- **V2:** Close remaining `242/540` mainline real-video inter `TU1..TU7` divergences in `tools/video_census_gate.sh` (`298/540 -> 540/540`) + preset `-1` video `mds_do_ifs`.
- **V3:** Port `firstpass.c` + `pass2_strategy.c` (2-pass VBR), AQ modes `1`/`3`, and `rc_rtc_cbr.c` (`max_hierarchical_levels > 0`).
- **V4:** Wire `port_picstruct.rs` scene-change/adaptive GOP (~85/119 items), S-frames, ROI maps, `resize.c`, and overlays.
- **V5:** Inter superres, SB128 non-split root (`sb128_geom`), 10-bit OBMC, and QP0 10-bit/mono/444 inter.
- **V6:** TPL `mfmv_level >= 2` (`r0`), Low-delay CBR (`0/34 -> 34/34`), RA TPL (`5/8 -> 8/8`).
- **P1:** Closed all `23` post-S7 `incant!` scalar fallbacks in `rust/docs/INCANT-TIER-GAPS.tsv` (`21` x86 + `2` NEON; `incant_tiers.py --check` = `0 gaps`, `tier_invariance` + native Neoverse-N1 AArch64 `zenbench` verified).
