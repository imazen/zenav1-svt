//! End-to-end validation and native 10-bit / decoder checks for `hdr.hbd_mds`.

use std::path::{Path, PathBuf};
use std::process::Command;

use svtav1_encoder::port_picstruct::{HIERARCHICAL_LEVELS_AUTO, PredStructure};
use svtav1_encoder::speed_config::NativePreset;
use svtav1_encoder::{
    hdr_mode::HdrForkConfig,
    pipeline::EncodePipeline,
    rate_control::{RcConfig, RcMode},
    reference::SvtReference,
};

const W: usize = 64;
const H: usize = 64;

fn photo_10bit_planes() -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let mut y = vec![0u16; W * H];
    for r in 0..H {
        for c in 0..W {
            // Non-zero low 2 bits so silent 8-bit truncation fails pack_phase guards.
            y[r * W + c] = (((c * 11 + r * 7) & 0x3fc) | ((c ^ r) & 3)) as u16;
        }
    }
    let cw = W / 2;
    let ch = H / 2;
    let u = vec![512u16; cw * ch];
    let v = vec![512u16; cw * ch];
    (y, u, v)
}

fn screen_palette_10bit_planes(w: usize, h: usize) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    // Matches `tier_invariance::screen_plane` (known to trigger palette/screen
    // leaves at p4/p7), shifted to 10-bit with non-zero low 2 bits so silent
    // 8-bit truncation cannot pass `pack_phase`.
    let mut y = vec![0u16; w * h];
    for r in 0..h {
        for c in 0..w {
            let panel = ((r / 24) & 1) * 2 + ((c / 32) & 1);
            let bg = [35u16, 110, 180, 235][panel];
            let text_row = (r % 24) >= 6 && (r % 24) < 12;
            let glyph = (c / 3 + r / 24) % 5 != 0;
            let v8 = if text_row && glyph { 16 } else { bg };
            y[r * w + c] = (v8 << 2) | 1;
        }
    }
    let cw = w / 2;
    let ch = h / 2;
    let u = vec![(128u16 << 2) | 2; cw * ch];
    let v = vec![(128u16 << 2) | 3; cw * ch];
    (y, u, v)
}

fn gradient_8bit_frame(f: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut y = vec![0u8; W * H];
    for r in 0..H {
        for c in 0..W {
            let sc = (c as i64 - 3 * f as i64).clamp(0, W as i64 - 1) as usize;
            y[r * W + c] = ((r * 255 / H) as u8) ^ (((sc * 3) & 0x3f) as u8);
        }
    }
    let uv = vec![128u8; (W / 2) * (H / 2)];
    (y, uv.clone(), uv)
}

fn mk_pipeline(
    preset: i8,
    bit_depth: u8,
    reference: SvtReference,
    intra_period: u32,
) -> EncodePipeline<'static> {
    let rc = RcConfig {
        mode: RcMode::Cqp,
        qp: 32,
        ..RcConfig::default()
    };
    let mut p = EncodePipeline::new_with_preset(
        W as u32,
        H as u32,
        NativePreset::new(preset).expect("valid preset"),
        rc,
        if intra_period == 1 {
            0
        } else {
            HIERARCHICAL_LEVELS_AUTO
        },
        intra_period,
    );
    p.bit_depth = bit_depth;
    p.reference = reference;
    p.hdr = if reference == SvtReference::Ratchet {
        HdrForkConfig::ratchet()
    } else {
        HdrForkConfig::mainline()
    };
    p
}

fn scratch_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/hbd-mds-test")
        .join(format!("run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch under target/");
    dir
}

