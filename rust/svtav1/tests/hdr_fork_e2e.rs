//! [SVT_HDR_MODE] fork-mode liveness regressions.
//!
//! These pin that the runtime fork switch and its per-feature knobs are
//! actually reachable end-to-end — a knob whose streams are byte-identical
//! to its disabled form has silently gone dormant (the CodingQuantCfg
//! stamping class of bug). Stream CORRECTNESS for fork mode is gated
//! separately by the aomdec decode gate (`examples/hdr_fork_smoke.rs`
//! header describes the loop; run at presets 2/4/6/8), which cannot run
//! here without the external decoder binary.

use svtav1_encoder::hdr_mode::HdrForkConfig;
use svtav1_encoder::pipeline::EncodePipeline;
use svtav1_encoder::rate_control::{RcConfig, RcMode};

/// Flat top / textured bottom 128x128 — the flat half makes variance boost
/// emit real nonzero per-SB deltas (delta_q_present=1, the sharp-tx gate).
fn content() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (w, h) = (128usize, 128usize);
    let y: Vec<u8> = (0..w * h)
        .map(|i| {
            let (x, yy) = (i % w, i / w);
            if yy < h / 2 {
                100u8
            } else {
                ((x * 3 + yy * 5 + (x * yy) / 64) % 256) as u8
            }
        })
        .collect();
    let cwh = (w / 2) * (h / 2);
    let u: Vec<u8> = (0..cwh).map(|i| ((i % 64) + 96) as u8).collect();
    let v: Vec<u8> = (0..cwh).map(|i| ((i % 96) + 64) as u8).collect();
    (y, u, v)
}

fn encode_with(hdr: Option<HdrForkConfig>, qp: u8, preset: u8) -> Vec<u8> {
    let (y, u, v) = content();
    let mut p = EncodePipeline::new(
        128,
        128,
        preset,
        RcConfig {
            mode: RcMode::Cqp,
            qp,
            ..RcConfig::default()
        },
        4,
        1,
    );
    p.chroma_420 = true;
    if let Some(cfg) = hdr {
        // Fork mode belongs to Ratchet (the default reference is
        // Mainline431, which has no fork mode).
        p.reference = svtav1_encoder::reference::SvtReference::Ratchet;
        p.hdr = cfg;
    }
    p.encode_frame_420(&y, &u, &v, 128)
}

#[test]
fn fork_mode_differs_from_mainline() {
    for (preset, qp) in [(2u8, 20u8), (6, 40)] {
        let main = encode_with(None, qp, preset);
        let fork = encode_with(Some(HdrForkConfig::hdr_fork()), qp, preset);
        assert_ne!(
            main, fork,
            "p{preset} qp{qp}: fork mode produced mainline-identical bytes"
        );
    }
}

#[test]
fn sharp_tx_is_live_in_fork_mode() {
    // sharp_tx=1 zeroes the RDOQ rate weight and disables the trellis
    // eob-shortening on luma whenever per-SB delta-q is present
    // (full_loop.c:1070-1078) — streams must differ from sharp_tx=0.
    for (preset, qp) in [(2u8, 20u8), (6, 40), (6, 55)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.sharp_tx = 1;
        let mut off = HdrForkConfig::hdr_fork();
        off.sharp_tx = 0;
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        assert_ne!(
            a, b,
            "p{preset} qp{qp}: sharp_tx knob is inert (streams identical)"
        );
        // No size-direction assert: rweight=0 keeps more coefficients
        // per txb, but partition/mode RD cascades can still shrink the
        // whole stream (observed once the delta-q qdiff lambda factors
        // landed) — only liveness is a real invariant.
    }
}

#[test]
fn noise_norm_is_live_in_fork_mode() {
    // C applies noise normalization only on the ENCODE pass
    // (full_loop.c:1989, `is_encode_pass`), which exists only without
    // `pic_bypass_encdec` — allintra <= M3. So the knob must change the
    // stream at preset 2 AND leave it untouched at preset 6, where C never
    // runs it (until 2026-09-26 the port normalized at every preset and this
    // test asserted the preset-6 effect C does not have).
    let knob = |strength: u8, qp: u8, preset: u8| {
        let mut c = HdrForkConfig::hdr_fork();
        c.noise_norm_strength = strength;
        encode_with(Some(c), qp, preset)
    };
    assert_ne!(
        knob(4, 40, 2),
        knob(0, 40, 2),
        "p2 qp40: noise_norm_strength knob is inert"
    );
    assert_eq!(
        knob(4, 40, 6),
        knob(0, 40, 6),
        "p6 qp40: noise normalization ran under bypass_encdec, where C never runs it"
    );
}

