//! Stage 3 facade, policy, AVIF container, and pure-Rust (`rav1d-safe`) +
//! external (`avifdec -c dav1d` / `avifdec -c aom`) verification for 12-bit
//! AV1 Profile 2 stills.

use zenav1_svt::avif::{
    AvifEncoder, ChromaSubsampling, EncodeError, EncodingPolicy, FilmGrainConfig, SvtReference,
    SvtTune,
};
use zenpixels::{
    BitPacking, Cicp, PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleStride, SampleType,
};

fn make_u12_plane(w: usize, h: usize, stride: usize, seed: usize) -> Vec<u16> {
    let mut buf = vec![0xFFFFu16; h * stride]; // poison padding
    for y in 0..h {
        for x in 0..w {
            let base = ((x * 4095) / w.max(1) + (y * 4095) / h.max(1)) / 2;
            let wave = ((x * 59 + y * 107 + seed * 251) % 768) as isize - 384;
            buf[y * stride + x] = (base as isize + wave).clamp(0, 4095) as u16;
        }
    }
    buf
}

fn crop_strided(buf: &[u16], w: usize, h: usize, stride: usize) -> Vec<u16> {
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        out.extend_from_slice(&buf[y * stride..y * stride + w]);
    }
    out
}

fn decode_rav1d_12(obu: &[u8]) -> (usize, usize, Vec<Vec<u16>>) {
    use rav1d_safe::{Decoder, Planes, Settings};
    let mut settings = Settings::default();
    settings.threads = 1;
    let mut dec = Decoder::with_settings(settings).unwrap();
    let frame = match dec.decode(obu).unwrap() {
        Some(f) => f,
        None => dec
            .flush()
            .unwrap()
            .into_iter()
            .next()
            .expect("12-bit Profile 2 OBU must decode to a frame"),
    };
    assert_eq!(frame.bit_depth(), 12, "decoded frame bit_depth must be 12");
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let planes = match frame.planes() {
        Planes::Depth16(p) => {
            let mut out = vec![p.y().rows().flatten().copied().collect()];
            if let Some(u) = p.u() {
                out.push(u.rows().flatten().copied().collect());
            }
            if let Some(v) = p.v() {
                out.push(v.rows().flatten().copied().collect());
            }
            out
        }
        Planes::Depth8(_) => panic!("expected 16-bit output plane for 12-bit stream"),
    };
    (w, h, planes)
}

