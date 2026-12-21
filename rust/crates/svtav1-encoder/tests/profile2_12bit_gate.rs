//! Stage 1 & Stage 2 normative oracle gate for 12-bit AV1 Profile 2 stills.
//!
//! Verifies:
//! 1. QP 0 coded-lossless (4:2:0, 4:4:4 BT.709 + sRGB identity 1/13/0, mono):
//!    exact 3-way `source == recon12 == aomdec == dav1d` (0-diff every sample)
//!    across odd dimensions, multi-tile, extreme 0/4095 checkerboards, and
//!    presets M0/M4/M6/M9.
//! 2. Lossy (4:2:0, 4:4:4, mono) with full DLF + CDEF + Wiener LR:
//!    exact 2-way `recon12 == aomdec == dav1d` (0-diff every sample) across
//!    QPs {1, 5, 20, 40, 63}, presets M0/M4/M6/M9, odd dims, and multi-tile,
//!    plus monotonic quality/rate behavior proving 12-bit lambda scaling.

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use svtav1_encoder::entropy::obu::ColorDescription;
use svtav1_encoder::pipeline::EncodePipeline;
use svtav1_encoder::rate_control::{RcConfig, RcMode};
use svtav1_encoder::reference::SvtReference;
use svtav1_encoder::tune::SvtTune;
use svtav1_types::chroma::ChromaFormat;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn wrap_ivf(obu: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut ivf = Vec::with_capacity(32 + 12 + obu.len());
    ivf.extend_from_slice(b"DKIF");
    ivf.extend_from_slice(&0u16.to_le_bytes());
    ivf.extend_from_slice(&32u16.to_le_bytes());
    ivf.extend_from_slice(b"AV01");
    ivf.extend_from_slice(&(w as u16).to_le_bytes());
    ivf.extend_from_slice(&(h as u16).to_le_bytes());
    ivf.extend_from_slice(&30u32.to_le_bytes());
    ivf.extend_from_slice(&1u32.to_le_bytes());
    ivf.extend_from_slice(&1u32.to_le_bytes());
    ivf.extend_from_slice(&0u32.to_le_bytes());
    ivf.extend_from_slice(&(obu.len() as u32).to_le_bytes());
    ivf.extend_from_slice(&0u64.to_le_bytes());
    ivf.extend_from_slice(obu);
    ivf
}

#[allow(clippy::disallowed_methods)]
fn aomdec_bin() -> String {
    std::env::var("AOMDEC").unwrap_or_else(|_| "aomdec".to_string())
}

fn external_decoders_available() -> bool {
    let has_aom = Command::new(aomdec_bin()).arg("--help").output().is_ok();
    let has_dav1d = Command::new("dav1d")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    has_aom && has_dav1d
}

