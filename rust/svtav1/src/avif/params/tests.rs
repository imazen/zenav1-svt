use super::*;
use zenpixels::PixelFormat;

fn mono_image() -> ImageCharacteristics {
    ImageCharacteristics::new(64, 64, PixelFormat::GRAY8_SRGB)
}

#[test]
fn raw_still_params_emit_the_same_bytes_as_native_builders() {
    let image = mono_image();
    let request = EncodeParams::new()
        .with_fidelity(Fidelity::codec_quality(61.0))
        .with_effort(Effort::Fixed(0.5))
        .with_custom(SvtEncodeParams::new().with_reference(SvtReference::Ratchet));
    let (configured, point) = AvifEncoder::new()
        .try_with_params(&request, &image, StillInputFormat::Monochrome)
        .unwrap();
    assert_eq!(point.effective_native_effort(), Some(4));
    assert_eq!(point.effective_fidelity(), request.fidelity());
    assert_eq!(
        point
            .resolved_custom_as::<SvtEncodeParams>()
            .unwrap()
            .reference(),
        Some(SvtReference::Ratchet)
    );
    let pixels: Vec<u8> = (0..4096).map(|i| (i / 64 + (i % 64) * 2) as u8).collect();
    let native = AvifEncoder::new()
        .with_quality(61.0)
        .with_speed(NativePreset::new(4).unwrap())
        .with_reference(SvtReference::Ratchet);
    assert_eq!(
        configured.encode_to_av1_obu(&pixels, 64, 64, 64).unwrap(),
        native.encode_to_av1_obu(&pixels, 64, 64, 64).unwrap()
    );
}

#[test]
fn preset_conflicts_follow_the_shared_policy() {
    let image = mono_image();
    let native = NativePreset::new(2).unwrap();
    let request = EncodeParams::new()
        .with_effort(Effort::FASTEST)
        .with_custom(SvtEncodeParams::new().with_preset(native));
    let apply = |request: &EncodeParams| {
        AvifEncoder::new().try_with_params(request, &image, StillInputFormat::Monochrome)
    };
    assert!(matches!(
        apply(&request).as_ref().map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(
            EncodeParamsError::Custom(CustomParamsError::Conflict {
                axis: ResolutionAxis::Effort,
                ..
            })
        ))
    ));
    let (_, standard) = apply(
        &request
            .clone()
            .with_conflict_policy(ConflictPolicy::PreferStandard),
    )
    .unwrap();
    assert_eq!(standard.effective_native_effort(), Some(9));
    assert!(matches!(
        standard.adjustments(),
        [ResolutionAdjustment::CustomOverridden {
            field: "preset",
            ..
        }]
    ));
    let (_, custom) = apply(&request.with_conflict_policy(ConflictPolicy::PreferCustom)).unwrap();
    assert_eq!(custom.effective_native_effort(), Some(2));
    assert!(matches!(
        custom.adjustments(),
        [ResolutionAdjustment::StandardOverridden { .. }]
    ));
}

#[test]
fn an_explicit_template_preset_participates_in_effort_resolution() {
    let native = NativePreset::new(2).unwrap();
    let request = EncodeParams::new().with_effort(Effort::FASTEST);
    let apply = |request: &EncodeParams| {
        AvifEncoder::new().with_speed(native).try_with_params(
            request,
            &mono_image(),
            StillInputFormat::Monochrome,
        )
    };
    assert!(matches!(
        apply(&request).as_ref().map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(
            EncodeParamsError::Custom(CustomParamsError::Conflict { .. })
        ))
    ));
    let (_, custom) = apply(
        &request
            .clone()
            .with_conflict_policy(ConflictPolicy::PreferCustom),
    )
    .unwrap();
    assert_eq!(custom.effective_native_effort(), Some(2));
    assert!(matches!(
        custom.adjustments(),
        [ResolutionAdjustment::StandardOverridden { .. }]
    ));
    let (_, standard) = apply(
        &request
            .clone()
            .with_conflict_policy(ConflictPolicy::PreferStandard),
    )
    .unwrap();
    assert_eq!(standard.effective_native_effort(), Some(9));
    assert!(matches!(
        standard.adjustments(),
        [ResolutionAdjustment::CustomOverridden { .. }]
    ));
    let patch =
        request.with_custom(SvtEncodeParams::new().with_preset(NativePreset::new(9).unwrap()));
    assert_eq!(apply(&patch).unwrap().1.effective_native_effort(), Some(9));
}