#[test]
fn qm_is_live_in_fork_mode() {
    // Fork default enable_qm=1 (luma levels 6..10, chroma 8..15): the FH
    // signals using_qmatrix and every quantize path weights per position.
    for (preset, qp) in [(2u8, 20u8), (6, 40)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.enable_qm = true;
        let mut off = HdrForkConfig::hdr_fork();
        off.enable_qm = false;
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        assert_ne!(a, b, "p{preset} qp{qp}: enable_qm knob is inert");
    }
}

#[test]
fn tx_bias_is_live_in_fork_mode() {
    // Non-default fork knob (--tx-bias, default 0): biases the full-loop
    // spatial SSE by mode class + tx size (pic_operators.c facade).
    // With the fork default ac_bias=1.0 the facade's strong mode-class
    // biases are gated off (C requires ac_bias == 0.0) and only the
    // uniform 17/16 small-block scale remains — too weak to flip a
    // decision on every cell. Isolate the knob the way C exposes it:
    // ac_bias=0 activates the class biases.
    let mut flipped = 0;
    for (preset, qp) in [(2u8, 20u8), (2, 40), (6, 20), (6, 40), (6, 55)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.tx_bias = 1;
        on.ac_bias = 0.0;
        let mut off = HdrForkConfig::hdr_fork();
        off.ac_bias = 0.0;
        assert_eq!(off.tx_bias, 0, "fork default must stay 0");
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        if a != b {
            flipped += 1;
        }
    }
    assert!(flipped > 0, "tx_bias knob is inert on all 5 cells");
}

#[test]
fn photon_noise_is_live_in_fork_mode() {
    // --noise N (fork knob, default 0): SH film_grain_params_present + FH
    // film_grain_params with the synthesized table. Streams must differ
    // from noise-off and grow by roughly the table size (~100+ bits).
    #[allow(clippy::single_element_loop)] // a sweep grid that happens to hold one cell today;
    // the loop form keeps the `{preset}`/`{qp}` assert messages and the extension point
    for (preset, qp) in [(6u8, 40u8)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.noise_strength = 12;
        let off = HdrForkConfig::hdr_fork();
        assert_eq!(off.noise_strength, 0, "fork default must stay 0");
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        assert_ne!(a, b, "p{preset} qp{qp}: noise_strength knob is inert");
        assert!(
            a.len() > b.len(),
            "grain table must add bytes ({} <= {})",
            a.len(),
            b.len()
        );
    }
}

#[test]
fn alt_lambda_factors_is_live_in_fork_mode() {
    // Fork default ON: KF frame-type lambda factor 140 vs mainline 150
    // (rd_frame_type_factor_alt, rc_process.c:398) + the per-SB delta-q
    // qdiff stats factor. Must change fork bytes vs the knob off.
    let mut flipped = 0;
    for (preset, qp) in [(2u8, 20u8), (6, 40), (6, 55)] {
        let on = HdrForkConfig::hdr_fork();
        assert!(on.alt_lambda_factors, "fork default must stay ON");
        let mut off = HdrForkConfig::hdr_fork();
        off.alt_lambda_factors = false;
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        if a != b {
            flipped += 1;
        }
    }
    assert!(flipped > 0, "alt_lambda_factors is inert on all 3 cells");
}

#[test]
fn complex_hvs_is_live_in_fork_mode() {
    // Fork knob (default 0): mds0_level 3 — MDS0 fast-loop distortion
    // switches from Hadamard SATD (<<4) to whole-block spatial SSD
    // (fork set_mds0_controls case 3 + fast_loop_core SSD arm).
    let mut flipped = 0;
    for (preset, qp) in [(2u8, 20u8), (6, 40), (6, 55)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.complex_hvs = 1;
        let off = HdrForkConfig::hdr_fork();
        assert_eq!(off.complex_hvs, 0, "fork default must stay 0");
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        if a != b {
            flipped += 1;
        }
    }
    assert!(flipped > 0, "complex_hvs is inert on all 3 cells");
}

#[test]
fn cdef_scaling_is_live_in_fork_mode() {
    // Fork knob (default 15 = neutral): rescales the RDO-searched CDEF
    // strengths (finish_cdef_search, enc_cdef.c:1444). Needs a preset
    // that runs the CDEF search with live filter blocks — preset 2 with
    // the textured half qualifies; low scaling weakens the strengths.
    let mut flipped = 0;
    for (preset, qp) in [(2u8, 20u8), (2, 40), (2, 55)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.cdef_scaling = 4;
        let off = HdrForkConfig::hdr_fork();
        assert_eq!(off.cdef_scaling, 15, "fork default must stay neutral");
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        if a != b {
            flipped += 1;
        }
    }
    assert!(flipped > 0, "cdef_scaling is inert on all 3 cells");
}

