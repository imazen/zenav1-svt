use svtav1_encoder::pipeline::EncodePipeline;
use svtav1_encoder::rate_control::{RcConfig, RcMode};
use svtav1_types::chroma::ChromaFormat;
use zenav1_svt::avif::{
    AvifEncoder, ChromaSubsampling, EncodeError, EncodingPolicy, NativePreset, StillInputFormat,
    SvtReference, SvtTune,
};
use zenpixels::{
    BitPacking, Cicp, MatrixCoefficients, PlanarView, PlaneFormat, PlaneRole, PlaneView,
    SampleStride, SampleType, SignalRange,
};

fn pattern_u8(w: usize, h: usize, bias: usize) -> Vec<u8> {
    (0..h)
        .flat_map(|r| (0..w).map(move |c| (((r * 13 + c * 7 + bias) % 210) + 20) as u8))
        .collect()
}

fn pattern_u16_10(w: usize, h: usize, bias: usize) -> Vec<u16> {
    (0..h)
        .flat_map(|r| (0..w).map(move |c| (((r * 53 + c * 29 + bias * 11) % 900) + 40) as u16))
        .collect()
}

fn pad_u8(src: &[u8], w: usize, h: usize, stride: usize, fill: u8) -> Vec<u8> {
    let mut out = vec![fill; (h - 1) * stride + w];
    for r in 0..h {
        out[r * stride..r * stride + w].copy_from_slice(&src[r * w..r * w + w]);
    }
    out
}

fn pad_u16(src: &[u16], w: usize, h: usize, stride: usize, fill: u16) -> Vec<u16> {
    let mut out = vec![fill; (h - 1) * stride + w];
    for r in 0..h {
        out[r * stride..r * stride + w].copy_from_slice(&src[r * w..r * w + w]);
    }
    out
}