#[test]
fn adaptive_effort_resolves_for_the_image_and_records_snaps() {
    let request = EncodeParams::new()
        .with_effort(Effort::Adaptive(0.5))
        .with_decode_complexity(DecodeComplexity::Fastest)
        .with_conflict_policy(ConflictPolicy::SnapToSupported);
    let apply = |image: ImageCharacteristics| {
        AvifEncoder::new()
            .try_with_params(&request, &image, StillInputFormat::Monochrome)
            .unwrap()
            .1
    };
    let small = apply(ImageCharacteristics::new(500, 500, PixelFormat::GRAY8_SRGB));
    let large = apply(ImageCharacteristics::new(
        2000,
        2000,
        PixelFormat::GRAY8_SRGB,
    ));
    assert_eq!(small.effective_native_effort(), Some(2));
    assert_eq!(large.effective_native_effort(), Some(7));
    assert_eq!(
        small.effective_decode_complexity(),
        DecodeComplexity::Fastest
    );
    assert_eq!(small.effective_decode_level(), Some(2));
    assert!(
        !small
            .adjustments()
            .iter()
            .any(|adj| adj.axis() == Some(ResolutionAxis::DecodeComplexity))
    );
    assert!(
        small
            .adjustments()
            .iter()
            .any(|adj| adj.axis() == Some(ResolutionAxis::Effort))
    );
    let large = ImageCharacteristics::new(2000, 2000, PixelFormat::GRAY8_SRGB);
    let (_, point) = AvifEncoder::new()
        .try_with_params(
            &request.with_effort(Effort::Adaptive(1.1)),
            &large,
            StillInputFormat::Monochrome,
        )
        .unwrap();
    assert!(
        !point
            .adjustments()
            .iter()
            .any(|adjustment| matches!(adjustment, ResolutionAdjustment::Clamped { .. }))
    );
}

#[test]
fn coded_lossless_fidelity_uses_the_encoder_qp() {
    let apply = |encoder: AvifEncoder, request: &EncodeParams| {
        encoder.try_with_params(request, &mono_image(), StillInputFormat::Monochrome)
    };
    let lossy = Fidelity::codec_quality(99.0);
    let request = EncodeParams::new().with_fidelity(lossy);
    assert_eq!(
        apply(AvifEncoder::new(), &request)
            .unwrap()
            .1
            .effective_fidelity(),
        Some(lossy)
    );
    let alias = request.with_fidelity(Fidelity::codec_quality(99.5));
    assert!(matches!(
        apply(AvifEncoder::new(), &alias)
            .as_ref()
            .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(
            EncodeParamsError::Fidelity(FidelityTargetError::Substituted {
                resolved: Fidelity::Lossless
            })
        ))
    ));
    let (configured, point) = apply(
        AvifEncoder::new(),
        &alias.with_conflict_policy(ConflictPolicy::SnapToSupported),
    )
    .unwrap();
    assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
    assert!(matches!(
        point.adjustments(),
        [ResolutionAdjustment::Snapped {
            axis: ResolutionAxis::Fidelity,
            ..
        }]
    ));
    let native = AvifEncoder::new().with_quality(99.5);
    assert_eq!(
        apply(native.clone(), &EncodeParams::new())
            .unwrap()
            .1
            .effective_fidelity(),
        Some(Fidelity::Lossless)
    );
    let pixels = [134; 64 * 64];
    assert_eq!(
        configured.encode_to_av1_obu(&pixels, 64, 64, 64).unwrap(),
        native.encode_to_av1_obu(&pixels, 64, 64, 64).unwrap(),
    );
}