#[test]
fn alt_ssim_tuning_is_live_in_fork_mode() {
    // Fork knob (default false): SSIM_LVL_1 at PD_PASS_1 with I-slices
    // included — parallel full_cost_ssim per MDS3 candidate + the two-pass
    // (SSD envelope -> lowest SSIM) winner re-pick.
    let mut flipped = 0;
    for (preset, qp) in [(2u8, 20u8), (6, 40), (6, 55)] {
        let mut on = HdrForkConfig::hdr_fork();
        on.alt_ssim_tuning = true;
        let off = HdrForkConfig::hdr_fork();
        assert!(!off.alt_ssim_tuning, "fork default must stay false");
        let a = encode_with(Some(on), qp, preset);
        let b = encode_with(Some(off), qp, preset);
        if a != b {
            flipped += 1;
        }
    }
    assert!(flipped > 0, "alt_ssim_tuning is inert on all 3 cells");
}

#[test]
fn tune_policies_are_live_in_fork_mode() {
    // Fork --tune (default 1 = PSNR): every non-default tune must change
    // bytes vs PSNR through its still-reachable policy set — SSIM rdmult
    // scaling (2/3/4), chroma boosts (2/3), IQ lambda weight + still QM
    // curve (3/4), LF sharpness ladders (0/3/4/6). Film grain is 6, as C
    // numbers it (5 is VMAF, not ported and refused); until 2026-09-25 the
    // port numbered film grain 5 and this loop said so.
    for tune in [0u8, 2, 3, 4, svtav1_encoder::tune::TUNE_FILM_GRAIN] {
        let mut flipped = 0;
        for (preset, qp) in [(2u8, 20u8), (6, 40), (6, 55)] {
            let mut on = HdrForkConfig::hdr_fork();
            on.tune = tune;
            let off = HdrForkConfig::hdr_fork();
            assert_eq!(off.tune, 1, "fork default tune must stay PSNR");
            let a = encode_with(Some(on), qp, preset);
            let b = encode_with(Some(off), qp, preset);
            if a != b {
                flipped += 1;
            }
        }
        // VQ/FILM_GRAIN only differ via the LF sharpness +2 (needs LF
        // active); the SSIM-family tunes rescale every block lambda.
        if matches!(tune, 2..=4) {
            assert_eq!(flipped, 3, "tune {tune} inert on some cells");
        } else {
            assert!(flipped > 0, "tune {tune} inert on all cells");
        }
    }
}

fn decode_rav1d_8(obu: &[u8]) -> (Vec<u8>, Option<Vec<u8>>, Option<Vec<u8>>) {
    use rav1d_safe::{Decoder, Planes, Settings};
    let mut settings = Settings::default();
    settings.threads = 1;
    let mut dec = Decoder::with_settings(settings).expect("rav1d-safe init");
    let frame = match dec.decode(obu).expect("rav1d-safe decode") {
        Some(f) => f,
        None => dec
            .flush()
            .expect("rav1d-safe flush")
            .into_iter()
            .next()
            .expect("decoded frame"),
    };
    match frame.planes() {
        Planes::Depth8(p) => {
            let y = p.y().rows().flatten().copied().collect();
            let u = p.u().map(|pl| pl.rows().flatten().copied().collect());
            let v = p.v().map(|pl| pl.rows().flatten().copied().collect());
            (y, u, v)
        }
        Planes::Depth16(_) => panic!("expected 8-bit decoded planes"),
    }
}