#[test]
fn chroma_and_cicp_roundtrips_and_refusals() {
    for fmt in [
        ChromaFormat::Yuv400,
        ChromaFormat::Yuv420,
        ChromaFormat::Yuv422,
        ChromaFormat::Yuv444,
    ] {
        let zp: zenav1_svt::zenpixels::ChromaSubsampling = fmt.into();
        assert_eq!(ChromaFormat::try_from(zp).unwrap(), fmt);
    }
    assert!(matches!(
        ChromaFormat::try_from(zenav1_svt::zenpixels::ChromaSubsampling::Yuv440),
        Err(svtav1_types::EncodeError::UnsupportedConfig(_))
    ));
    assert!(matches!(
        ChromaFormat::try_from(zenav1_svt::zenpixels::ChromaSubsampling::Yuv411),
        Err(svtav1_types::EncodeError::UnsupportedConfig(_))
    ));

    for cs in [ChromaSubsampling::Yuv420, ChromaSubsampling::Yuv444] {
        let zp: zenav1_svt::zenpixels::ChromaSubsampling = cs.into();
        assert_eq!(ChromaSubsampling::try_from(zp).unwrap(), cs);
    }
    assert!(matches!(
        ChromaSubsampling::try_from(zenav1_svt::zenpixels::ChromaSubsampling::Mono)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    let cicp = Cicp::new(12, 16, 9, true);
    let enc = AvifEncoder::new().with_cicp(cicp);
    assert_eq!(enc.cicp(), cicp);

    let pipe = EncodePipeline::new(
        16,
        16,
        8,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 32,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_cicp(cicp);
    assert_eq!(pipe.cicp(), cicp);
}

#[test]
fn encode_planar_8bit_mono_420_444_match_strided_with_poison_padding() {
    let (w, h) = (35usize, 29usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y = pattern_u8(w, h, 3);
    let u = pattern_u8(cw, ch, 41);
    let v = pattern_u8(cw, ch, 89);

    let ys = w + 7;
    let us = cw + 5;
    let vs = cw + 9;
    let yp = pad_u8(&y, w, h, ys, 0xA5);
    let up = pad_u8(&u, cw, ch, us, 0x5A);
    let vp = pad_u8(&v, cw, ch, vs, 0xC3);

    let enc = AvifEncoder::new().with_speed(8).with_quality(70.0);

    // Monochrome
    let y_view = PlaneView::from_samples_strided(
        &yp,
        w as u32,
        h as u32,
        SampleStride(ys),
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let mono_view = PlanarView::new(w as u32, h as u32, &[y_view]).unwrap();
    let mono_planar = enc.encode_planar(&mono_view).unwrap();
    let mono_raw = enc.encode_y8(&y, w as u32, h as u32, w as u32).unwrap();
    assert_eq!(mono_planar.into_data(), mono_raw.into_data());

    // 4:2:0
    let cb_view = PlaneView::from_samples_strided(
        &up,
        cw as u32,
        ch as u32,
        SampleStride(us),
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling_420(),
    )
    .unwrap();
    let cr_view = PlaneView::from_samples_strided(
        &vp,
        cw as u32,
        ch as u32,
        SampleStride(vs),
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling_420(),
    )
    .unwrap();
    // Pass Cr before Cb to ensure role lookup is order-independent.
    let yuv420_view = PlanarView::new(w as u32, h as u32, &[y_view, cr_view, cb_view])
        .unwrap()
        .with_matrix_coefficients(MatrixCoefficients::BT709)
        .with_range_override(SignalRange::Narrow);
    let res_420 = enc.encode_planar(&yuv420_view).unwrap();
    let res_420_tight = enc
        .encode_yuv420(&y, &u, &v, w as u32, h as u32, w as u32)
        .unwrap();
    let res_420_strided = enc
        .encode_yuv420_strided(
            &yp, ys as u32, &up, us as u32, &vp, vs as u32, w as u32, h as u32,
        )
        .unwrap();
    assert_eq!(res_420.data(), res_420_tight.into_data());
    assert_eq!(res_420.data(), res_420_strided.into_data());

    // 4:4:4
    let u444 = pattern_u8(w, h, 77);
    let v444 = pattern_u8(w, h, 141);
    let u444s = w + 11;
    let v444s = w + 3;
    let u444p = pad_u8(&u444, w, h, u444s, 0x33);
    let v444p = pad_u8(&v444, w, h, v444s, 0x77);
    let cb444 = PlaneView::from_samples_strided(
        &u444p,
        w as u32,
        h as u32,
        SampleStride(u444s),
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8),
    )
    .unwrap();
    let cr444 = PlaneView::from_samples_strided(
        &v444p,
        w as u32,
        h as u32,
        SampleStride(v444s),
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8),
    )
    .unwrap();
    let yuv444_view = PlanarView::new(w as u32, h as u32, &[y_view, cb444, cr444]).unwrap();
    let enc444 = enc
        .clone()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444);
    let res_444 = enc444.encode_planar(&yuv444_view).unwrap();
    let res_444_raw = enc444
        .encode_yuv444([&y, &u444, &v444], w as u32, h as u32, [w as u32; 3])
        .unwrap();
    assert_eq!(res_444.into_data(), res_444_raw.into_data());
}

#[test]
fn encode_planar_10bit_ignores_out_of_range_slack_and_matches_tight() {
    let (w, h) = (32usize, 32usize);
    let (cw, ch) = (w / 2, h / 2);
    let y = pattern_u16_10(w, h, 5);
    let u = pattern_u16_10(cw, ch, 19);
    let v = pattern_u16_10(cw, ch, 61);

    let ys = w + 5;
    let us = cw + 3;
    let vs = cw + 7;
    // Poison padding with 0xFFFF (out-of-10-bit range) — must never be read!
    let yp = pad_u16(&y, w, h, ys, 0xFFFF);
    let up = pad_u16(&u, cw, ch, us, 0xFFFF);
    let vp = pad_u16(&v, cw, ch, vs, 0xFFFF);

    let y_fmt = PlaneFormat::new(PlaneRole::Y, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap();
    let cb_fmt = PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap()
        .with_subsampling_420();
    let cr_fmt = PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap()
        .with_subsampling_420();

    let y_pv =
        PlaneView::from_samples_strided(&yp, w as u32, h as u32, SampleStride(ys), y_fmt).unwrap();
    let cb_pv =
        PlaneView::from_samples_strided(&up, cw as u32, ch as u32, SampleStride(us), cb_fmt)
            .unwrap();
    let cr_pv =
        PlaneView::from_samples_strided(&vp, cw as u32, ch as u32, SampleStride(vs), cr_fmt)
            .unwrap();
    let view_420 = PlanarView::new(w as u32, h as u32, &[y_pv, cb_pv, cr_pv]).unwrap();

    let enc10 = AvifEncoder::new()
        .with_bit_depth(10)
        .with_speed(NativePreset::new(6).unwrap());
    let encoded_420 = enc10.encode_planar(&view_420).unwrap();

    let y_tight_pv = PlaneView::from_samples(&y, w as u32, h as u32, y_fmt).unwrap();
    let cb_tight_pv = PlaneView::from_samples(&u, cw as u32, ch as u32, cb_fmt).unwrap();
    let cr_tight_pv = PlaneView::from_samples(&v, cw as u32, ch as u32, cr_fmt).unwrap();
    let tight_view_420 =
        PlanarView::new(w as u32, h as u32, &[y_tight_pv, cb_tight_pv, cr_tight_pv]).unwrap();
    assert_eq!(
        encoded_420.data(),
        enc10.encode_planar(&tight_view_420).unwrap().into_data()
    );

    let mut luma_bands = zenpixels::PlaneBuf::new_banded(
        w as u32,
        h as u32,
        y_fmt,
        zenpixels::BandSizing::RowsPerBand(8),
    )
    .unwrap();
    let mut luma_view = luma_bands.as_view_mut();
    for (row, samples) in y.chunks_exact(w).enumerate() {
        luma_view
            .row_as_mut::<u16>(row as u32)
            .unwrap()
            .copy_from_slice(samples);
    }
    let banded_luma = luma_bands.as_view();
    assert!(banded_luma.is_banded());
    let banded_view_420 =
        PlanarView::new(w as u32, h as u32, &[banded_luma, cb_pv, cr_pv]).unwrap();
    assert_eq!(
        encoded_420.data(),
        enc10.encode_planar(&banded_view_420).unwrap().into_data()
    );

    let mut raw_pipe = EncodePipeline::new(
        w as u32,
        h as u32,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: AvifEncoder::quality_to_qp_static(75.0),
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(10)
    .with_chroma_420(true)
    .with_cicp(enc10.cicp());
    raw_pipe.hdr.tune = SvtTune::Psnr.to_raw();
    let raw_tight = raw_pipe.try_encode_frame_420_hbd(&y, &u, &v, w).unwrap();
    assert_eq!(encoded_420.data(), raw_tight);

    // 10-bit Ratchet 4:4:4 still via encode_planar (encode_yuv444 refuses 10-bit).
    let u444 = pattern_u16_10(w, h, 31);
    let v444 = pattern_u16_10(w, h, 97);
    let u444p = pad_u16(&u444, w, h, w + 4, 0xFFFF);
    let v444p = pad_u16(&v444, w, h, w + 6, 0xFFFF);
    let fmt444_cb = PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap();
    let fmt444_cr = PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap();
    let cb444 =
        PlaneView::from_samples_strided(&u444p, w as u32, h as u32, SampleStride(w + 4), fmt444_cb)
            .unwrap();
    let cr444 =
        PlaneView::from_samples_strided(&v444p, w as u32, h as u32, SampleStride(w + 6), fmt444_cr)
            .unwrap();
    let view_444 = PlanarView::new(w as u32, h as u32, &[y_pv, cb444, cr444]).unwrap();

    let cb444_tight = PlaneView::from_samples(&u444, w as u32, h as u32, fmt444_cb).unwrap();
    let cr444_tight = PlaneView::from_samples(&v444, w as u32, h as u32, fmt444_cr).unwrap();
    let tight_view_444 =
        PlanarView::new(w as u32, h as u32, &[y_tight_pv, cb444_tight, cr444_tight]).unwrap();

    let enc10_ratchet444 = AvifEncoder::new()
        .with_reference(SvtReference::Ratchet)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(8).unwrap())
        .with_chroma_subsampling(ChromaSubsampling::Yuv444);
    let r444 = enc10_ratchet444.encode_planar(&view_444).unwrap();
    assert_eq!(r444.bit_depth(), 10);
    assert_eq!(
        r444.into_data(),
        enc10_ratchet444
            .encode_planar(&tight_view_444)
            .unwrap()
            .into_data()
    );
    assert!(
        enc10_ratchet444
            .encode_yuv444([&[0u8; 32 * 32]; 3], 32, 32, [32; 3])
            .is_err()
    );

    // Monochrome 10-bit PlanarView
    let mono10 = PlanarView::new(w as u32, h as u32, &[y_pv]).unwrap();
    let enc_mono10 = AvifEncoder::new().with_bit_depth(10).with_speed(8);
    assert!(!enc_mono10.encode_planar(&mono10).unwrap().data().is_empty());
}

#[test]
fn planar_rgb_identity_444_routes_gbr_and_preserves_lossless_channels() {
    let (w, h) = (16usize, 16usize);
    let r = pattern_u8(w, h, 10);
    let g = pattern_u8(w, h, 80);
    let b = pattern_u8(w, h, 150);

    let r_pv = PlaneView::from_samples(
        &r,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::R, SampleType::U8),
    )
    .unwrap();
    let g_pv = PlaneView::from_samples(
        &g,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::G, SampleType::U8),
    )
    .unwrap();
    let b_pv = PlaneView::from_samples(
        &b,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::B, SampleType::U8),
    )
    .unwrap();

    let rgb_view = PlanarView::new(w as u32, h as u32, &[r_pv, g_pv, b_pv])
        .unwrap()
        .with_color(zenav1_svt::zenpixels::ColorSpace::SRGB)
        .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
        .with_range_override(SignalRange::Full);
    let bgr_order_view = PlanarView::new(w as u32, h as u32, &[b_pv, g_pv, r_pv])
        .unwrap()
        .with_color(zenav1_svt::zenpixels::ColorSpace::SRGB)
        .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
        .with_range_override(SignalRange::Full);

    let enc = AvifEncoder::new()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_lossless(true)
        .with_speed(8);
    let encoded = enc.encode_planar(&rgb_view).unwrap();
    let encoded_reordered = enc.encode_planar(&bgr_order_view).unwrap();
    assert_eq!(encoded.data(), encoded_reordered.into_data());

    // Must be byte-identical to GBR ordering via raw EncodePipeline and reconstruct lossless planes.
    let mut pipe = EncodePipeline::new(
        w as u32,
        h as u32,
        7,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 0,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_cicp(Cicp::SRGB)
    .with_recon_output(true);
    let raw = pipe.try_encode_planar(&rgb_view).unwrap();
    assert_eq!(encoded.data(), raw);
    let (rg, rb, rr) = pipe.last_recon.as_ref().unwrap();
    assert_eq!(rg.as_slice(), g.as_slice());
    assert_eq!(rb.as_slice(), b.as_slice());
    assert_eq!(rr.as_slice(), r.as_slice());
}

#[test]
fn planar_rejects_invalid_packing_roles_matrix_and_configs() {
    let (w, h) = (16usize, 16usize);
    let y8 = vec![128u8; w * h];
    let uv8 = vec![128u8; (w / 2) * (h / 2)];
    let y16 = vec![512u16; w * h];
    let uv16 = vec![512u16; (w / 2) * (h / 2)];

    let enc8 = AvifEncoder::new();
    let enc10 = AvifEncoder::new().with_bit_depth(10);

    // U16 Full & P010 rejected on 10-bit
    for bad_packing in [BitPacking::Full, BitPacking::P010] {
        let yf = PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(bad_packing)
            .unwrap();
        let uf = PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(bad_packing)
            .unwrap()
            .with_subsampling_420();
        let vf = PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(bad_packing)
            .unwrap()
            .with_subsampling_420();
        let view = PlanarView::new(
            w as u32,
            h as u32,
            &[
                PlaneView::from_samples(&y16, w as u32, h as u32, yf).unwrap(),
                PlaneView::from_samples(&uv16, (w / 2) as u32, (h / 2) as u32, uf).unwrap(),
                PlaneView::from_samples(&uv16, (w / 2) as u32, (h / 2) as u32, vf).unwrap(),
            ],
        )
        .unwrap();
        assert!(matches!(
            enc10
                .encode_planar(&view)
                .as_ref()
                .map_err(|error| error.error()),
            Err(EncodeError::UnsupportedConfig(_))
        ));
    }

    // Alpha rejected on single-stream encode_planar
    let view_with_alpha = PlanarView::new(
        w as u32,
        h as u32,
        &[
            PlaneView::from_samples(
                &y8,
                w as u32,
                h as u32,
                PlaneFormat::new(PlaneRole::Y, SampleType::U8),
            )
            .unwrap(),
            PlaneView::from_samples(
                &uv8,
                (w / 2) as u32,
                (h / 2) as u32,
                PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling_420(),
            )
            .unwrap(),
            PlaneView::from_samples(
                &uv8,
                (w / 2) as u32,
                (h / 2) as u32,
                PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling_420(),
            )
            .unwrap(),
            PlaneView::from_samples(
                &y8,
                w as u32,
                h as u32,
                PlaneFormat::new(PlaneRole::Alpha, SampleType::U8),
            )
            .unwrap(),
        ],
    )
    .unwrap();
    assert!(matches!(
        enc8.encode_planar(&view_with_alpha)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // RGB without Identity matrix rejected
    let rgb_bt709 = PlanarView::new(
        w as u32,
        h as u32,
        &[
            PlaneView::from_samples(
                &y8,
                w as u32,
                h as u32,
                PlaneFormat::new(PlaneRole::R, SampleType::U8),
            )
            .unwrap(),
            PlaneView::from_samples(
                &y8,
                w as u32,
                h as u32,
                PlaneFormat::new(PlaneRole::G, SampleType::U8),
            )
            .unwrap(),
            PlaneView::from_samples(
                &y8,
                w as u32,
                h as u32,
                PlaneFormat::new(PlaneRole::B, SampleType::U8),
            )
            .unwrap(),
        ],
    )
    .unwrap()
    .with_matrix_coefficients(MatrixCoefficients::BT709);
    let enc444 = AvifEncoder::new().with_chroma_subsampling(ChromaSubsampling::Yuv444);
    assert!(matches!(
        enc444
            .encode_planar(&rgb_bt709)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // SvtParity(Mainline431) refuses 4:4:4, while SvtParity(Ratchet) accepts 4:4:4
    let parity_mainline = AvifEncoder::new()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_policy(EncodingPolicy::svt_parity());
    assert!(
        parity_mainline
            .validate_configuration_for_input(16, 16, StillInputFormat::Yuv444)
            .is_err()
    );
    let parity_ratchet = AvifEncoder::new()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_policy(EncodingPolicy::SvtParity(SvtReference::Ratchet));
    parity_ratchet
        .validate_configuration_for_input(16, 16, StillInputFormat::Yuv444)
        .expect("Ratchet natively supports 4:4:4");

    // 4:4:4 encoder refuses encode_yuv420
    assert!(
        enc444
            .encode_yuv420(&y8, &uv8, &uv8, w as u32, h as u32, w as u32)
            .is_err()
    );

    // 4:2:0 refuses Identity matrix (including Cicp::SRGB) instead of triggering
    // sRGB-identity 4:4:4 implicit signaling in OBU sequence headers.
    let y_srgb = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let cb_srgb = PlaneView::from_samples(
        &uv8,
        (w / 2) as u32,
        (h / 2) as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling_420(),
    )
    .unwrap();
    let cr_srgb = PlaneView::from_samples(
        &uv8,
        (w / 2) as u32,
        (h / 2) as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling_420(),
    )
    .unwrap();
    let y420_srgb_view = PlanarView::new(w as u32, h as u32, &[y_srgb, cb_srgb, cr_srgb]).unwrap();
    let enc_srgb = AvifEncoder::new().with_cicp(Cicp::SRGB);
    assert!(matches!(
        enc_srgb
            .encode_planar(&y420_srgb_view)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    // Monochrome AV1 has implicit subsampling (1, 1) and must also reject MC_IDENTITY (0).
    let mono_srgb_view = PlanarView::new(w as u32, h as u32, &[y_srgb]).unwrap();
    assert!(matches!(
        enc_srgb
            .encode_planar(&mono_srgb_view)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    assert!(matches!(
        enc_srgb
            .encode_y8(&y8, w as u32, h as u32, w as u32)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    let y420_id_view = y420_srgb_view
        .clone()
        .with_matrix_coefficients(MatrixCoefficients::IDENTITY);
    assert!(matches!(
        AvifEncoder::new()
            .encode_planar(&y420_id_view)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // 4:4:4 sRGB identity (1/13/0) implies full range in AV1 and rejects limited range.
    let r_id = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::R, SampleType::U8),
    )
    .unwrap();
    let g_id = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::G, SampleType::U8),
    )
    .unwrap();
    let b_id = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::B, SampleType::U8),
    )
    .unwrap();
    let limited_srgb_view = PlanarView::new(w as u32, h as u32, &[r_id, g_id, b_id])
        .unwrap()
        .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
        .with_range_override(SignalRange::Narrow);
    let enc444_limited_srgb = AvifEncoder::new()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_color_space(1, 13, 0, false);
    assert!(matches!(
        enc444_limited_srgb
            .encode_planar(&limited_srgb_view)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
}

#[cfg(feature = "avif-container")]
#[test]
fn animation_planar_and_pixels_roundtrip_via_zenavif_parse() {
    use zenav1_svt::avif::animation::{
        AnimationFrame, AnimationOptions, AnimationTiming, MonochromeAnimationFrame,
        PlanarAnimationFrame,
    };
    use zenav1_svt::rgba::PixelAnimationFrame;
    use zenav1_svt::zenpixels::{ColorSpace, PixelFormat, PixelView, formats};

    let (w, h) = (24usize, 18usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y0 = pattern_u8(w, h, 1);
    let y1 = pattern_u8(w, h, 37);
    let u0 = pattern_u8(cw, ch, 11);
    let v0 = pattern_u8(cw, ch, 29);
    let a0 = pattern_u8(w, h, 99);
    let a1 = pattern_u8(w, h, 140);

    let y0_p = pad_u8(&y0, w, h, w + 4, 0xEE);
    let a0_p = pad_u8(&a0, w, h, w + 6, 0x11);
    let u0_p = pad_u8(&u0, cw, ch, cw + 3, 0x22);
    let v0_p = pad_u8(&v0, cw, ch, cw + 5, 0x33);

    let af0 = AnimationFrame {
        y: &y0_p,
        u: &u0,
        v: &v0,
        y_stride: w + 4,
        alpha: Some(&a0),
        duration: 100,
    };
    let pv_from_af = af0.as_planar_view(w as u32, h as u32).unwrap();
    assert_eq!(pv_from_af.planes().len(), 4);

    // Explicit strided planar animation with alpha on every plane padded
    fn make_420_alpha_view<'a>(
        w: usize,
        h: usize,
        cw: usize,
        ch: usize,
        yb: &'a [u8],
        yst: usize,
        u0_p: &'a [u8],
        us: usize,
        v0_p: &'a [u8],
        vs: usize,
        ab: &'a [u8],
        ast: usize,
    ) -> PlanarView<'a> {
        PlanarView::new(
            w as u32,
            h as u32,
            &[
                PlaneView::from_samples_strided(
                    yb,
                    w as u32,
                    h as u32,
                    SampleStride(yst),
                    PlaneFormat::new(PlaneRole::Y, SampleType::U8),
                )
                .unwrap(),
                PlaneView::from_samples_strided(
                    u0_p,
                    cw as u32,
                    ch as u32,
                    SampleStride(us),
                    PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling_420(),
                )
                .unwrap(),
                PlaneView::from_samples_strided(
                    v0_p,
                    cw as u32,
                    ch as u32,
                    SampleStride(vs),
                    PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling_420(),
                )
                .unwrap(),
                PlaneView::from_samples_strided(
                    ab,
                    w as u32,
                    h as u32,
                    SampleStride(ast),
                    PlaneFormat::new(PlaneRole::Alpha, SampleType::U8),
                )
                .unwrap(),
            ],
        )
        .unwrap()
    }

    let enc = AvifEncoder::new().with_speed(9).with_quality(65.0);
    let bytes = enc
        .encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: make_420_alpha_view(
                        w,
                        h,
                        cw,
                        ch,
                        &y0_p,
                        w + 4,
                        &u0_p,
                        cw + 3,
                        &v0_p,
                        cw + 5,
                        &a0_p,
                        w + 6,
                    ),
                    duration: 40,
                },
                PlanarAnimationFrame {
                    view: make_420_alpha_view(
                        w,
                        h,
                        cw,
                        ch,
                        &y1,
                        w,
                        &u0_p,
                        cw + 3,
                        &v0_p,
                        cw + 5,
                        &a1,
                        w,
                    ),
                    duration: 60,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .unwrap();

    let parsed = zenavif_parse::AvifParser::from_bytes(&bytes).unwrap();
    let info = parsed.animation_info().expect("animated AVIF");
    assert_eq!(info.frame_count, 2);
    assert!(info.has_alpha);

    // 10-bit planar animation via AnimationFrame<u16>::as_planar_view
    let y10_0 = pattern_u16_10(w, h, 3);
    let y10_1 = pattern_u16_10(w, h, 27);
    let u10 = pattern_u16_10(cw, ch, 11);
    let v10 = pattern_u16_10(cw, ch, 29);
    let a10 = pattern_u16_10(w, h, 50);
    let af10_0 = AnimationFrame {
        y: &y10_0,
        u: &u10,
        v: &v10,
        y_stride: w,
        alpha: Some(&a10),
        duration: 50,
    };
    let af10_1 = AnimationFrame {
        y: &y10_1,
        u: &u10,
        v: &v10,
        y_stride: w,
        alpha: Some(&a10),
        duration: 50,
    };
    let bytes10 = enc
        .clone()
        .with_bit_depth(10)
        .encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: af10_0.as_planar_view(w as u32, h as u32).unwrap(),
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: af10_1.as_planar_view(w as u32, h as u32).unwrap(),
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .unwrap();
    let parsed10 = zenavif_parse::AvifParser::from_bytes(&bytes10).unwrap();
    assert_eq!(parsed10.animation_info().unwrap().frame_count, 2);

    // MonochromeAnimationFrame::as_planar_view
    let maf = MonochromeAnimationFrame {
        y: &y0_p,
        y_stride: w + 4,
        alpha: None,
        duration: 30,
    };
    let mono_view = maf.as_planar_view(w as u32, h as u32).unwrap();
    let mono_bytes = enc
        .encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: mono_view.clone(),
                    duration: 30,
                },
                PlanarAnimationFrame {
                    view: mono_view,
                    duration: 30,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .unwrap();
    assert_eq!(
        zenavif_parse::AvifParser::from_bytes(&mono_bytes)
            .unwrap()
            .animation_info()
            .unwrap()
            .frame_count,
        2
    );

    // PixelView animation: strided BGRA (with transparent pixels) and opaque RGBA
    let bgra_stride = w * 4 + 12;
    let mut bgra0 = vec![0u8; h * bgra_stride];
    let mut bgra1 = vec![0u8; h * bgra_stride];
    for r in 0..h {
        for c in 0..w {
            let p = r * bgra_stride + c * 4;
            bgra0[p..p + 4].copy_from_slice(&[30, 120, 220, 200]);
            bgra1[p..p + 4].copy_from_slice(&[200, 80, 40, 255]);
        }
    }
    let px_frames = [
        PixelAnimationFrame {
            pixels: PixelView::new(
                &bgra0,
                w as u32,
                h as u32,
                bgra_stride,
                &formats::BGRA8_SRGB,
            )
            .unwrap(),
            duration_ms: 50,
        },
        PixelAnimationFrame {
            pixels: PixelView::new(
                &bgra1,
                w as u32,
                h as u32,
                bgra_stride,
                &formats::BGRA8_SRGB,
            )
            .unwrap(),
            duration_ms: 50,
        },
    ];
    let px_bytes = enc.encode_pixels_animation(&px_frames).unwrap();
    let px_parser = zenavif_parse::AvifParser::from_bytes(&px_bytes).unwrap();
    let px_parsed = px_parser.animation_info().unwrap();
    assert_eq!(px_parsed.frame_count, 2);
    assert!(px_parsed.has_alpha);
    assert_eq!(
        px_parser.color_info(),
        Some(&zenavif_parse::ColorInformation::Nclx {
            color_primaries: 1,
            transfer_characteristics: 13,
            matrix_coefficients: 6,
            full_range: false,
        })
    );

    // Premultiplied PixelView is rejected cleanly rather than compositing dark.
    let premul_fmt = PixelFormat::RGBA8_SRGB
        .with_alpha(zenav1_svt::zenpixels::AlphaMode::Premultiplied)
        .unwrap();
    let premul_frames = [PixelAnimationFrame {
        pixels: PixelView::new(&bgra0, w as u32, h as u32, bgra_stride, &premul_fmt).unwrap(),
        duration_ms: 50,
    }];
    assert!(matches!(
        enc.encode_pixels_animation(&premul_frames)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Full-range PlanarView metadata propagates into container + bitstream CICP, and
    // mixed CICP across animation frames is refused cleanly.
    let full_view0 = make_420_alpha_view(
        w,
        h,
        cw,
        ch,
        &y0_p,
        w + 4,
        &u0_p,
        cw + 3,
        &v0_p,
        cw + 5,
        &a0_p,
        w + 6,
    )
    .with_matrix_coefficients(MatrixCoefficients::BT709)
    .with_range_override(SignalRange::Full);
    let full_view1 = make_420_alpha_view(w, h, cw, ch, &y1, w, &u0, cw, &v0, cw, &a1, w)
        .with_matrix_coefficients(MatrixCoefficients::BT709)
        .with_range_override(SignalRange::Full);
    let full_anim = enc
        .encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: full_view0.clone(),
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: full_view1,
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .unwrap();
    let full_parser = zenavif_parse::AvifParser::from_bytes(&full_anim).unwrap();
    assert_eq!(
        full_parser.color_info(),
        Some(&zenavif_parse::ColorInformation::Nclx {
            color_primaries: 1,
            transfer_characteristics: 13,
            matrix_coefficients: 1,
            full_range: true,
        })
    );
    let limited_view1 = make_420_alpha_view(w, h, cw, ch, &y1, w, &u0, cw, &v0, cw, &a1, w)
        .with_matrix_coefficients(MatrixCoefficients::BT709)
        .with_range_override(SignalRange::Narrow);
    assert!(matches!(
        enc.encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: full_view0.clone(),
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: limited_view1,
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // PlanarView::effective_alpha() must agree with AnimationOptions::premultiplied_alpha and across frames.
    let premul_view0 = full_view0
        .clone()
        .with_alpha_override(zenav1_svt::zenpixels::AlphaMode::Premultiplied);
    let premul_view1 = make_420_alpha_view(w, h, cw, ch, &y1, w, &u0, cw, &v0, cw, &a1, w)
        .with_matrix_coefficients(MatrixCoefficients::BT709)
        .with_range_override(SignalRange::Full)
        .with_alpha_override(zenav1_svt::zenpixels::AlphaMode::Premultiplied);
    assert!(matches!(
        enc.encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: premul_view0.clone(),
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: premul_view1.clone(),
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    let premul_opts = AnimationOptions::new().with_premultiplied_alpha(true);
    let premul_anim = enc
        .encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: premul_view0.clone(),
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: premul_view1,
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &premul_opts,
        )
        .unwrap();
    assert!(
        zenavif_parse::AvifParser::from_bytes(&premul_anim)
            .unwrap()
            .premultiplied_alpha()
    );
    let straight_view1 = make_420_alpha_view(w, h, cw, ch, &y1, w, &u0, cw, &v0, cw, &a1, w)
        .with_matrix_coefficients(MatrixCoefficients::BT709)
        .with_range_override(SignalRange::Full)
        .with_alpha_override(zenav1_svt::zenpixels::AlphaMode::Straight);
    assert!(matches!(
        enc.encode_animation_planar(
            &[
                PlanarAnimationFrame {
                    view: premul_view0,
                    duration: 50,
                },
                PlanarAnimationFrame {
                    view: straight_view1.clone(),
                    duration: 50,
                },
            ],
            AnimationTiming { timescale: 1000 },
            &premul_opts,
        )
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    assert!(matches!(
        enc.encode_animation_planar(
            &[PlanarAnimationFrame {
                view: straight_view1.clone(),
                duration: 50,
            }],
            AnimationTiming { timescale: 1000 },
            &premul_opts,
        )
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // PlanarView with zeroed Alpha storage and AlphaMode::Opaque omits the alpha track.
    let zero_alpha = vec![0u8; w * h];
    let opaque_alpha_view =
        make_420_alpha_view(w, h, cw, ch, &y1, w, &u0, cw, &v0, cw, &zero_alpha, w)
            .with_matrix_coefficients(MatrixCoefficients::BT709)
            .with_range_override(SignalRange::Full)
            .with_alpha_override(zenav1_svt::zenpixels::AlphaMode::Opaque);
    let opaque_anim = enc
        .encode_animation_planar(
            &[PlanarAnimationFrame {
                view: opaque_alpha_view,
                duration: 50,
            }],
            AnimationTiming { timescale: 1000 },
            &AnimationOptions::default(),
        )
        .unwrap();
    assert!(
        !zenavif_parse::AvifParser::from_bytes(&opaque_anim)
            .unwrap()
            .animation_info()
            .unwrap()
            .has_alpha
    );

    // Opaque RGBA (BGRX/RGB8) omits alpha track
    let rgb_stride = w * 3 + 5;
    let rgb_buf = vec![140u8; h * rgb_stride];
    let fmt_rgb = PixelFormat::RGB8_SRGB;
    let rgb_frames = [
        PixelAnimationFrame {
            pixels: PixelView::new(&rgb_buf, w as u32, h as u32, rgb_stride, &fmt_rgb).unwrap(),
            duration_ms: 40,
        },
        PixelAnimationFrame {
            pixels: PixelView::new(&rgb_buf, w as u32, h as u32, rgb_stride, &fmt_rgb).unwrap(),
            duration_ms: 40,
        },
    ];
    let rgb_bytes = enc.encode_pixels_animation(&rgb_frames).unwrap();
    let rgb_parsed = zenavif_parse::AvifParser::from_bytes(&rgb_bytes)
        .unwrap()
        .animation_info()
        .unwrap();
    assert_eq!(rgb_parsed.frame_count, 2);
    assert!(!rgb_parsed.has_alpha);

    // Gray8 PixelView routes through monochrome animation and signals full-range Gray CICP.
    let gray_fmt = PixelFormat::GRAY8_SRGB;
    let gray_frames = [
        PixelAnimationFrame {
            pixels: PixelView::new(&y0_p, w as u32, h as u32, w + 4, &gray_fmt).unwrap(),
            duration_ms: 40,
        },
        PixelAnimationFrame {
            pixels: PixelView::new(&y1, w as u32, h as u32, w, &gray_fmt).unwrap(),
            duration_ms: 40,
        },
    ];
    let _ = ColorSpace::SRGB; // ensure import stays used if features vary
    let gray_bytes = enc.encode_pixels_animation(&gray_frames).unwrap();
    let gray_tight = [
        PixelAnimationFrame {
            pixels: PixelView::from_bytes(&y0, w as u32, h as u32, &gray_fmt).unwrap(),
            duration_ms: 40,
        },
        gray_frames[1].clone(),
    ];
    assert_eq!(
        gray_bytes,
        enc.encode_pixels_animation(&gray_tight).unwrap()
    );
    let mut gray_bands = zenpixels::PixelBuf::new_banded(
        w as u32,
        h as u32,
        gray_fmt.clone(),
        zenpixels::BandSizing::RowsPerBand(8),
    )
    .unwrap();
    for (row, samples) in y0.chunks_exact(w).enumerate() {
        gray_bands.row_mut(row as u32).copy_from_slice(samples);
    }
    let gray_banded_frame = gray_bands.as_view();
    assert!(gray_banded_frame.is_banded());
    let gray_banded = [
        PixelAnimationFrame {
            pixels: gray_banded_frame,
            duration_ms: 40,
        },
        gray_frames[1].clone(),
    ];
    assert_eq!(
        gray_bytes,
        enc.encode_pixels_animation(&gray_banded).unwrap()
    );
    let gray_parser = zenavif_parse::AvifParser::from_bytes(&gray_bytes).unwrap();
    assert_eq!(gray_parser.animation_info().unwrap().frame_count, 2);
    assert_eq!(
        gray_parser.color_info(),
        Some(&zenavif_parse::ColorInformation::Nclx {
            color_primaries: 1,
            transfer_characteristics: 13,
            matrix_coefficients: 1,
            full_range: true,
        })
    );

    // Narrow-range Gray vs full-range Gray mixed frames are refused cleanly.
    let gray_narrow_fmt = PixelFormat::GRAY8_SRGB
        .with_range(SignalRange::Narrow)
        .unwrap();
    assert!(matches!(
        enc.encode_pixels_animation(&[
            PixelAnimationFrame {
                pixels: PixelView::new(&y0_p, w as u32, h as u32, w + 4, &gray_fmt).unwrap(),
                duration_ms: 40,
            },
            PixelAnimationFrame {
                pixels: PixelView::new(&y1, w as u32, h as u32, w, &gray_narrow_fmt).unwrap(),
                duration_ms: 40,
            },
        ])
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Narrow-range RGB PixelView is rejected cleanly instead of mislabeling BT.601 conversion.
    let narrow_rgb_fmt = PixelFormat::RGB8_SRGB
        .with_range(SignalRange::Narrow)
        .unwrap();
    assert!(matches!(
        enc.encode_pixels_animation(&[PixelAnimationFrame {
            pixels: PixelView::new(&rgb_buf, w as u32, h as u32, rgb_stride, &narrow_rgb_fmt)
                .unwrap(),
            duration_ms: 40,
        }])
        .as_ref()
        .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
}

#[test]
fn avif_encoder_builders_getters_and_planar_validation() {
    use zenav1_svt::avif::ZenEnhancement;
    use zenav1_svt::avif::{FilmGrainConfig, ForkConfig};
    use zenav1_svt::policy::Effort;
    use zenav1_svt::zenpixels::PixelFormat;

    // Color preset helpers + Cicp getter/setter
    let p3 = AvifEncoder::new().with_display_p3();
    assert_eq!(p3.cicp(), Cicp::new(12, 13, 1, false));
    let pq = AvifEncoder::new().with_bt2020_pq();
    assert_eq!(pq.cicp(), Cicp::new(9, 16, 9, false));
    let hlg = AvifEncoder::new().with_bt2020_hlg();
    assert_eq!(hlg.cicp(), Cicp::new(9, 18, 9, false));
    let cicp_custom = Cicp::new(1, 13, 6, true);
    assert_eq!(
        AvifEncoder::new().with_cicp(cicp_custom).cicp(),
        cicp_custom
    );

    // Effort, policy resolution, reference, enhancement, tune, fork, qm, variance boost, film grain
    let effort = Effort::new(0.5).unwrap();
    let cfg = AvifEncoder::new()
        .with_speed(effort)
        .with_reference(SvtReference::Ratchet)
        .with_enhancement(ZenEnhancement::DeepSearch)
        .with_qm(true)
        .with_variance_boost(true, 3)
        .with_fork(ForkConfig::default())
        .with_tune(SvtTune::Iq);
    assert_eq!(cfg.reference(), SvtReference::Ratchet);
    assert_eq!(cfg.tune(), SvtTune::Iq);
    assert_eq!(cfg.chroma_subsampling(), ChromaSubsampling::Yuv420);
    assert!(cfg.enhancements().contains(ZenEnhancement::DeepSearch));
    assert_eq!(cfg.fork().enable_qm, Some(true));
    assert_eq!(cfg.fork().enable_variance_boost, Some(true));
    assert_eq!(cfg.fork().variance_boost_strength, Some(3));
    let resolved = cfg.resolve_still_policy().unwrap();
    assert_eq!(resolved.requested_effort(), Some(effort));
    assert_eq!(resolved.native_preset(), effort.native_preset());

    let cfg_444 = cfg.with_chroma_subsampling(ChromaSubsampling::Yuv444);
    assert_eq!(cfg_444.chroma_subsampling(), ChromaSubsampling::Yuv444);
    assert!(matches!(
        cfg_444
            .resolve_still_policy()
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Mainline preset < -1 refusal
    let bad_mainline = AvifEncoder::new()
        .with_reference(SvtReference::Mainline431)
        .with_speed(NativePreset::new(-2).unwrap());
    assert!(matches!(
        bad_mainline
            .validate_configuration()
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Film grain on 4:4:4 refused
    let fg = FilmGrainConfig::denoise(10);
    let fg_444 = AvifEncoder::new()
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_film_grain(fg);
    assert!(matches!(
        fg_444
            .validate_configuration()
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // 10-bit 4:4:4 on Mainline431 is refused; 10-bit 4:4:4 on Ratchet at M9 is
    // accepted under the default/Zen policy and refused lossy under SvtParity.
    let mainline_10_444 = AvifEncoder::new()
        .with_reference(SvtReference::Mainline431)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_bit_depth(10);
    assert!(matches!(
        mainline_10_444
            .validate_configuration()
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    let ratchet_10_444_p9 = AvifEncoder::new()
        .with_reference(SvtReference::Ratchet)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(9).unwrap());
    ratchet_10_444_p9
        .validate_configuration()
        .expect("Ratchet 10-bit 4:4:4 M9 is accepted under default policy");
    let ratchet_10_444_p9_parity =
        ratchet_10_444_p9.with_policy(EncodingPolicy::SvtParity(SvtReference::Ratchet));
    assert!(matches!(
        ratchet_10_444_p9_parity
            .validate_configuration()
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    ratchet_10_444_p9_parity
        .with_lossless(true)
        .validate_configuration()
        .expect("Ratchet 10-bit 4:4:4 M9 lossless is accepted under SvtParity");

    // 4:2:2 YCbCr PlanarView rejected cleanly by encode_planar; invalid 2-plane layout rejected
    let (w, h) = (16usize, 16usize);
    let y = pattern_u8(w, h, 3);
    let uv422 = pattern_u8(w / 2, h, 9);
    let y_pv = PlaneView::from_samples(
        &y,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let cb_422 = PlaneView::from_samples(
        &uv422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let cr_422 = PlaneView::from_samples(
        &uv422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let view_422 = PlanarView::new(w as u32, h as u32, &[y_pv, cb_422, cr_422]).unwrap();
    assert!(matches!(
        AvifEncoder::new()
            .encode_planar(&view_422)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    let a_pv = PlaneView::from_samples(
        &y,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Alpha, SampleType::U8),
    )
    .unwrap();
    let view_ya = PlanarView::new(w as u32, h as u32, &[y_pv, a_pv]).unwrap();
    assert!(matches!(
        AvifEncoder::new()
            .encode_planar(&view_ya)
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Monochrome PlanarView with ColorSpace::Gray projects transfer characteristics cleanly
    // over a non-sRGB builder default (PQ tc=16 -> sRGB tc=13) and matches explicit CICP.
    let gray_view = PlanarView::new(w as u32, h as u32, &[y_pv])
        .unwrap()
        .with_color(PixelFormat::GRAY8_SRGB.color().clone());
    let mono = AvifEncoder::new()
        .with_speed(8)
        .with_bt2020_pq()
        .encode_planar(&gray_view)
        .unwrap();
    assert_eq!(
        parse_still_sh_color_config(mono.data()),
        (true, 9, 13, 9, true)
    );
    let mono_explicit_13 = AvifEncoder::new()
        .with_speed(8)
        .with_color_space(9, 13, 9, true)
        .encode_y8(&y, w as u32, h as u32, w as u32)
        .unwrap();
    let mono_explicit_16 = AvifEncoder::new()
        .with_speed(8)
        .with_color_space(9, 16, 9, true)
        .encode_y8(&y, w as u32, h as u32, w as u32)
        .unwrap();
    assert_eq!(mono.data(), mono_explicit_13.into_data());
    assert_ne!(mono.data(), mono_explicit_16.into_data());
}

fn parse_still_sh_color_config(obu: &[u8]) -> (bool, u8, u8, u8, bool) {
    struct Bits<'a> {
        data: &'a [u8],
        bit_pos: usize,
    }
    impl Bits<'_> {
        fn read_bit(&mut self) -> bool {
            let byte = self.data[self.bit_pos / 8];
            let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
            self.bit_pos += 1;
            bit != 0
        }
        fn read_bits(&mut self, n: usize) -> u32 {
            let mut v = 0u32;
            for _ in 0..n {
                v = (v << 1) | u32::from(self.read_bit());
            }
            v
        }
    }

    let mut pos = 0;
    while pos < obu.len() {
        let hdr = obu[pos];
        pos += 1;
        let obu_type = (hdr >> 3) & 0x0f;
        let has_ext = (hdr & 4) != 0;
        let has_size = (hdr & 2) != 0;
        if has_ext {
            pos += 1;
        }
        let obu_size = if has_size {
            let mut size = 0usize;
            let mut shift = 0u32;
            loop {
                let b = obu[pos];
                pos += 1;
                size |= usize::from(b & 0x7f) << shift;
                if (b & 0x80) == 0 {
                    break;
                }
                shift += 7;
            }
            size
        } else {
            obu.len() - pos
        };
        if obu_type == 1 {
            let mut r = Bits {
                data: &obu[pos..pos + obu_size],
                bit_pos: 0,
            };
            let profile = r.read_bits(3) as u8;
            let still_picture = r.read_bit();
            let reduced = r.read_bit();
            assert!(
                still_picture && reduced,
                "expected reduced still sequence header"
            );
            let _seq_level_idx = r.read_bits(5);
            let w_bits = r.read_bits(4) as usize + 1;
            let h_bits = r.read_bits(4) as usize + 1;
            let _max_w = r.read_bits(w_bits);
            let _max_h = r.read_bits(h_bits);
            for _ in 0..6 {
                let _ = r.read_bit();
            }
            let high_bitdepth = r.read_bit();
            if profile == 2 && high_bitdepth {
                let _ = r.read_bit();
            }
            let mono_chrome = if profile != 1 { r.read_bit() } else { false };
            let color_desc_present = r.read_bit();
            let (cp, tc, mc) = if color_desc_present {
                (
                    r.read_bits(8) as u8,
                    r.read_bits(8) as u8,
                    r.read_bits(8) as u8,
                )
            } else {
                (2, 2, 2)
            };
            let color_range = if mono_chrome || !(cp == 1 && tc == 13 && mc == 0) {
                r.read_bit()
            } else {
                true
            };
            return (mono_chrome, cp, tc, mc, color_range);
        }
        pos += obu_size;
    }
    panic!("no OBU_SEQUENCE_HEADER found in bitstream");
}