#[test]
fn lossless_yuv420_rejects_grain_and_vmaf() {
    let image = ImageCharacteristics::new(64, 64, PixelFormat::RGB8_SRGB);
    let request = EncodeParams::new().with_fidelity(Fidelity::Lossless);
    let apply = |encoder: AvifEncoder, request: &EncodeParams| {
        encoder.try_with_params(request, &image, StillInputFormat::Yuv420)
    };
    let grain = AvifEncoder::new()
        .with_film_grain(super::super::FilmGrainConfig::denoise(25).with_denoise_apply(true));
    for (encoder, request) in [
        (grain.clone(), &request),
        (grain.with_quality(99.5), &EncodeParams::new()),
        (AvifEncoder::new().with_tune(SvtTune::Vmaf), &request),
    ] {
        assert!(matches!(
            apply(encoder, request)
                .as_ref()
                .map_err(|error| error.error()),
            Err(super::super::EncodeError::Params(
                EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Fidelity,
                    ..
                }
            ))
        ));
    }
    let (encoder, _) = apply(AvifEncoder::new(), &request).unwrap();
    let y = [123; 64 * 64];
    let u = [101; 32 * 32];
    let v = [135; 32 * 32];
    let native = AvifEncoder::new().with_lossless(true);
    assert_eq!(
        encoder.encode_yuv420(&y, &u, &v, 64, 64, 64).unwrap().data,
        native.encode_yuv420(&y, &u, &v, 64, 64, 64).unwrap().data,
    );
}

#[test]
fn identity_color_requires_full_range_444() {
    let image = ImageCharacteristics::new(64, 64, PixelFormat::RGB8_SRGB);
    let request = EncodeParams::new();
    let srgb = AvifEncoder::new().with_color_space(1, 13, 0, true);
    assert!(matches!(
        srgb.clone()
            .try_with_params(&request, &image, StillInputFormat::Yuv420)
            .as_ref()
            .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(EncodeParamsError::Codec(
            _
        )))
    ));
    let full = srgb.with_chroma_subsampling(ChromaSubsampling::Yuv444);
    assert!(matches!(
        full.clone()
            .with_color_space(1, 13, 0, false)
            .try_with_params(&request, &image, StillInputFormat::Yuv444)
            .as_ref()
            .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(EncodeParamsError::Codec(
            _
        )))
    ));
    let (encoder, _) = full
        .try_with_params(&request, &image, StillInputFormat::Yuv444)
        .unwrap();
    let plane = [128; 64 * 64];
    assert!(encoder.encode_yuv444([&plane; 3], 64, 64, [64; 3]).is_ok());
}