#[cfg(feature = "avif-container")]
fn verify_avif_mux_and_decode(
    obu: &[u8],
    w: u32,
    h: u32,
    subsampling: Option<ChromaSubsampling>,
    cicp: Cicp,
    tag: &str,
) {
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zenavif_serialize::constants::{
        ColorPrimaries, MatrixCoefficients, TransferCharacteristics,
    };
    static CTR: AtomicUsize = AtomicUsize::new(0);

    let cp = match cicp.color_primaries {
        1 => ColorPrimaries::Bt709,
        _ => ColorPrimaries::Unspecified,
    };
    let tc = match cicp.transfer_characteristics {
        1 => TransferCharacteristics::Bt709,
        13 => TransferCharacteristics::Srgb,
        _ => TransferCharacteristics::Unspecified,
    };
    let mc = match cicp.matrix_coefficients {
        0 => MatrixCoefficients::Rgb,
        1 => MatrixCoefficients::Bt709,
        _ => MatrixCoefficients::Unspecified,
    };

    let mut aviffy = zenavif_serialize::Aviffy::new();
    aviffy
        .set_strict_payload_agreement(true)
        .set_seq_profile(2)
        .set_color_primaries(cp)
        .set_transfer_characteristics(tc)
        .set_matrix_coefficients(mc)
        .set_full_color_range(cicp.full_range);
    match subsampling {
        None => {
            aviffy.set_monochrome(true);
            aviffy.set_chroma_subsampling((true, true));
        }
        Some(ChromaSubsampling::Yuv420) => {
            aviffy.set_chroma_subsampling((true, true));
        }
        Some(ChromaSubsampling::Yuv444) => {
            aviffy.set_chroma_subsampling((false, false));
        }
        Some(_) => unreachable!(),
    }
    let avif_bytes = aviffy.to_vec(obu, None, w, h, 12);

    let parsed = zenavif_parse::AvifParser::from_bytes(&avif_bytes)
        .unwrap_or_else(|e| panic!("{tag}: zenavif-parse failed: {e}"));
    let av1c = parsed
        .av1_config()
        .unwrap_or_else(|| panic!("{tag}: missing av1C box"));
    assert_eq!(av1c.profile, 2, "{tag}: av1C seq_profile must be 2");
    assert_eq!(av1c.bit_depth, 12, "{tag}: av1C bit_depth must be 12");
    match subsampling {
        None => assert!(av1c.monochrome, "{tag}: monochrome flag must be set"),
        Some(ChromaSubsampling::Yuv420) => {
            assert_eq!(
                (av1c.chroma_subsampling_x, av1c.chroma_subsampling_y),
                (1, 1)
            );
        }
        Some(ChromaSubsampling::Yuv444) => {
            assert_eq!(
                (av1c.chroma_subsampling_x, av1c.chroma_subsampling_y),
                (0, 0)
            );
        }
        Some(_) => unreachable!(),
    }

    // Verify independent avifdec (dav1d) and avifdec -c aom (libaom) byte-identical PNGs
    // whenever avifdec is installed on the host.
    let ver = Command::new("avifdec").arg("--version").output();
    let Ok(ver) = ver else {
        return;
    };
    if !ver.status.success() {
        return;
    }
    let ver_text = String::from_utf8_lossy(&ver.stdout);
    let id = CTR.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("zenav1_svt_bd12_avif_{}_{id}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let avif_path = dir.join("in.avif");
    let dav1d_png = dir.join("dav1d.png");
    let aom_png = dir.join("aom.png");
    std::fs::write(&avif_path, &avif_bytes).unwrap();

    let out_dav1d = Command::new("avifdec")
        .args([
            "-c",
            "dav1d",
            avif_path.to_str().unwrap(),
            dav1d_png.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out_dav1d.status.success(),
        "{tag}: avifdec -c dav1d failed:\n{}",
        String::from_utf8_lossy(&out_dav1d.stderr)
    );
    let dav1d_bytes = std::fs::read(&dav1d_png).unwrap();
    assert!(!dav1d_bytes.is_empty());

    if ver_text.contains("aom [enc/dec]") || ver_text.contains("aom [dec]") {
        let out_aom = Command::new("avifdec")
            .args([
                "-c",
                "aom",
                avif_path.to_str().unwrap(),
                aom_png.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out_aom.status.success(),
            "{tag}: avifdec -c aom failed:\n{}",
            String::from_utf8_lossy(&out_aom.stderr)
        );
        let aom_bytes = std::fs::read(&aom_png).unwrap();
        assert_eq!(
            dav1d_bytes, aom_bytes,
            "{tag}: avifdec dav1d vs aom PNG mismatch"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn facade_12bit_planar_420_444_rgb_mono_decode_with_rav1d_and_avif_container() {
    let (w, h) = (65u32, 67u32);
    let (wu, hu) = (w as usize, h as usize);
    let y_stride = wu + 7;
    let c_stride_420 = wu.div_ceil(2) + 5;
    let c_stride_444 = wu + 9;

    // 1. 12-bit 4:2:0 YCbCr (lossless + lossy)
    let y = make_u12_plane(wu, hu, y_stride, 1);
    let u420 = make_u12_plane(wu.div_ceil(2), hu.div_ceil(2), c_stride_420, 2);
    let v420 = make_u12_plane(wu.div_ceil(2), hu.div_ceil(2), c_stride_420, 3);
    let py = PlaneView::from_samples_strided(
        &y,
        w,
        h,
        SampleStride(y_stride),
        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let pu420 = PlaneView::from_samples_strided(
        &u420,
        w.div_ceil(2),
        h.div_ceil(2),
        SampleStride(c_stride_420),
        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    let pv420 = PlaneView::from_samples_strided(
        &v420,
        w.div_ceil(2),
        h.div_ceil(2),
        SampleStride(c_stride_420),
        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    let view_420 = PlanarView::new(w, h, &[py, pu420, pv420]).unwrap();

    for (lossless, speed, tag) in [(true, 10, "420_lossless"), (false, 6, "420_lossy")] {
        let cicp = Cicp::new(1, 1, 1, true);
        let enc = AvifEncoder::new()
            .with_bit_depth(12)
            .with_chroma_subsampling(ChromaSubsampling::Yuv420)
            .with_cicp(cicp)
            .with_speed(speed)
            .with_quality(75.0)
            .with_lossless(lossless);
        let out = enc.encode_planar(&view_420).unwrap();
        assert_eq!(out.bit_depth(), 12);
        let (dw, dh, planes) = decode_rav1d_12(out.data());
        assert_eq!((dw as u32, dh as u32), (w, h));
        assert_eq!(planes.len(), 3);
        if lossless {
            assert_eq!(planes[0], crop_strided(&y, wu, hu, y_stride));
            assert_eq!(
                planes[1],
                crop_strided(&u420, wu.div_ceil(2), hu.div_ceil(2), c_stride_420)
            );
            assert_eq!(
                planes[2],
                crop_strided(&v420, wu.div_ceil(2), hu.div_ceil(2), c_stride_420)
            );
        }
        let _ = tag;
        #[cfg(feature = "avif-container")]
        verify_avif_mux_and_decode(out.data(), w, h, Some(ChromaSubsampling::Yuv420), cicp, tag);
    }

    // 2. 12-bit 4:4:4 RGB-identity ([R, G, B], Cicp::SRGB, lossless + lossy)
    let r = make_u12_plane(wu, hu, c_stride_444, 4);
    let g = make_u12_plane(wu, hu, y_stride, 5);
    let b = make_u12_plane(wu, hu, c_stride_444, 6);
    let pr = PlaneView::from_samples_strided(
        &r,
        w,
        h,
        SampleStride(c_stride_444),
        PlaneFormat::new(PlaneRole::R, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let pg = PlaneView::from_samples_strided(
        &g,
        w,
        h,
        SampleStride(y_stride),
        PlaneFormat::new(PlaneRole::G, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let pb = PlaneView::from_samples_strided(
        &b,
        w,
        h,
        SampleStride(c_stride_444),
        PlaneFormat::new(PlaneRole::B, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let view_rgb = PlanarView::new(w, h, &[pr, pg, pb]).unwrap();

    for (lossless, speed, tag) in [(true, 10, "444_rgb_lossless"), (false, 6, "444_rgb_lossy")] {
        let cicp = Cicp::SRGB;
        let enc = AvifEncoder::new()
            .with_reference(SvtReference::Ratchet)
            .with_bit_depth(12)
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .with_cicp(cicp)
            .with_speed(speed)
            .with_quality(80.0)
            .with_lossless(lossless);
        let out = enc.encode_planar(&view_rgb).unwrap();
        let (dw, dh, planes) = decode_rav1d_12(out.data());
        assert_eq!((dw as u32, dh as u32), (w, h));
        assert_eq!(planes.len(), 3);
        if lossless {
            // AV1 Identity/RGB coded order is G, B, R.
            assert_eq!(planes[0], crop_strided(&g, wu, hu, y_stride));
            assert_eq!(planes[1], crop_strided(&b, wu, hu, c_stride_444));
            assert_eq!(planes[2], crop_strided(&r, wu, hu, c_stride_444));
        }
        let _ = tag;
        #[cfg(feature = "avif-container")]
        verify_avif_mux_and_decode(out.data(), w, h, Some(ChromaSubsampling::Yuv444), cicp, tag);
    }

    // 3. 12-bit Monochrome (lossless + lossy)
    let view_mono = PlanarView::new(w, h, &[py]).unwrap();
    for (lossless, speed, tag) in [(true, 10, "mono_lossless"), (false, 6, "mono_lossy")] {
        let cicp = Cicp::new(2, 2, 2, true);
        let enc = AvifEncoder::new()
            .with_bit_depth(12)
            .with_cicp(cicp)
            .with_speed(speed)
            .with_quality(75.0)
            .with_lossless(lossless);
        let out = enc.encode_planar(&view_mono).unwrap();
        let (dw, dh, planes) = decode_rav1d_12(out.data());
        assert_eq!((dw as u32, dh as u32), (w, h));
        assert_eq!(planes.len(), 1);
        if lossless {
            assert_eq!(planes[0], crop_strided(&y, wu, hu, y_stride));
        }
        let _ = tag;
        #[cfg(feature = "avif-container")]
        verify_avif_mux_and_decode(out.data(), w, h, None, cicp, tag);
    }

    // 4. 12-bit QP 63 (quality 1.0) full-swing 0/4095 with SvtTune::Iq on
    //    Mainline431 4:2:0 and Ratchet 4:4:4.
    let (sw, sh) = (64u32, 64u32);
    let swing_y: Vec<u16> = (0..(sw * sh) as usize)
        .map(|i| {
            if (i + i / sw as usize).is_multiple_of(2) {
                0
            } else {
                4095
            }
        })
        .collect();
    let swing_c420: Vec<u16> = (0..((sw / 2) * (sh / 2)) as usize)
        .map(|i| if i.is_multiple_of(2) { 0 } else { 4095 })
        .collect();
    let py_s = PlaneView::from_samples(
        &swing_y,
        sw,
        sh,
        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let pu_s420 = PlaneView::from_samples(
        &swing_c420,
        sw / 2,
        sh / 2,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    let pv_s420 = PlaneView::from_samples(
        &swing_c420,
        sw / 2,
        sh / 2,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    let view_s420 = PlanarView::new(sw, sh, &[py_s, pu_s420, pv_s420]).unwrap();
    let out_m420 = AvifEncoder::new()
        .with_reference(SvtReference::Mainline431)
        .with_tune(SvtTune::Iq)
        .with_bit_depth(12)
        .with_chroma_subsampling(ChromaSubsampling::Yuv420)
        .with_cicp(Cicp::new(1, 1, 1, true))
        .with_speed(6)
        .with_quality(1.0)
        .encode_planar(&view_s420)
        .unwrap();
    let (dw, dh, planes) = decode_rav1d_12(out_m420.data());
    assert_eq!((dw as u32, dh as u32, planes.len()), (sw, sh, 3));

    let pu_s444 = PlaneView::from_samples(
        &swing_y,
        sw,
        sh,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let pv_s444 = PlaneView::from_samples(
        &swing_y,
        sw,
        sh,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let view_s444 = PlanarView::new(sw, sh, &[py_s, pu_s444, pv_s444]).unwrap();
    let out_r444 = AvifEncoder::new()
        .with_reference(SvtReference::Ratchet)
        .with_tune(SvtTune::Iq)
        .with_bit_depth(12)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_cicp(Cicp::new(1, 1, 1, true))
        .with_speed(6)
        .with_quality(1.0)
        .encode_planar(&view_s444)
        .unwrap();
    let (dw, dh, planes) = decode_rav1d_12(out_r444.data());
    assert_eq!((dw as u32, dh as u32, planes.len()), (sw, sh, 3));
}

#[test]
fn facade_12bit_policy_and_envelope_refusals() {
    // 1. SvtParity refuses 12-bit for both references.
    for reference in [SvtReference::Mainline431, SvtReference::Ratchet] {
        let err = AvifEncoder::new()
            .with_reference(reference)
            .with_policy(EncodingPolicy::SvtParity(reference))
            .with_bit_depth(12)
            .validate_configuration()
            .unwrap_err();
        assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
    }

    // 2. 12-bit film grain and VMAF tune refused.
    assert!(
        AvifEncoder::new()
            .with_bit_depth(12)
            .with_film_grain(FilmGrainConfig::denoise(8))
            .validate_configuration()
            .is_err()
    );
    assert!(
        AvifEncoder::new()
            .with_bit_depth(12)
            .with_tune(SvtTune::Vmaf)
            .validate_configuration()
            .is_err()
    );

    // 3. 12-bit 4:4:4 on Mainline431 refused.
    assert!(
        AvifEncoder::new()
            .with_reference(SvtReference::Mainline431)
            .with_bit_depth(12)
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .validate_configuration()
            .is_err()
    );

    // 4. Wrong packing (U10_LSB) and out-of-range sample (>= 4096) refused on 12-bit.
    let (w, h) = (16u32, 16u32);
    let mut samples = vec![2048u16; (w * h) as usize];
    let bad_packing = PlaneView::from_samples(
        &samples,
        w,
        h,
        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(BitPacking::U10_LSB)
            .unwrap(),
    )
    .unwrap();
    let bad_view = PlanarView::new(w, h, &[bad_packing]).unwrap();
    assert!(
        AvifEncoder::new()
            .with_bit_depth(12)
            .encode_planar(&bad_view)
            .is_err()
    );

    samples[0] = 4096;
    let oob_plane = PlaneView::from_samples(
        &samples,
        w,
        h,
        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(BitPacking::U12_LSB)
            .unwrap(),
    )
    .unwrap();
    let oob_view = PlanarView::new(w, h, &[oob_plane]).unwrap();
    assert!(
        AvifEncoder::new()
            .with_bit_depth(12)
            .encode_planar(&oob_view)
            .is_err()
    );

    // 5. 12-bit video (intra_period != 1) and superres refused on EncodePipeline.
    {
        use svtav1_encoder::pipeline::EncodePipeline;
        use svtav1_encoder::rate_control::RcConfig;
        let y = vec![2048u16; 32 * 32];
        let mut video =
            EncodePipeline::new(32, 32, 6, RcConfig::default(), 0, 10).with_bit_depth(12);
        assert!(video.try_encode_frame_hbd(&y, 32).is_err());

        let mut sr = EncodePipeline::new(32, 32, 6, RcConfig::default(), 0, 1)
            .with_bit_depth(12)
            .with_superres(12);
        assert!(sr.try_encode_frame_hbd(&y, 32).is_err());

        let mut p10 = EncodePipeline::new(32, 32, 10, RcConfig::default(), 0, 1)
            .with_reference(SvtReference::Ratchet)
            .with_bit_depth(12)
            .with_chroma_format(Some(svtav1_types::chroma::ChromaFormat::Yuv444));
        assert!(p10.try_encode_frame_444_hbd(&y, &y, &y, 32).is_err());
    }

    // 6. 12-bit animation refused under avif-container.
    #[cfg(feature = "avif-container")]
    {
        use zenav1_svt::avif::animation::{
            AnimationOptions, AnimationTiming, PlanarAnimationFrame,
        };
        let y = vec![2048u16; (w * h) as usize];
        let p = PlaneView::from_samples(
            &y,
            w,
            h,
            PlaneFormat::new(PlaneRole::Y, SampleType::U16)
                .try_with_packing(BitPacking::U12_LSB)
                .unwrap(),
        )
        .unwrap();
        let view = PlanarView::new(w, h, &[p]).unwrap();
        let frames = [PlanarAnimationFrame {
            view,
            duration: 100,
        }];
        assert!(
            AvifEncoder::new()
                .with_bit_depth(12)
                .encode_animation_planar(
                    &frames,
                    AnimationTiming { timescale: 1000 },
                    &AnimationOptions::new(),
                )
                .is_err()
        );
    }
}