fn run_decoder(program: &str, args: &[String], what: &str) {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{program} is required for {what}: {e}"));
    assert!(
        output.status.success(),
        "{program} rejected the hbd_mds stream: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_decodes_cleanly(tag: &str, stream: &[u8], expected_yuv_bytes: usize) {
    assert_decodes_to(tag, stream, expected_yuv_bytes, None);
}

fn assert_decodes_to(
    tag: &str,
    stream: &[u8],
    expected_yuv_bytes: usize,
    expected_recon: Option<&[u8]>,
) {
    if std::env::var_os("ZENAV1_SKIP_DECODER_TESTS").is_some() {
        eprintln!("hbd_mds {tag} decode test skipped by ZENAV1_SKIP_DECODER_TESTS");
        return;
    }
    let dir = scratch_dir().join(tag);
    std::fs::create_dir_all(&dir).expect("create tag scratch dir");
    let obu = dir.join("stream.obu");
    let aom_out = dir.join("aomdec.yuv");
    let dav1d_out = dir.join("dav1d.yuv");
    std::fs::write(&obu, stream).expect("write stream");
    run_decoder(
        &std::env::var("AOMDEC").unwrap_or_else(|_| "aomdec".into()),
        &[
            "--rawvideo".into(),
            "-o".into(),
            aom_out.to_string_lossy().into_owned(),
            obu.to_string_lossy().into_owned(),
        ],
        tag,
    );
    run_decoder(
        &std::env::var("DAV1D").unwrap_or_else(|_| "dav1d".into()),
        &[
            "-q".into(),
            "-i".into(),
            obu.to_string_lossy().into_owned(),
            "-o".into(),
            dav1d_out.to_string_lossy().into_owned(),
        ],
        tag,
    );
    let aom_bytes = std::fs::read(&aom_out).expect("aomdec output");
    let dav1d_bytes = std::fs::read(&dav1d_out).expect("dav1d output");
    assert_eq!(
        aom_bytes.len(),
        expected_yuv_bytes,
        "{tag}: unexpected YUV length"
    );
    assert_eq!(
        dav1d_bytes, aom_bytes,
        "{tag}: dav1d != aomdec reconstruction"
    );
    if let Some(recon) = expected_recon {
        assert_eq!(aom_bytes, recon, "{tag}: decoder != encoder reconstruction");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hbd_mds_validation_and_8bit_cross_check() {
    let (y8, u8p, v8p) = gradient_8bit_frame(0);

    // Out-of-range hbd_mds rejected for both references and both 8-bit/10-bit entries.
    for reference in [SvtReference::Ratchet, SvtReference::Mainline431] {
        for bad in [-128i8, -2, 3, 127] {
            let mut p = mk_pipeline(6, 10, reference, 1).with_chroma_420(true);
            p.hdr.hbd_mds = bad;
            assert!(
                p.try_encode_frame_420(&y8, &u8p, &v8p, W).is_err(),
                "{reference:?} must reject out-of-range hbd_mds={bad}"
            );
        }
    }

    // 8-bit encoding accepts -1 and 0, and rejects 1 and 2 across mono, 4:2:0, and RA.
    for reference in [SvtReference::Ratchet, SvtReference::Mainline431] {
        for bad in [1i8, 2] {
            let mut mono = mk_pipeline(6, 8, reference, 1);
            mono.hdr.hbd_mds = bad;
            assert!(
                mono.try_encode_frame(&y8, W).is_err(),
                "8-bit mono must reject hbd_mds={bad}"
            );

            let mut still420 = mk_pipeline(6, 8, reference, 1).with_chroma_420(true);
            still420.hdr.hbd_mds = bad;
            assert!(
                still420.try_encode_frame_420(&y8, &u8p, &v8p, W).is_err(),
                "8-bit 4:2:0 still must reject hbd_mds={bad}"
            );

            let mut ra = mk_pipeline(8, 8, reference, 16)
                .with_chroma_420(true)
                .with_pred_structure(PredStructure::RandomAccess);
            ra.hdr.hbd_mds = bad;
            assert!(
                ra.try_encode_frame_420(&y8, &u8p, &v8p, W).is_err(),
                "8-bit RA must reject hbd_mds={bad} immediately on first push"
            );
        }

        let mut ok_zero = mk_pipeline(6, 8, reference, 1).with_chroma_420(true);
        ok_zero.hdr.hbd_mds = 0;
        assert!(ok_zero.try_encode_frame_420(&y8, &u8p, &v8p, W).is_ok());
    }
}

#[test]
fn hbd_mds_explicit_zero_and_nonzero_native_10bit_stills_decode() {
    let (y10, u10, v10) = photo_10bit_planes();
    let frame10_bytes = 2 * (W * H + 2 * (W / 2) * (H / 2));

    let mut streams = Vec::new();
    for hm in [-1i8, 0, 1, 2] {
        let mut p = mk_pipeline(6, 10, SvtReference::Ratchet, 1).with_chroma_420(true);
        p.hdr.hbd_mds = hm;
        let data = p
            .try_encode_frame_420_hbd(&y10, &u10, &v10, W)
            .unwrap_or_else(|e| panic!("Ratchet 10-bit photo hbd_mds={hm} must encode: {e}"));
        assert_decodes_cleanly(&format!("still_hm_{hm}"), &data, frame10_bytes);
        streams.push((hm, data));
    }
    // Modes 1 and 2 enable the 10-bit funnel; at qp=32 on this smooth ramp,
    // Ratchet C itself produces the identical 124B stream across all four
    // settings (-1, 0, 1, 2), so we verify 1==2 here and discriminate explicit
    // hbd_mds=0 against 1/2 at qp=16 below (where Ratchet C differs: 162B vs 161B).
    assert_eq!(
        streams[2].1, streams[3].1,
        "Ratchet still p6 modes 1 and 2 match"
    );

    let mut streams_q16 = Vec::new();
    for hm in [-1i8, 0, 1, 2] {
        let mut p = EncodePipeline::new_with_preset(
            W as u32,
            H as u32,
            NativePreset::new(6).expect("valid preset"),
            RcConfig {
                mode: RcMode::Cqp,
                qp: 16,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(10)
        .with_chroma_420(true);
        p.reference = SvtReference::Ratchet;
        p.hdr = HdrForkConfig::ratchet();
        p.hdr.hbd_mds = hm;
        let data = p
            .try_encode_frame_420_hbd(&y10, &u10, &v10, W)
            .unwrap_or_else(|e| panic!("Ratchet 10-bit photo qp=16 hbd_mds={hm} must encode: {e}"));
        assert_decodes_cleanly(&format!("still_q16_hm_{hm}"), &data, frame10_bytes);
        streams_q16.push((hm, data));
    }
    assert_eq!(
        streams_q16[2].1, streams_q16[3].1,
        "Ratchet still p6 qp=16 modes 1 and 2 match"
    );
    assert_ne!(
        streams_q16[1].1, streams_q16[2].1,
        "explicit hbd_mds=0 must differ from full 10-bit mode decision on native 10-bit input at qp=16"
    );

    // The level pass handles palette decisions at hbd_mds=0. Require native
    // reconstruction in the portable suite, even without external decoders.
    let (sw, sh) = (128usize, 128usize);
    let (sy10, su10, sv10) = screen_palette_10bit_planes(sw, sh);
    let mut sc = EncodePipeline::new_with_preset(
        sw as u32,
        sh as u32,
        NativePreset::new(6).expect("preset 6"),
        RcConfig {
            mode: RcMode::Cqp,
            qp: 32,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true)
    .with_recon_output(true);
    sc.bit_depth = 10;
    sc.reference = SvtReference::Ratchet;
    sc.hdr = HdrForkConfig::ratchet();
    sc.hdr.hbd_mds = 0;
    sc.hdr.screen_content_mode = Some(3);
    let obu = sc
        .try_encode_frame_420_hbd(&sy10, &su10, &sv10, sw)
        .expect("native 10-bit palette still at hbd_mds=0");
    let (y, u, v) = sc
        .last_recon10_final
        .as_ref()
        .expect("native 10-bit reconstruction");
    let recon: Vec<_> = y
        .iter()
        .chain(u)
        .chain(v)
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let expected_bytes = 2 * (sw * sh + 2 * (sw / 2) * (sh / 2));
    assert_eq!(recon.len(), expected_bytes);
    assert!(recon.as_chunks::<2>().0.iter().any(|v| v[0] & 3 != 0));
    assert_decodes_to("still_hd_mds0_palette", &obu, expected_bytes, Some(&recon));
}

#[test]
fn hbd_mds_10bit_ra_and_low_delay_inter_decode_cleanly() {
    let frames = 5usize;
    let mut enc_hm1 = mk_pipeline(10, 10, SvtReference::Ratchet, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    enc_hm1.enable_tf = false;
    enc_hm1.hdr.hbd_mds = 1;

    let mut enc_hm0 = mk_pipeline(10, 10, SvtReference::Ratchet, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    enc_hm0.enable_tf = false;
    enc_hm0.hdr.hbd_mds = 0;

    let mut out1 = Vec::new();
    let mut out0 = Vec::new();
    for f in 0..frames {
        let (y, u, v) = gradient_8bit_frame(f);
        out1.extend_from_slice(
            &enc_hm1
                .try_encode_frame_420(&y, &u, &v, W)
                .expect("RA hm=1 frame"),
        );
        out0.extend_from_slice(
            &enc_hm0
                .try_encode_frame_420(&y, &u, &v, W)
                .expect("RA hm=0 frame"),
        );
    }
    out1.extend_from_slice(&enc_hm1.try_flush().expect("RA hm=1 flush"));
    out0.extend_from_slice(&enc_hm0.try_flush().expect("RA hm=0 flush"));

    assert_ne!(
        out1, out0,
        "explicit hbd_mds=1 vs 0 at p10 RA must change MD/stream"
    );
    let total_yuv_bytes = frames * 2 * (W * H + 2 * (W / 2) * (H / 2));
    assert_decodes_cleanly("ra_p10_hm1", &out1, total_yuv_bytes);
    assert_decodes_cleanly("ra_p10_hm0", &out0, total_yuv_bytes);

    // Also exercise native u16 low-delay inter frames at hbd_mds=1 vs 0.
    let to_10bit = |plane: &[u8], lsb_salt: usize| -> Vec<u16> {
        plane
            .iter()
            .enumerate()
            .map(|(i, &s)| (u16::from(s) << 2) | (((i + lsb_salt) & 3) as u16))
            .collect()
    };
    let (g0_y, g0_u, g0_v) = gradient_8bit_frame(0);
    let (g1_y, g1_u, g1_v) = gradient_8bit_frame(1);
    let y10_ld0 = to_10bit(&g0_y, 0);
    let u10_ld0 = to_10bit(&g0_u, 1);
    let v10_ld0 = to_10bit(&g0_v, 2);
    let y10_ld1 = to_10bit(&g1_y, 1);
    let u10_ld1 = to_10bit(&g1_u, 2);
    let v10_ld1 = to_10bit(&g1_v, 3);

    let mut ld1 = mk_pipeline(8, 10, SvtReference::Ratchet, 16).with_chroma_420(true);
    ld1.hdr.hbd_mds = 1;
    let mut ld0 = mk_pipeline(8, 10, SvtReference::Ratchet, 16).with_chroma_420(true);
    ld0.hdr.hbd_mds = 0;
    let mut ld1_bs = ld1
        .try_encode_frame_420_hbd(&y10_ld0, &u10_ld0, &v10_ld0, W)
        .expect("LD key hm=1");
    ld1_bs.extend_from_slice(
        &ld1.try_encode_frame_420_hbd(&y10_ld1, &u10_ld1, &v10_ld1, W)
            .expect("LD inter hm=1"),
    );
    let mut ld0_bs = ld0
        .try_encode_frame_420_hbd(&y10_ld0, &u10_ld0, &v10_ld0, W)
        .expect("LD key hm=0");
    ld0_bs.extend_from_slice(
        &ld0.try_encode_frame_420_hbd(&y10_ld1, &u10_ld1, &v10_ld1, W)
            .expect("LD inter hm=0"),
    );
    assert_ne!(ld1_bs, ld0_bs);
    assert_decodes_cleanly(
        "ld_p8_hm1",
        &ld1_bs,
        2 * 2 * (W * H + 2 * (W / 2) * (H / 2)),
    );
    assert_decodes_cleanly(
        "ld_p8_hm0",
        &ld0_bs,
        2 * 2 * (W * H + 2 * (W / 2) * (H / 2)),
    );

    // Forced hbd_mds=1 at M10 low-delay 10-bit must stay in full 10-bit MD
    // (consuming low 2 bits) rather than falling back to 8-bit MDS0 + MDS3 bump.
    let m10_plane = |f: usize, salt: usize| -> Vec<u16> {
        let mut out = vec![0u16; W * H];
        for r in 0..H {
            for c in 0..W {
                let lsb = (((r + c + salt) & 3) as u16) ^ (if (r ^ c) & 1 == 0 { 1 } else { 0 });
                out[r * W + c] = if r < 32 && c < 32 {
                    (512 & !3) | lsb
                } else {
                    let base = if r > c { 210u16 } else { 45u16 }
                        + (((r * 13 + c * 7 + f * 5) & 0x1f) as u16);
                    (base << 2) | lsb
                };
            }
        }
        out
    };
    let m10_y0 = m10_plane(0, 0);
    let m10_y1 = m10_plane(1, 1);
    let mut m10_y0_lsb_b = m10_y0.clone();
    let mut m10_y1_lsb_b = m10_y1.clone();
    for (i, px) in m10_y0_lsb_b.iter_mut().enumerate() {
        *px ^= (i as u16) & 3;
    }
    for (i, px) in m10_y1_lsb_b.iter_mut().enumerate() {
        *px ^= ((i + 1) as u16) & 3;
    }

    let encode_m10_ld = |hm: i8, y_k: &[u16], y_p: &[u16]| -> Vec<u8> {
        let mut p = mk_pipeline(10, 10, SvtReference::Ratchet, 16).with_chroma_420(true);
        p.rc_config.qp = 24;
        p.hdr.hbd_mds = hm;
        let mut bs = p
            .try_encode_frame_420_hbd(y_k, &u10_ld0, &v10_ld0, W)
            .unwrap_or_else(|e| panic!("M10 LD key hm={hm}: {e}"));
        bs.extend_from_slice(
            &p.try_encode_frame_420_hbd(y_p, &u10_ld1, &v10_ld1, W)
                .unwrap_or_else(|e| panic!("M10 LD inter hm={hm}: {e}")),
        );
        bs
    };
    let m10_hm1_a = encode_m10_ld(1, &m10_y0, &m10_y1);
    let m10_hm1_b = encode_m10_ld(1, &m10_y0_lsb_b, &m10_y1_lsb_b);
    let m10_hm0 = encode_m10_ld(0, &m10_y0, &m10_y1);
    assert_ne!(
        m10_hm1_a, m10_hm0,
        "explicit hbd_mds=1 vs 0 at M10 LD must change bitstream"
    );
    assert_ne!(
        m10_hm1_a, m10_hm1_b,
        "explicit hbd_mds=1 at M10 LD must consume native 10-bit LSBs across MD"
    );
    assert_decodes_cleanly(
        "ld_p10_hm1",
        &m10_hm1_a,
        2 * 2 * (W * H + 2 * (W / 2) * (H / 2)),
    );
    assert_decodes_cleanly(
        "ld_p10_hm0",
        &m10_hm0,
        2 * 2 * (W * H + 2 * (W / 2) * (H / 2)),
    );
}

#[test]
fn ratchet_444_multi_txb_directional_tiles_match_aomdec_and_dav1d() {
    use svtav1_types::chroma::ChromaFormat;

    fn assert_444_recon_matches_decoders(tag: &str, obu: &[u8], expected_recon: &[u8], bd: u8) {
        assert_eq!(expected_recon.len() % 3, 0);
        if std::env::var_os("ZENAV1_SKIP_DECODER_TESTS").is_some() {
            eprintln!("444 {tag} decode test skipped by ZENAV1_SKIP_DECODER_TESTS");
            return;
        }
        let dir = scratch_dir().join(format!("r444_{tag}"));
        std::fs::create_dir_all(&dir).expect("create tag scratch dir");
        let obu_path = dir.join("stream.obu");
        let aom_out = dir.join("aomdec.yuv");
        let dav_out = dir.join("dav1d.yuv");
        std::fs::write(&obu_path, obu).expect("write stream");
        run_decoder(
            &std::env::var("AOMDEC").unwrap_or_else(|_| "aomdec".into()),
            &[
                "--rawvideo".into(),
                format!("--output-bit-depth={bd}"),
                "-o".into(),
                aom_out.to_string_lossy().into_owned(),
                obu_path.to_string_lossy().into_owned(),
            ],
            tag,
        );
        run_decoder(
            &std::env::var("DAV1D").unwrap_or_else(|_| "dav1d".into()),
            &[
                "-q".into(),
                "-i".into(),
                obu_path.to_string_lossy().into_owned(),
                "-o".into(),
                dav_out.to_string_lossy().into_owned(),
            ],
            tag,
        );
        let aom_bytes = std::fs::read(&aom_out).expect("aomdec output");
        let dav_bytes = std::fs::read(&dav_out).expect("dav1d output");
        assert_eq!(
            aom_bytes.len(),
            expected_recon.len(),
            "{tag}: unexpected YUV length"
        );
        assert_eq!(
            dav_bytes, aom_bytes,
            "{tag}: dav1d != aomdec reconstruction"
        );
        assert_eq!(
            aom_bytes, expected_recon,
            "{tag}: encoder recon != decoder reconstruction"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    let crop_u8 =
        |planes: &(Vec<u8>, Vec<u8>, Vec<u8>), stride: usize, w: usize, h: usize| -> Vec<u8> {
            let mut out = Vec::with_capacity(3 * w * h);
            for p in [&planes.0, &planes.1, &planes.2] {
                for r in 0..h {
                    out.extend_from_slice(&p[r * stride..r * stride + w]);
                }
            }
            out
        };

    let crop_u16_le =
        |planes: &(Vec<u16>, Vec<u16>, Vec<u16>), stride: usize, w: usize, h: usize| -> Vec<u8> {
            let mut out = Vec::with_capacity(6 * w * h);
            for p in [&planes.0, &planes.1, &planes.2] {
                for r in 0..h {
                    for &s in &p[r * stride..r * stride + w] {
                        out.extend_from_slice(&s.to_le_bytes());
                    }
                }
            }
            out
        };

    for (tag, w, h, tile_cols_log2, workers) in [
        ("b8_64x64", 64usize, 64usize, 0u8, 1usize),
        ("b8_128x64_2c", 128, 64, 1, 2),
    ] {
        let grad = |plane: usize| -> Vec<u8> {
            (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    match plane {
                        0 => ((y * 255 / h.max(1)) ^ ((x * 3) & 0x3f)) as u8,
                        1 => 128u8.wrapping_add(((x + y) & 0x1f) as u8),
                        _ => 128u8.wrapping_sub(((x ^ y) & 0x1f) as u8),
                    }
                })
                .collect()
        };
        let (y, u, v) = (grad(0), grad(1), grad(2));
        let mut p = EncodePipeline::new(
            w as u32,
            h as u32,
            0,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 55,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(8)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_sb_size(Some(64))
        .with_tile_rows_log2(0)
        .with_tile_cols_log2(tile_cols_log2)
        .with_thread_count(workers)
        .with_recon_output(true);
        p.hdr.tune = 1;
        p.hdr.sharpness = 7;
        p.hdr.screen_content_mode = Some(0);
        let obu = p
            .try_encode_frame_444(&y, &u, &v, w)
            .unwrap_or_else(|e| panic!("{tag}: encode failed: {e}"));
        let recon = crop_u8(
            p.last_recon.as_ref().expect("8-bit recon"),
            p.width as usize,
            w,
            h,
        );
        assert_444_recon_matches_decoders(tag, &obu, &recon, 8);
    }

    for (tag, w, h) in [
        ("b10_128x128_2x2", 128usize, 128usize),
        ("b10_132x132_2x2", 132, 132),
    ] {
        let grad = |plane: usize| -> Vec<u16> {
            (0..w * h)
                .map(|idx| {
                    let x = idx % w;
                    let y = idx / w;
                    let wave = ((x * (3 + plane) + y * (2 + plane)) >> (4 + plane)) & 31;
                    (320 + (x >> 5) % 64 + (y >> 5) % 64 + wave + ((x ^ y) & 3) + plane * 43) as u16
                })
                .collect()
        };
        let (y, u, v) = (grad(0), grad(1), grad(2));
        let mut p = EncodePipeline::new(
            w as u32,
            h as u32,
            2,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 55,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(10)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_sb_size(Some(64))
        .with_tile_rows_log2(1)
        .with_tile_cols_log2(1)
        .with_thread_count(2)
        .with_recon_output(true);
        p.hdr.tune = 1;
        p.hdr.screen_content_mode = Some(0);
        let obu = p
            .try_encode_frame_444_hbd(&y, &u, &v, w)
            .unwrap_or_else(|e| panic!("{tag}: encode failed: {e}"));
        let recon = crop_u16_le(
            p.last_recon10_final.as_ref().expect("10-bit recon"),
            p.width as usize,
            w,
            h,
        );
        assert_444_recon_matches_decoders(tag, &obu, &recon, 10);
    }
}
