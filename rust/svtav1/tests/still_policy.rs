use zenav1_svt::avif::{
    AvifEncoder, Effort, EncodingPolicy, NativePreset, Speed, SvtReference, ZenEnhancement,
};

#[test]
fn effort_is_checked_and_reports_native_buckets() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.01, 1.01] {
        assert!(Effort::new(bad).is_err());
    }
    assert_eq!(Effort::new(-0.0).unwrap().value().to_bits(), 0);
    let mut previous = 9;
    for step in 0..=100 {
        let e = Effort::new(step as f32 / 100.0).unwrap();
        let plan = AvifEncoder::new()
            .with_speed(e)
            .resolve_still_policy()
            .unwrap();
        assert!(plan.native_preset().value() <= previous);
        previous = plan.native_preset().value();
        assert_eq!(plan.requested_effort(), Some(e));
        assert_eq!(plan.requested_speed(), Speed::Effort(e));
    }
    assert_eq!(previous, -1);
}

#[test]
fn parity_refuses_conflicting_reference_extensions_and_mono_in_real_encoder() {
    let encoder = AvifEncoder::new().with_policy(EncodingPolicy::svt_parity());
    assert_eq!(encoder.reference(), SvtReference::Mainline431);
    let y = [128u8; 64];
    let uv = [128u8; 16];
    for bad in [
        encoder.clone().with_reference(SvtReference::Ratchet),
        encoder
            .clone()
            .with_speed(NativePreset::RESEARCH)
            .with_enhancement(ZenEnhancement::DeepSearch),
    ] {
        assert!(bad.resolve_still_policy().is_err());
        assert!(bad.encode_yuv420(&y, &uv, &uv, 8, 8, 8).is_err());
    }
    assert!(encoder.encode_y8(&y, 8, 8, 8).is_err());
}

#[test]
fn effort_resolution_reaches_the_actual_encoder_and_legacy_setters_replace_it() {
    let y: Vec<u8> = (0..1024).map(|i| ((i * 17 + i / 32) % 256) as u8).collect();
    let uv = [128u8; 256];
    for value in [0.0, 1.0] {
        let e = Effort::new(value).unwrap();
        let automatic = AvifEncoder::new()
            .with_policy(EncodingPolicy::svt_parity())
            .with_speed(e);
        let native = AvifEncoder::new()
            .with_reference(SvtReference::Mainline431)
            .with_speed(e.native_preset());
        assert_eq!(
            automatic
                .encode_yuv420(&y, &uv, &uv, 32, 32, 32)
                .unwrap()
                .into_data(),
            native
                .encode_yuv420(&y, &uv, &uv, 32, 32, 32)
                .unwrap()
                .into_data()
        );
        assert_eq!(
            automatic
                .clone()
                .with_speed(10)
                .resolved_native_preset()
                .value(),
            9
        );
        assert_eq!(
            automatic
                .with_speed(NativePreset::new(4).unwrap())
                .resolved_native_preset()
                .value(),
            4
        );
    }
}

#[test]
fn support_query_matches_real_grain_mono_and_reference_refusals() {
    use zenav1_svt::avif::FilmGrainConfig;
    use zenav1_svt::avif::StillInputFormat;
    let y: Vec<u8> = (0..17 * 19)
        .map(|i| ((i * 29 + i / 17) % 256) as u8)
        .collect();
    let uv = vec![128u8; 9 * 10];
    for encoder in [
        AvifEncoder::new().with_speed(10),
        AvifEncoder::new()
            .with_speed(10)
            .with_reference(SvtReference::Mainline431),
        AvifEncoder::new()
            .with_speed(10)
            .with_film_grain(FilmGrainConfig::denoise(51)),
        AvifEncoder::new()
            .with_speed(10)
            .with_film_grain(FilmGrainConfig::denoise(25)),
        AvifEncoder::new()
            .with_speed(NativePreset::RESEARCH)
            .with_enhancement(ZenEnhancement::DeepSearch),
    ] {
        for format in [
            StillInputFormat::Monochrome,
            StillInputFormat::Yuv420,
            StillInputFormat::Yuv444,
        ] {
            let query = encoder.validate_configuration_for_input(17, 19, format);
            let actual = match format {
                StillInputFormat::Monochrome => encoder.encode_y8(&y, 17, 19, 17),
                StillInputFormat::Yuv420 => encoder.encode_yuv420(&y, &uv, &uv, 17, 19, 17),
                StillInputFormat::Yuv444 => encoder.encode_yuv444([&y; 3], 17, 19, [17; 3]),
                _ => unreachable!(),
            };
            assert_eq!(
                query.is_ok(),
                actual.is_ok(),
                "{encoder:?} {format:?}: {query:?} {actual:?}"
            );
        }
        assert!(
            encoder
                .validate_configuration_for_input(0, 19, StillInputFormat::Yuv420)
                .is_err()
        );
    }
}

#[test]
fn planar_still_polls_borrowed_stop_inside_the_pipeline() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zenav1_svt::avif::EncodeError;
    use zenav1_svt::enough::{Stop, StopReason};
    use zenpixels::{PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleType};

    struct Budget<'a>(&'a AtomicUsize);
    impl Stop for Budget<'_> {
        fn check(&self) -> Result<(), StopReason> {
            if self.0.fetch_add(1, Ordering::Relaxed) >= 8 {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }

    let calls = AtomicUsize::new(0);
    let luma = [80u8; 256 * 256];
    let plane = PlaneView::from_samples(
        &luma,
        256,
        256,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let view = PlanarView::new(256, 256, &[plane]).unwrap();
    let error = AvifEncoder::new()
        .with_speed(10)
        .encode_planar_with_stop(&view, &Budget(&calls))
        .unwrap_err();
    assert!(matches!(
        error.error(),
        EncodeError::Cancelled(StopReason::Cancelled)
    ));
    assert!(error.frames().count() >= 2);
    assert!(calls.load(Ordering::Relaxed) >= 9);
}