fn plane_psnr_u8(orig: &[u8], recon: &[u8]) -> f64 {
    assert_eq!(orig.len(), recon.len());
    let mse: f64 = orig
        .iter()
        .zip(recon.iter())
        .map(|(&a, &b)| {
            let d = f64::from(a) - f64::from(b);
            d * d
        })
        .sum::<f64>()
        / orig.len() as f64;
    if mse < 1e-6 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

/// Regression: Mainline `SvtTune::Iq` enables quantization matrices
/// (`enable_qm = true`) and signals `using_qmatrix = 1` in the frame header.
/// Non-funnel 8-bit paths (Mainline 8-bit 4:4:4 and 8-bit monochrome) read
/// `c_quant.qm_levels[0]` for luma quantization; when `c_quant.qm_levels` was
/// stamped only inside `if self.hdr.is_fork()`, luma coefficients were
/// quantized with identity QM (15) while decoders dequantized with `qm_y`,
/// severely corrupting luma reconstruction (~20 dB PSNR instead of >35 dB).
#[test]
fn mainline_iq_qm_matches_decoder_on_444_and_mono() {
    use zenav1_svt::avif::{AvifEncoder, ChromaSubsampling, ForkConfig, NativePreset, SvtTune};
    use zenpixels::{PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleType, SignalRange};

    let (w, h) = (128u32, 128u32);
    let mut y = vec![0u8; (w * h) as usize];
    let mut u = vec![0u8; (w * h) as usize];
    let mut v = vec![0u8; (w * h) as usize];
    for r in 0..h as usize {
        for c in 0..w as usize {
            let idx = r * w as usize + c;
            // High-contrast crisp synthetic blocks + edges (sensitive to QM mismatch)
            let tile = ((r / 8) ^ (c / 8)) & 1;
            let stripe = usize::from((r % 4 == 0) || (c % 6 == 0));
            y[idx] = if tile == 1 {
                if stripe == 1 { 235 } else { 190 }
            } else if stripe == 1 {
                32
            } else {
                72
            };
            u[idx] = if (c / 16) % 2 == 0 { 64 } else { 192 };
            v[idx] = if (r / 16) % 2 == 0 { 188 } else { 76 };
        }
    }

    let py = PlaneView::from_bytes(&y, w, h, PlaneFormat::new(PlaneRole::Y, SampleType::U8))
        .expect("Y plane");
    let pu = PlaneView::from_bytes(&u, w, h, PlaneFormat::new(PlaneRole::Cb, SampleType::U8))
        .expect("U plane");
    let pv = PlaneView::from_bytes(&v, w, h, PlaneFormat::new(PlaneRole::Cr, SampleType::U8))
        .expect("V plane");
    let view444 = PlanarView::new(w, h, &[py, pu, pv])
        .expect("4:4:4 PlanarView")
        .with_range_override(SignalRange::Narrow);

    let cases: &[(&str, i8, SvtTune, Option<ForkConfig>)] = &[
        ("iq-p6", 6, SvtTune::Iq, None),
        ("iq-p4", 4, SvtTune::Iq, None),
        ("msssim-p6", 6, SvtTune::MsSsim, None),
        ("psnr-explicit-qm-p6", 6, SvtTune::Psnr, {
            let mut fk = ForkConfig::default();
            fk.enable_qm = Some(true);
            fk.min_qm_level = Some(4);
            fk.max_qm_level = Some(10);
            Some(fk)
        }),
    ];

    for &(label, preset, tune, ref fork) in cases {
        let mut enc444 = AvifEncoder::new()
            .with_speed(NativePreset::new(preset).unwrap())
            .with_quality(50.0)
            .with_tune(tune)
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .with_num_threads(Some(1));
        if let Some(f) = fork {
            enc444 = enc444.with_fork(*f);
        }
        let out444 = enc444
            .encode_planar(&view444)
            .unwrap_or_else(|e| panic!("4:4:4 {label} encode failed: {e}"));
        let (dy, du, dv) = decode_rav1d_8(out444.data());
        let psnr_y444 = plane_psnr_u8(&y, &dy);
        let psnr_u444 = plane_psnr_u8(&u, du.as_deref().expect("decoded U"));
        let psnr_v444 = plane_psnr_u8(&v, dv.as_deref().expect("decoded V"));
        assert!(
            psnr_y444 >= 30.0,
            "Mainline 8-bit 4:4:4 {label} luma corrupted (PSNR={psnr_y444:.2} dB)"
        );
        assert!(
            psnr_u444 >= 28.0 && psnr_v444 >= 28.0,
            "Mainline 8-bit 4:4:4 {label} chroma corrupted (U={psnr_u444:.2}, V={psnr_v444:.2} dB)"
        );

        let mut enc_mono = AvifEncoder::new()
            .with_speed(NativePreset::new(preset).unwrap())
            .with_quality(50.0)
            .with_tune(tune)
            .with_num_threads(Some(1));
        if let Some(f) = fork {
            enc_mono = enc_mono.with_fork(*f);
        }
        let out_mono = enc_mono
            .encode_y8(&y, w, h, w)
            .unwrap_or_else(|e| panic!("mono {label} encode failed: {e}"));
        let (dy_mono, _, _) = decode_rav1d_8(out_mono.data());
        let psnr_mono = plane_psnr_u8(&y, &dy_mono);
        assert!(
            psnr_mono >= 30.0,
            "Mainline 8-bit mono {label} luma corrupted (PSNR={psnr_mono:.2} dB)"
        );
    }
}