#[test]
fn lossless_alias_uses_the_native_10bit_444_path_at_m9() {
    use zenpixels::{BitPacking, PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleType};

    let image = ImageCharacteristics::new(32, 32, PixelFormat::RGB16_SRGB);
    let template = AvifEncoder::new()
        .with_reference(SvtReference::Ratchet)
        .with_speed(NativePreset::new(9).unwrap())
        .with_bit_depth(10)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444);
    let apply = |encoder: AvifEncoder, request: &EncodeParams| {
        encoder.try_with_params(request, &image, StillInputFormat::Yuv444)
    };
    let y: Vec<u16> = (0..1024).map(|i| (i * 37 % 901 + 9) as u16).collect();
    let u = [331; 1024];
    let v = [683; 1024];
    let planes = [
        (&y[..], PlaneRole::Y),
        (&u, PlaneRole::Cb),
        (&v, PlaneRole::Cr),
    ]
    .map(|(samples, role)| {
        let format = PlaneFormat::new(role, SampleType::U16)
            .try_with_packing(BitPacking::U10_LSB)
            .unwrap();
        PlaneView::from_samples(samples, 32, 32, format).unwrap()
    });
    let view = PlanarView::new(32, 32, &planes).unwrap();
    let exact = EncodeParams::new().with_fidelity(Fidelity::Lossless);
    let alias = EncodeParams::new()
        .with_fidelity(Fidelity::codec_quality(99.5))
        .with_conflict_policy(ConflictPolicy::SnapToSupported);
    let expected = template
        .clone()
        .with_lossless(true)
        .encode_planar(&view)
        .unwrap();
    for (encoder, request) in [
        (template.clone(), exact),
        (template.clone(), alias),
        (template.clone().with_quality(99.5), EncodeParams::new()),
    ] {
        let (encoder, point) = apply(encoder, &request).unwrap();
        assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
        assert_eq!(encoder.encode_planar(&view).unwrap().data, expected.data);
    }
    let (lossy_encoder, lossy_point) = apply(
        template.clone(),
        &EncodeParams::new().with_fidelity(Fidelity::codec_quality(99.0)),
    )
    .expect("Ratchet 10-bit 4:4:4 M9 lossy is accepted under default policy");
    assert_eq!(
        lossy_point.effective_fidelity(),
        Some(Fidelity::codec_quality(99.0))
    );
    assert!(!lossy_encoder.encode_planar(&view).unwrap().data.is_empty());

    let parity = template.with_policy(super::super::EncodingPolicy::SvtParity(
        SvtReference::Ratchet,
    ));
    let (parity_lossless, parity_point) = apply(
        parity.clone(),
        &EncodeParams::new()
            .with_fidelity(Fidelity::codec_quality(99.5))
            .with_conflict_policy(ConflictPolicy::SnapToSupported),
    )
    .expect("SvtParity still accepts M9 lossless aliases");
    assert_eq!(parity_point.effective_fidelity(), Some(Fidelity::Lossless));
    assert_eq!(
        parity_lossless.encode_planar(&view).unwrap().data,
        expected.data
    );
    assert!(matches!(
        apply(
            parity,
            &EncodeParams::new().with_fidelity(Fidelity::codec_quality(99.0))
        )
        .as_ref()
        .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(EncodeParamsError::Codec(
            _
        )))
    ));
}

#[cfg(feature = "__expert")]
#[test]
fn lossless_params_refuse_nonzero_chroma_quantizer_overrides() {
    let image = ImageCharacteristics::new(64, 64, PixelFormat::RGB8_SRGB);
    let lossless = EncodeParams::new().with_fidelity(Fidelity::Lossless);
    let lossy = EncodeParams::new().with_fidelity(Fidelity::codec_quality(75.0));
    let apply = |encoder: AvifEncoder, request: &EncodeParams| {
        encoder.try_with_params(request, &image, StillInputFormat::Yuv420)
    };
    assert!(matches!(
        apply(AvifEncoder::new().with_chroma_q_override(12, 12), &lossless)
            .as_ref()
            .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(
            EncodeParamsError::UnsupportedKnob {
                axis: ResolutionAxis::Fidelity,
                ..
            }
        ))
    ));
    let (_, point) = apply(AvifEncoder::new().with_chroma_q_override(0, 0), &lossless).unwrap();
    assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
    let (_, point) = apply(AvifEncoder::new().with_chroma_q_override(12, 12), &lossy).unwrap();
    assert_eq!(point.effective_fidelity(), lossy.fidelity());

    for request in [&lossless, &lossy] {
        assert!(matches!(
            AvifEncoder::new()
                .with_chroma_q_override(0, 0)
                .try_with_params(request, &mono_image(), StillInputFormat::Monochrome,)
                .as_ref()
                .map_err(|error| error.error()),
            Err(super::super::EncodeError::Params(
                EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Custom,
                    ..
                }
            ))
        ));
    }
}