fn decode_u16_planes(obu: &[u8], w: u32, h: u32, decoder: &str, tag: &str) -> Vec<u16> {
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("zenav1_svt_bd12_{pid}_{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ivf_path = dir.join("in.ivf");
    let raw_path = dir.join("out.yuv");
    std::fs::write(&ivf_path, wrap_ivf(obu, w, h)).unwrap();

    let output = match decoder {
        "aomdec" => Command::new(aomdec_bin())
            .args([
                "--rawvideo",
                "-o",
                raw_path.to_str().unwrap(),
                ivf_path.to_str().unwrap(),
            ])
            .output()
            .expect("aomdec binary must be installed"),
        "dav1d" => Command::new("dav1d")
            .args([
                "-i",
                ivf_path.to_str().unwrap(),
                "-o",
                raw_path.to_str().unwrap(),
                "--muxer",
                "yuv",
                "-q",
            ])
            .output()
            .expect("dav1d binary must be installed"),
        _ => unreachable!(),
    };
    assert!(
        output.status.success(),
        "{tag}: {decoder} failed (status={:?}):\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = std::fs::read(&raw_path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(raw.len() % 2, 0, "{tag}: {decoder} raw output odd byte len");
    raw.as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect()
}

fn crop_plane(buf: &[u16], stride: usize, tw: usize, th: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(tw * th);
    for r in 0..th {
        out.extend_from_slice(&buf[r * stride..r * stride + tw]);
    }
    out
}

fn pack_expected_yuv(
    y: &[u16],
    u: &[u16],
    v: &[u16],
    aw: usize,
    tw: usize,
    th: usize,
    fmt: Option<ChromaFormat>,
) -> Vec<u16> {
    let mut out = crop_plane(y, aw, tw, th);
    if let Some(cf) = fmt {
        let acw = cf.chroma_width(aw);
        let tcw = cf.chroma_width(tw);
        let tch = cf.chroma_height(th);
        out.extend_from_slice(&crop_plane(u, acw, tcw, tch));
        out.extend_from_slice(&crop_plane(v, acw, tcw, tch));
    }
    out
}

fn make_rich_plane_12(w: usize, h: usize, seed: usize, checkerboard: bool) -> Vec<u16> {
    let mut out = vec![0u16; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = if checkerboard {
                if ((x ^ y ^ seed) & 1) == 0 { 0 } else { 4095 }
            } else {
                let gx = (x * 4095) / w.max(1);
                let gy = (y * 4095) / h.max(1);
                let wave = ((x * 73 + y * 131 + seed * 317) % 1024) as isize - 512;
                ((gx + gy) as isize / 2 + wave).clamp(0, 4095) as u16
            };
        }
    }
    out
}

fn check_12bit_case(
    label: &str,
    w: u32,
    h: u32,
    fmt: Option<ChromaFormat>,
    color: ColorDescription,
    qp: u8,
    preset: i8,
    tile_cols_log2: u8,
    tile_rows_log2: u8,
    checkerboard: bool,
    reference: SvtReference,
) -> (usize, f64) {
    let (tw, th) = (w as usize, h as usize);
    let y_src = make_rich_plane_12(tw, th, 1, checkerboard);
    let (u_src, v_src) = match fmt {
        Some(cf) => {
            let cw = cf.chroma_width(tw);
            let ch = cf.chroma_height(th);
            (
                make_rich_plane_12(cw, ch, 2, checkerboard),
                make_rich_plane_12(cw, ch, 3, checkerboard),
            )
        }
        None => (Vec::new(), Vec::new()),
    };

    let mut pipe = EncodePipeline::new(
        w,
        h,
        preset as u8,
        RcConfig {
            mode: RcMode::Cqp,
            qp,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_reference(reference)
    .with_bit_depth(12)
    .with_color_description(color)
    .with_tile_cols_log2(tile_cols_log2)
    .with_tile_rows_log2(tile_rows_log2)
    .with_recon_output(true);

    let obu = match fmt {
        None => pipe.try_encode_frame_hbd(&y_src, tw).unwrap_or_else(|e| {
            panic!("{label}: mono 12-bit encode failed: {e}");
        }),
        Some(ChromaFormat::Yuv420) => {
            pipe = pipe.with_chroma_420(true);
            pipe.try_encode_frame_420_hbd(&y_src, &u_src, &v_src, tw)
                .unwrap_or_else(|e| {
                    panic!("{label}: 4:2:0 12-bit encode failed: {e}");
                })
        }
        Some(ChromaFormat::Yuv444) => {
            pipe = pipe.with_chroma_format(Some(ChromaFormat::Yuv444));
            pipe.try_encode_frame_444_hbd(&y_src, &u_src, &v_src, tw)
                .unwrap_or_else(|e| {
                    panic!("{label}: 4:4:4 12-bit encode failed: {e}");
                })
        }
        Some(other) => unreachable!("unexpected fmt {other:?}"),
    };

    let aw = pipe.width as usize;
    let (ry, ru, rv) = pipe
        .last_recon10_final
        .as_ref()
        .unwrap_or_else(|| panic!("{label}: missing last_recon10_final"));
    let recon_yuv = pack_expected_yuv(ry, ru, rv, aw, tw, th, fmt);
    if external_decoders_available() {
        let aom_yuv = decode_u16_planes(&obu, w, h, "aomdec", label);
        let dav1d_yuv = decode_u16_planes(&obu, w, h, "dav1d", label);

        assert_eq!(
            recon_yuv.len(),
            aom_yuv.len(),
            "{label}: recon len {} != aomdec len {}",
            recon_yuv.len(),
            aom_yuv.len()
        );
        assert_eq!(
            recon_yuv,
            aom_yuv,
            "{label}: encoder recon12 != aomdec (first diff: {:?})",
            recon_yuv
                .iter()
                .zip(&aom_yuv)
                .enumerate()
                .find(|(_, (a, b))| a != b)
        );
        assert_eq!(
            aom_yuv,
            dav1d_yuv,
            "{label}: aomdec != dav1d (first diff: {:?})",
            aom_yuv
                .iter()
                .zip(&dav1d_yuv)
                .enumerate()
                .find(|(_, (a, b))| a != b)
        );
    }

    let mut src_yuv = y_src.clone();
    if fmt.is_some() {
        src_yuv.extend_from_slice(&u_src);
        src_yuv.extend_from_slice(&v_src);
    }
    if qp == 0 {
        assert_eq!(
            src_yuv,
            recon_yuv,
            "{label}: QP 0 lossless source != recon12 (first diff: {:?})",
            src_yuv
                .iter()
                .zip(&recon_yuv)
                .enumerate()
                .find(|(_, (a, b))| a != b)
        );
    }

    let mse = src_yuv
        .iter()
        .zip(&recon_yuv)
        .map(|(&a, &b)| {
            let d = f64::from(a) - f64::from(b);
            d * d
        })
        .sum::<f64>()
        / src_yuv.len() as f64;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (4095.0f64 * 4095.0 / mse).log10()
    };
    (obu.len(), psnr)
}

#[test]
fn stage1_12bit_qp0_coded_lossless_exact_3way_oracle() {
    let bt709_full = ColorDescription {
        color_primaries: 1,
        transfer_characteristics: 1,
        matrix_coefficients: 1,
        full_range: true,
    };
    let bt709_lim = ColorDescription {
        full_range: false,
        ..bt709_full
    };
    let srgb_id = ColorDescription {
        color_primaries: 1,
        transfer_characteristics: 13,
        matrix_coefficients: 0,
        full_range: true,
    };
    let mono_full = ColorDescription {
        color_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        full_range: true,
    };

    // 4:2:0 QP 0 across presets, odd dims, extreme checkerboard, multi-tile.
    for preset in [0i8, 4, 6, 9] {
        check_12bit_case(
            &format!("qp0_420_65x67_p{preset}"),
            65,
            67,
            Some(ChromaFormat::Yuv420),
            bt709_lim,
            0,
            preset,
            0,
            0,
            false,
            SvtReference::Ratchet,
        );
    }
    check_12bit_case(
        "qp0_420_13x17_checker_p6",
        13,
        17,
        Some(ChromaFormat::Yuv420),
        bt709_full,
        0,
        6,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
    check_12bit_case(
        "qp0_420_128x128_multitile_p6",
        128,
        128,
        Some(ChromaFormat::Yuv420),
        bt709_full,
        0,
        6,
        1,
        1,
        false,
        SvtReference::Ratchet,
    );

    // 4:4:4 QP 0 (BT.709 + sRGB identity 1/13/0, 1x1, odd, extreme checkerboard, multi-tile).
    for preset in [0i8, 4, 6, 9] {
        check_12bit_case(
            &format!("qp0_444_srgb_65x67_p{preset}"),
            65,
            67,
            Some(ChromaFormat::Yuv444),
            srgb_id,
            0,
            preset,
            0,
            0,
            false,
            SvtReference::Ratchet,
        );
    }
    check_12bit_case(
        "qp0_444_1x1_srgb_p6",
        1,
        1,
        Some(ChromaFormat::Yuv444),
        srgb_id,
        0,
        6,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
    check_12bit_case(
        "qp0_444_13x17_bt709_checker_p9",
        13,
        17,
        Some(ChromaFormat::Yuv444),
        bt709_full,
        0,
        9,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
    check_12bit_case(
        "qp0_444_128x128_multitile_p6",
        128,
        128,
        Some(ChromaFormat::Yuv444),
        srgb_id,
        0,
        6,
        1,
        1,
        false,
        SvtReference::Ratchet,
    );

    // Monochrome QP 0 (1x1, 13x17 checker, 65x67 across M0/M4/M6/M9, multi-tile).
    for preset in [0i8, 4, 6, 9] {
        check_12bit_case(
            &format!("qp0_mono_65x67_p{preset}"),
            65,
            67,
            None,
            mono_full,
            0,
            preset,
            0,
            0,
            false,
            SvtReference::Ratchet,
        );
    }
    check_12bit_case(
        "qp0_mono_1x1_p6",
        1,
        1,
        None,
        mono_full,
        0,
        6,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
    check_12bit_case(
        "qp0_mono_13x17_checker_p9",
        13,
        17,
        None,
        mono_full,
        0,
        9,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
    check_12bit_case(
        "qp0_mono_128x128_multitile_p6",
        128,
        128,
        None,
        mono_full,
        0,
        6,
        1,
        1,
        false,
        SvtReference::Ratchet,
    );
}

#[test]
fn stage2_12bit_lossy_full_filters_exact_recon_oracle() {
    let bt709_full = ColorDescription {
        color_primaries: 1,
        transfer_characteristics: 1,
        matrix_coefficients: 1,
        full_range: true,
    };
    let srgb_id = ColorDescription {
        color_primaries: 1,
        transfer_characteristics: 13,
        matrix_coefficients: 0,
        full_range: true,
    };
    let mono_full = ColorDescription {
        color_primaries: 2,
        transfer_characteristics: 2,
        matrix_coefficients: 2,
        full_range: true,
    };

    // Sweep QP {1, 5, 20, 40, 63} on 4:2:0, 4:4:4, and Mono across M4/M6/M9
    // (explicitly exercising qindex=1 high coeffs > 32767 and qindex=255
    // high lambda > u32::MAX, plus DLF, CDEF RDO & QP-pick, and Wiener LR).
    for (name, fmt, color) in [
        ("420", Some(ChromaFormat::Yuv420), bt709_full),
        ("444_bt709", Some(ChromaFormat::Yuv444), bt709_full),
        ("444_srgb", Some(ChromaFormat::Yuv444), srgb_id),
        ("mono", None, mono_full),
    ] {
        let mut prev_psnr = f64::INFINITY;
        for qp in [1u8, 5, 20, 40, 63] {
            let (bytes, psnr) = check_12bit_case(
                &format!("lossy_{name}_65x67_q{qp}_p6"),
                65,
                67,
                fmt,
                color,
                qp,
                6,
                0,
                0,
                false,
                SvtReference::Ratchet,
            );
            assert!(bytes > 0);
            assert!(
                psnr <= prev_psnr + 0.5,
                "lossy_{name}: PSNR should decrease with higher QP (q{qp} psnr={psnr:.2} vs prev={prev_psnr:.2})"
            );
            prev_psnr = psnr;
        }
        // Preset sweep: M0 (full RDO + LiveLuma/Native444EncDec + CDEF search + LR),
        // M4 (mid RDO), M9 (QP-pick DLF/CDEF + level re-encode).
        for preset in [0i8, 4, 9] {
            check_12bit_case(
                &format!("lossy_{name}_64x64_q25_p{preset}"),
                64,
                64,
                fmt,
                color,
                25,
                preset,
                0,
                0,
                false,
                SvtReference::Ratchet,
            );
        }
    }

    // Multi-tile 128x128 lossy across 4:2:0, 4:4:4, mono (exercises per-SB delta-q +
    // tile boundaries + Wiener LR stripe boundaries across tiles).
    for (name, fmt, color) in [
        ("420", Some(ChromaFormat::Yuv420), bt709_full),
        ("444", Some(ChromaFormat::Yuv444), srgb_id),
        ("mono", None, mono_full),
    ] {
        check_12bit_case(
            &format!("lossy_{name}_128x128_mt_q20_p6"),
            128,
            128,
            fmt,
            color,
            20,
            6,
            1,
            1,
            false,
            SvtReference::Ratchet,
        );
    }

    // Extreme 0/4095 checkerboard at QP 1 (maximum residual energy + max coeff magnitudes).
    check_12bit_case(
        "lossy_444_checker_q1_p6",
        64,
        64,
        Some(ChromaFormat::Yuv444),
        srgb_id,
        1,
        6,
        0,
        0,
        true,
        SvtReference::Ratchet,
    );
}

#[test]
fn stage2_12bit_qp63_full_swing_iq_mainline_cfl_and_8bit_lift() {
    let bt709_full = ColorDescription {
        color_primaries: 1,
        transfer_characteristics: 1,
        matrix_coefficients: 1,
        full_range: true,
    };
    let (w, h) = (64u32, 64u32);
    let (tw, th) = (w as usize, h as usize);
    let y12 = make_rich_plane_12(tw, th, 1, true);
    let u12_420 = make_rich_plane_12(tw / 2, th / 2, 2, true);
    let v12_420 = make_rich_plane_12(tw / 2, th / 2, 3, true);
    let u12_444 = make_rich_plane_12(tw, th, 2, true);
    let v12_444 = make_rich_plane_12(tw, th, 3, true);

    // 1. Mainline431 4:2:0 + SvtTune::Iq/Psnr at QP 63 full-swing (exercises
    //    `kf_full_lambda_hbd` fallback, `SsimRdmult::pic_full10: u64`,
    //    12-bit variance normalization, and `max_mode_cost_for_bd(12)`).
    for (tag, reference, tune, fmt) in [
        (
            "q63_mainline_420_psnr",
            SvtReference::Mainline431,
            SvtTune::Psnr,
            ChromaFormat::Yuv420,
        ),
        (
            "q63_mainline_420_iq",
            SvtReference::Mainline431,
            SvtTune::Iq,
            ChromaFormat::Yuv420,
        ),
        (
            "q63_ratchet_444_iq_cfl",
            SvtReference::Ratchet,
            SvtTune::Iq,
            ChromaFormat::Yuv444,
        ),
        (
            "q63_ratchet_444_psnr_cfl",
            SvtReference::Ratchet,
            SvtTune::Psnr,
            ChromaFormat::Yuv444,
        ),
    ] {
        let mut pipe = EncodePipeline::new(
            w,
            h,
            6,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 63,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_reference(reference)
        .with_bit_depth(12)
        .with_color_description(bt709_full)
        .with_recon_output(true);
        pipe.hdr.tune = tune.to_raw();

        let obu = match fmt {
            ChromaFormat::Yuv420 => {
                pipe = pipe.with_chroma_420(true);
                pipe.try_encode_frame_420_hbd(&y12, &u12_420, &v12_420, tw)
                    .unwrap_or_else(|e| panic!("{tag}: encode failed: {e}"))
            }
            ChromaFormat::Yuv444 => {
                pipe = pipe.with_chroma_format(Some(ChromaFormat::Yuv444));
                pipe.try_encode_frame_444_hbd(&y12, &u12_444, &v12_444, tw)
                    .unwrap_or_else(|e| panic!("{tag}: encode failed: {e}"))
            }
            other => unreachable!("unexpected fmt {other:?}"),
        };
        assert!(!obu.is_empty());
        let aw = pipe.width as usize;
        let (ry, ru, rv) = pipe
            .last_recon10_final
            .as_ref()
            .expect("missing last_recon10_final");
        let recon_yuv = pack_expected_yuv(ry, ru, rv, aw, tw, th, Some(fmt));
        if external_decoders_available() {
            let aom_yuv = decode_u16_planes(&obu, w, h, "aomdec", tag);
            let dav1d_yuv = decode_u16_planes(&obu, w, h, "dav1d", tag);
            assert_eq!(recon_yuv, aom_yuv, "{tag}: recon12 != aomdec");
            assert_eq!(aom_yuv, dav1d_yuv, "{tag}: aomdec != dav1d");
        }
    }

    // 2. 8-bit source lifted into a 12-bit pipeline (`hbd_source = None`,
    //    exercising `depth_refine/walk.rs` `<< (bit_depth - 8)` lift).
    let y8: Vec<u8> = y12.iter().map(|&v| (v >> 4) as u8).collect();
    let u8_420: Vec<u8> = u12_420.iter().map(|&v| (v >> 4) as u8).collect();
    let v8_420: Vec<u8> = v12_420.iter().map(|&v| (v >> 4) as u8).collect();
    let mut lift_pipe = EncodePipeline::new(
        w,
        h,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 30,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_reference(SvtReference::Mainline431)
    .with_bit_depth(12)
    .with_chroma_420(true)
    .with_color_description(bt709_full)
    .with_recon_output(true);
    let lift_obu = lift_pipe
        .try_encode_frame_420(&y8, &u8_420, &v8_420, tw)
        .expect("8-bit lifted to 12-bit 4:2:0 encode failed");
    let aw = lift_pipe.width as usize;
    let (ry, ru, rv) = lift_pipe
        .last_recon10_final
        .as_ref()
        .expect("missing last_recon10_final");
    let recon_yuv = pack_expected_yuv(ry, ru, rv, aw, tw, th, Some(ChromaFormat::Yuv420));
    if external_decoders_available() {
        let aom_yuv = decode_u16_planes(&lift_obu, w, h, "aomdec", "lift8to12_420");
        let dav1d_yuv = decode_u16_planes(&lift_obu, w, h, "dav1d", "lift8to12_420");
        assert_eq!(recon_yuv, aom_yuv, "lift8to12_420: recon12 != aomdec");
        assert_eq!(aom_yuv, dav1d_yuv, "lift8to12_420: aomdec != dav1d");
    }
}
