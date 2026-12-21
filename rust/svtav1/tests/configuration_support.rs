use zenav1_svt::avif::{
    AvifEncoder, ChromaSubsampling, EncodingPolicy, StillInputFormat, SvtReference,
};

#[test]
fn support_preserves_native_mono_and_lossless_extensions() {
    for depth in [8, 10, 12] {
        for speed in [1, 6, 10] {
            AvifEncoder::new()
                .with_bit_depth(depth)
                .with_speed(speed)
                .with_lossless(true)
                .validate_configuration()
                .expect("native depth and lossless remain supported");
        }
    }
    let yuv444 = AvifEncoder::new().with_chroma_subsampling(ChromaSubsampling::Yuv444);
    yuv444
        .validate_configuration_for_input(16, 16, StillInputFormat::Yuv444)
        .expect("8-bit 4:4:4 stills are supported");
    assert!(
        yuv444
            .validate_configuration_for_input(16, 16, StillInputFormat::Yuv420)
            .is_err()
    );
}

#[test]
fn query_and_encoder_reject_unimplemented_formats() {
    let y = vec![100; 8 * 8];
    for config in [
        AvifEncoder::new().with_bit_depth(16),
        AvifEncoder::new()
            .with_policy(EncodingPolicy::SvtParity(SvtReference::Mainline431))
            .with_bit_depth(12),
        AvifEncoder::new()
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .with_bit_depth(10),
        AvifEncoder::new().with_quality(f32::NAN),
    ] {
        let query = config.validate_configuration().unwrap_err().to_string();
        let actual = config.encode_y8(&y, 8, 8, 8).unwrap_err().to_string();
        assert_eq!(query, actual);
    }
}

#[test]
fn still_query_rejects_settings_the_encoder_cannot_honor() {
    use zenav1_svt::avif::{FilmGrainConfig, ForkConfig, MetadataType, SvtReference, SvtTune};

    let mut photon_noise = ForkConfig::default();
    photon_noise.noise_strength = Some(40);
    let mut temporal = ForkConfig::default();
    temporal.tf_strength = Some(0);
    let mut adaptive_filter = ForkConfig::default();
    adaptive_filter.noise_adaptive_filtering = Some(3);
    let base = AvifEncoder::new().with_speed(10);
    let y = [80u8; 16 * 16];
    let uv = [128u8; 8 * 8];
    for (encoder, reason) in [
        (
            base.clone().with_lossless(true).with_tune(SvtTune::Vmaf),
            "lossless",
        ),
        (
            base.clone()
                .with_quality(99.5)
                .with_film_grain(FilmGrainConfig::denoise(12)),
            "lossless",
        ),
        (
            base.clone()
                .with_reference(SvtReference::Ratchet)
                .with_fork(photon_noise)
                .with_lossless(true),
            "lossless",
        ),
        (base.clone().with_fork(temporal), "random-access"),
        (
            base.clone()
                .with_reference(SvtReference::Ratchet)
                .with_fork(adaptive_filter),
            "noise_adaptive_filtering",
        ),
        (
            base.clone().with_metadata(MetadataType::Timecode, [1]),
            "metadata encoding supports",
        ),
        (
            base.clone().with_metadata(MetadataType::ItutT35, []),
            "must not be empty",
        ),
        (base.clone().with_color_space(1, 13, 0, true), "Identity"),
    ] {
        let query = encoder
            .validate_configuration_for_input(16, 16, StillInputFormat::Yuv420)
            .unwrap_err();
        let actual = encoder.encode_yuv420(&y, &uv, &uv, 16, 16, 16).unwrap_err();
        assert!(query.error().to_string().contains(reason), "{query}");
        assert_eq!(query.error().to_string(), actual.error().to_string());
    }

    assert!(
        base.validate_configuration_for_input(65537, 1, StillInputFormat::Yuv420)
            .is_err()
    );
    assert!(
        base.validate_configuration_for_input(65536, 1, StillInputFormat::Yuv420)
            .is_ok()
    );
    AvifEncoder::new()
        .with_reference(SvtReference::Ratchet)
        .with_bit_depth(10)
        .with_speed(10)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_quality(99.5)
        .validate_configuration_for_input(16, 16, StillInputFormat::Yuv444)
        .expect("QP 0 via the quality ladder is coded lossless");
}

#[cfg(feature = "__expert")]
#[test]
fn expert_chroma_override_respects_mono_lossless_and_parity_gates() {
    use zenav1_svt::avif::EncodingPolicy;

    let encoder = AvifEncoder::new().with_chroma_q_override(1, 2);
    assert!(
        encoder
            .validate_configuration_for_input(16, 16, StillInputFormat::Monochrome)
            .is_err()
    );
    assert!(
        encoder
            .clone()
            .with_lossless(true)
            .validate_configuration()
            .is_err()
    );
    assert!(
        encoder
            .with_policy(EncodingPolicy::svt_parity())
            .validate_configuration()
            .is_err()
    );
}