#[test]
fn request_uses_the_same_configuration_validation_as_encode() {
    let image = mono_image();
    let apply =
        |request: &EncodeParams, input| AvifEncoder::new().try_with_params(request, &image, input);
    let unsupported = EncodeParams::new().with_custom(
        SvtEncodeParams::new()
            .with_bit_depth(10)
            .with_chroma_subsampling(ChromaSubsampling::Yuv444),
    );
    assert!(matches!(
        apply(&unsupported, StillInputFormat::Yuv444)
            .as_ref()
            .map_err(|error| error.error()),
        Err(super::super::EncodeError::Params(EncodeParamsError::Codec(
            _
        )))
    ));
    let inherited = AvifEncoder::new().with_lossless(true).with_quality(42.0);
    let (_, point) = inherited
        .try_with_params(&EncodeParams::new(), &image, StillInputFormat::Monochrome)
        .unwrap();
    assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
}

#[test]
fn decode_complexity_options_match_native_configuration() {
    let options = AvifEncoder::supported_decode_complexities();
    assert_eq!(options.len(), 3);
    for (requested, policy, tier) in [
        (
            DecodeComplexity::Fastest,
            FastDecode::Fastest,
            DecodeComplexity::Fastest,
        ),
        (
            DecodeComplexity::Fast,
            FastDecode::Fast,
            DecodeComplexity::Fast,
        ),
        (
            DecodeComplexity::Normal,
            FastDecode::Normal,
            DecodeComplexity::Normal,
        ),
        (
            DecodeComplexity::Unconstrained,
            FastDecode::Normal,
            DecodeComplexity::Normal,
        ),
    ] {
        let (encoder, point) = AvifEncoder::new()
            .try_with_params(
                &EncodeParams::new().with_decode_complexity(requested),
                &mono_image(),
                StillInputFormat::Monochrome,
            )
            .unwrap();
        let option = options
            .iter()
            .find(|option| option.matches(requested))
            .unwrap();
        assert_eq!(point.requested_decode_complexity(), Some(requested));
        assert_eq!(point.effective_decode_complexity(), tier);
        assert_eq!(point.effective_decode_level(), option.native_level());
        assert_eq!(
            point.effective_decode_level(),
            Some(i32::from(policy.level()))
        );
        assert_eq!(encoder.fast_decode(), policy);
        assert_eq!(
            point
                .resolved_custom_as::<SvtEncodeParams>()
                .unwrap()
                .fast_decode(),
            Some(policy)
        );
        assert!(point.adjustments().is_empty());
    }
}

#[test]
fn native_decode_policy_conflicts_and_lossless_are_reported() {
    let request = EncodeParams::new()
        .with_decode_complexity(DecodeComplexity::Fast)
        .with_fidelity(Fidelity::Lossless)
        .with_custom(SvtEncodeParams::new().with_fast_decode(FastDecode::Fastest));
    let apply = |request: &EncodeParams| {
        AvifEncoder::new().try_with_params(request, &mono_image(), StillInputFormat::Monochrome)
    };
    assert!(matches!(
        apply(&request).unwrap_err().error(),
        super::super::EncodeError::Params(EncodeParamsError::Custom(CustomParamsError::Conflict {
            axis: ResolutionAxis::DecodeComplexity,
            ..
        }))
    ));
    for (policy, tier, level) in [
        (ConflictPolicy::PreferCustom, DecodeComplexity::Fastest, 2),
        (ConflictPolicy::PreferStandard, DecodeComplexity::Fast, 1),
        (ConflictPolicy::SnapToSupported, DecodeComplexity::Fast, 1),
    ] {
        let (_, point) = apply(&request.clone().with_conflict_policy(policy)).unwrap();
        assert_eq!(point.effective_decode_complexity(), tier);
        assert_eq!(point.effective_decode_level(), Some(level));
        assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
        assert_eq!(
            point.adjustments()[0].axis(),
            Some(ResolutionAxis::DecodeComplexity)
        );
    }
}
