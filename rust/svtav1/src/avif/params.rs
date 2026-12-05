//! Shared zencodec parameters for native AV1 still encodes.

use zencodec::{
    ImageFormat,
    encode::{
        ConflictPolicy, ConflictResolution, CustomCodecParams, CustomParamsError, DecodeComplexity,
        DecodeComplexityError, Effort, EffortError, EncodeParams, EncodeParamsError, Fidelity,
        FidelityTargetError, LossyTarget, OperatingPoint, ResolutionAdjustment, ResolutionAxis,
        custom_params_eq,
    },
    estimate::ImageCharacteristics,
};

use super::{
    AvifEncoder, ChromaSubsampling, NativePreset, Speed, StillInputFormat, SvtReference, SvtTune,
};
use crate::policy::Effort as StillEffort;

/// Native SVT-AV1 still options for [`EncodeParams::with_custom`].
///
/// Unset fields inherit the corresponding setting from the encoder template.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SvtEncodeParams {
    preset: Option<NativePreset>,
    reference: Option<SvtReference>,
    tune: Option<SvtTune>,
    bit_depth: Option<u8>,
    chroma_subsampling: Option<ChromaSubsampling>,
}

impl SvtEncodeParams {
    /// Start with no native overrides.
    pub const fn new() -> Self {
        Self {
            preset: None,
            reference: None,
            tune: None,
            bit_depth: None,
            chroma_subsampling: None,
        }
    }

    /// Select a native SVT-AV1 preset.
    pub const fn with_preset(mut self, preset: NativePreset) -> Self {
        self.preset = Some(preset);
        self
    }

    /// Select the Mainline or Ratchet reference.
    pub const fn with_reference(mut self, reference: SvtReference) -> Self {
        self.reference = Some(reference);
        self
    }

    /// Select an SVT-AV1 tune.
    pub const fn with_tune(mut self, tune: SvtTune) -> Self {
        self.tune = Some(tune);
        self
    }

    /// Set the output bit depth. The still encoder supports 8 and 10.
    pub const fn with_bit_depth(mut self, bit_depth: u8) -> Self {
        self.bit_depth = Some(bit_depth);
        self
    }

    /// Set the color-plane subsampling.
    pub const fn with_chroma_subsampling(mut self, chroma_subsampling: ChromaSubsampling) -> Self {
        self.chroma_subsampling = Some(chroma_subsampling);
        self
    }

    /// Selected native preset.
    pub const fn preset(&self) -> Option<NativePreset> {
        self.preset
    }

    /// Selected reference implementation.
    pub const fn reference(&self) -> Option<SvtReference> {
        self.reference
    }

    /// Selected tune.
    pub const fn tune(&self) -> Option<SvtTune> {
        self.tune
    }

    /// Selected output bit depth.
    pub const fn bit_depth(&self) -> Option<u8> {
        self.bit_depth
    }

    /// Selected color-plane subsampling.
    pub const fn chroma_subsampling(&self) -> Option<ChromaSubsampling> {
        self.chroma_subsampling
    }
}

impl CustomCodecParams for SvtEncodeParams {
    fn format(&self) -> ImageFormat {
        ImageFormat::Avif
    }

    fn dyn_eq(&self, other: &dyn CustomCodecParams) -> bool {
        custom_params_eq(self, other)
    }
}

impl AvifEncoder {
    /// Apply a zencodec request and report the settings used for a raw AV1 still.
    ///
    /// Use the returned encoder with the declared dimensions and input format.
    /// Encoding checks plane lengths, sample packing, and any metadata
    /// supplied by a planar view.
    /// Codec-specific and generic integer effort use SVT's signed preset scale.
    /// An explicit native preset in the custom patch or template shares the
    /// effort axis. The custom patch supplies the native preset when both set it.
    ///
    /// Decode complexity uses the normal encoder toolset. Faster decode tiers
    /// require [`ConflictPolicy::SnapToSupported`] to resolve to that toolset.
    /// A false streaming preference is satisfied by the complete-frame route.
    /// Work budgets and perceptual targets require calibration.
    /// Lossless requests require source-preserving settings. Codec quality
    /// values that map to QP 0 require `SnapToSupported` when requested explicitly.
    pub fn try_with_params(
        mut self,
        params: &EncodeParams,
        image: &ImageCharacteristics,
        input: StillInputFormat,
    ) -> Result<(Self, OperatingPoint), EncodeParamsError> {
        let policy = params.conflict_policy();
        let (custom, foreign) = policy.extract_custom::<SvtEncodeParams>(params)?;
        let mut point = decode_point(params.decode_complexity(), policy)?;
        if let Some(adjustment) = foreign {
            point = point.with_adjustment(adjustment);
        }
        if let Some(custom) = custom {
            if let Some(reference) = custom.reference {
                self = self.with_reference(reference);
            }
            if let Some(tune) = custom.tune {
                self = self.with_tune(tune);
            }
            if let Some(depth) = custom.bit_depth {
                self = self.with_bit_depth(depth);
            }
            if let Some(chroma) = custom.chroma_subsampling {
                self = self.with_chroma_subsampling(chroma);
            }
        }
        if let Some(fidelity) = params.fidelity() {
            self = match fidelity {
                Fidelity::Lossless => self.with_lossless(true),
                Fidelity::Lossy(LossyTarget::CodecSpecificQuality(quality)) => {
                    if !quality.is_finite() {
                        return Err(FidelityTargetError::NonFinite.into());
                    }
                    self.with_lossless(false).with_quality(quality)
                }
                _ => return Err(FidelityTargetError::Unreported.into()),
            };
            point = point.with_requested_fidelity(fidelity);
        }
        point = advisory_adjustments(params, point)?;
        if image.frame_count() != 1 {
            return Err(EncodeParamsError::InvalidValue {
                axis: ResolutionAxis::Custom,
                detail: "SVT still params require exactly one frame",
            });
        }
        let (speed, mut resolved) = resolve_speed(
            self.speed(),
            custom.and_then(SvtEncodeParams::preset),
            params,
            image,
            point,
        )?;
        self = self.with_speed(speed);
        self.validate_quality()
            .map_err(|error| EncodeParamsError::Codec(Box::new(error)))?;
        #[cfg(feature = "__expert")]
        if input == StillInputFormat::Monochrome && self.chroma_q_override.is_some() {
            return Err(EncodeParamsError::UnsupportedKnob {
                axis: ResolutionAxis::Custom,
                detail: "a monochrome still has no chroma quantizer to override",
            });
        }
        let fidelity = if self.resolved_qp() == 0 {
            if self.film_grain.enabled()
                || self.resolved_hdr().noise_strength > 0
                || self.tune == SvtTune::Vmaf
            {
                return Err(EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Fidelity,
                    detail: "lossless stills require film grain, photon noise and VMAF preprocessing to be disabled",
                });
            }
            #[cfg(feature = "__expert")]
            if self.chroma_q_override.is_some_and(|q| q.u != 0 || q.v != 0) {
                return Err(EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Fidelity,
                    detail: "lossless stills require zero chroma quantizer deltas",
                });
            }
            if matches!(params.fidelity(), Some(Fidelity::Lossy(_))) {
                if policy != ConflictPolicy::SnapToSupported {
                    return Err(FidelityTargetError::Substituted {
                        resolved: Fidelity::Lossless,
                    }
                    .into());
                }
                resolved = resolved.with_adjustment(ResolutionAdjustment::Snapped {
                    axis: ResolutionAxis::Fidelity,
                    detail: "this SVT quality resolves to lossless QP 0",
                });
            }
            self = self.with_lossless(true);
            Fidelity::Lossless
        } else {
            Fidelity::codec_quality(self.quality())
        };
        self.validate_configuration_for_input(image.width(), image.height(), input)
            .map_err(|error| EncodeParamsError::Codec(Box::new(error)))?;
        if let Some(reason) = self
            .color_description()
            .av1_config_error(input == StillInputFormat::Yuv444)
        {
            return Err(EncodeParamsError::Codec(Box::new(
                super::EncodeError::UnsupportedConfig(reason),
            )));
        }

        let preset = self.resolved_native_preset();
        let effective = match speed {
            Speed::Effort(_) => Effort::Fixed(f32::from(9 - preset.value()) / 10.0),
            _ => Effort::CodecSpecific(i32::from(preset.value())),
        };
        let point = resolved
            .with_effective_fidelity(fidelity)
            .with_effective_effort(effective)
            .with_effective_native_effort(i32::from(preset.value()))
            .with_resolved_custom(
                SvtEncodeParams::new()
                    .with_preset(preset)
                    .with_reference(self.reference)
                    .with_tune(self.tune)
                    .with_bit_depth(self.bit_depth)
                    .with_chroma_subsampling(self.chroma_subsampling),
            );
        Ok((self, point))
    }
}

fn advisory_adjustments(
    params: &EncodeParams,
    mut point: OperatingPoint,
) -> Result<OperatingPoint, EncodeParamsError> {
    if let Some(quality) = params.alpha_quality() {
        let axis = ResolutionAxis::AlphaQuality;
        if !quality.is_finite() || !(0.0..=100.0).contains(&quality) {
            return Err(EncodeParamsError::InvalidValue {
                axis,
                detail: "alpha quality must be finite and in 0..=100",
            });
        }
        let detail = "a raw AV1 still has no independent alpha channel";
        if params.conflict_policy() == ConflictPolicy::Strict {
            return Err(EncodeParamsError::UnsupportedKnob { axis, detail });
        }
        point = point.with_adjustment(ResolutionAdjustment::IgnoredUnsupported { axis, detail });
    }
    if params.prefer_streaming() == Some(true) {
        point = point.with_adjustment(ResolutionAdjustment::IgnoredUnsupported {
            axis: ResolutionAxis::Streaming,
            detail: "SVT-AV1 encodes a complete still frame",
        });
    }
    Ok(point)
}

fn decode_point(
    tier: Option<DecodeComplexity>,
    policy: ConflictPolicy,
) -> Result<OperatingPoint, EncodeParamsError> {
    let mut point = OperatingPoint::new(DecodeComplexity::Normal).with_effective_decode_level(0);
    if let Some(tier) = tier {
        point = point.with_requested_decode_complexity(tier);
        if !matches!(
            tier,
            DecodeComplexity::Normal | DecodeComplexity::Unconstrained
        ) {
            if policy != ConflictPolicy::SnapToSupported {
                return Err(DecodeComplexityError::Unsupported.into());
            }
            point = point.with_adjustment(ResolutionAdjustment::Snapped {
                axis: ResolutionAxis::DecodeComplexity,
                detail: "SVT-AV1 stills use the normal decode toolset",
            });
        }
    }
    Ok(point)
}

fn resolve_speed(
    template: Speed,
    preset: Option<NativePreset>,
    params: &EncodeParams,
    image: &ImageCharacteristics,
    mut point: OperatingPoint,
) -> Result<(Speed, OperatingPoint), EncodeParamsError> {
    let axis = ResolutionAxis::Effort;
    let policy = params.conflict_policy();
    if params.effort().is_some() && params.generic_effort().is_some() {
        let detail = "algebraic effort overrides generic effort";
        if policy == ConflictPolicy::Strict {
            return Err(CustomParamsError::Conflict { axis, detail }.into());
        }
        point = point.with_adjustment(ResolutionAdjustment::StandardOverridden { axis, detail });
    }
    let requested = params
        .effort()
        .or_else(|| params.generic_effort().map(Effort::CodecSpecific));
    let preset = preset.or(match template {
        Speed::Preset(preset) => Some(preset),
        _ => None,
    });
    let (speed, evaluated_level) = match (requested, preset) {
        (Some(effort), native) => {
            effort.validate()?;
            point = point.with_requested_effort(effort);
            let (speed, level) = effort_speed(effort, policy, image)?;
            if let Some(native) = native
                && speed.resolved_native_preset() != Speed::from(native).resolved_native_preset()
            {
                let detail = "native preset conflicts with effort";
                let (winner, adjustment) = policy.resolve_conflict(axis, "preset", detail)?;
                point = point.with_adjustment(adjustment);
                match winner {
                    ConflictResolution::UseStandard => (speed, level),
                    ConflictResolution::UseCustom => (native.into(), None),
                }
            } else {
                (speed, level)
            }
        }
        (None, Some(preset)) => (preset.into(), None),
        (None, None) => (template, None),
    };
    match (speed, evaluated_level) {
        (Speed::Preset(preset), _) if preset.value() > 9 => {
            point = point.with_adjustment(ResolutionAdjustment::Clamped {
                axis,
                detail: "all-intra presets above M9 resolve to M9",
            });
        }
        (Speed::Effort(effort), Some(level)) => {
            let bucket = f32::from(9 - speed.resolved_native_preset().value()) / 10.0;
            if level > 1.0 {
                point = point.with_adjustment(ResolutionAdjustment::Clamped {
                    axis,
                    detail: "SVT-AV1 still effort is capped at 1.0",
                });
            }
            if bucket != effort.value() || matches!(requested, Some(Effort::Adaptive(_))) {
                point = point.with_adjustment(ResolutionAdjustment::Snapped {
                    axis,
                    detail: "effort resolved to a discrete SVT-AV1 still preset",
                });
            }
        }
        _ => {}
    }
    Ok((speed, point))
}

fn effort_speed(
    effort: Effort,
    policy: ConflictPolicy,
    image: &ImageCharacteristics,
) -> Result<(Speed, Option<f32>), EffortError> {
    let level = match effort {
        Effort::Fixed(level) => level,
        Effort::Adaptive(base) => Effort::adaptive_level_for_image(base, image),
        Effort::CodecSpecific(preset) => {
            return i8::try_from(preset)
                .ok()
                .and_then(NativePreset::new)
                .map(|preset| (preset.into(), None))
                .ok_or(EffortError::Unsupported);
        }
        _ => return Err(EffortError::Unsupported),
    };
    if level > 1.0 && policy != ConflictPolicy::SnapToSupported {
        return Err(EffortError::Unsupported);
    }
    StillEffort::new(level.min(1.0))
        .map(|effort| (effort.into(), Some(level)))
        .map_err(|_| EffortError::InvalidValue)
}

#[cfg(test)]
mod tests {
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
            apply(&request),
            Err(EncodeParamsError::Custom(CustomParamsError::Conflict {
                axis: ResolutionAxis::Effort,
                ..
            }))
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
        let (_, custom) =
            apply(&request.with_conflict_policy(ConflictPolicy::PreferCustom)).unwrap();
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
            apply(&request),
            Err(EncodeParamsError::Custom(
                CustomParamsError::Conflict { .. }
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
            DecodeComplexity::Normal
        );
        assert!(
            small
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
            apply(AvifEncoder::new(), &alias),
            Err(EncodeParamsError::Fidelity(
                FidelityTargetError::Substituted {
                    resolved: Fidelity::Lossless
                }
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
        let grain = AvifEncoder::new().with_film_grain(super::super::FilmGrainConfig {
            denoise_strength: 25,
            denoise_apply: true,
            ..Default::default()
        });
        for (encoder, request) in [
            (grain.clone(), &request),
            (grain.with_quality(99.5), &EncodeParams::new()),
            (AvifEncoder::new().with_tune(SvtTune::Vmaf), &request),
        ] {
            assert!(matches!(
                apply(encoder, request),
                Err(EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Fidelity,
                    ..
                })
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
                .try_with_params(&request, &image, StillInputFormat::Yuv420),
            Err(EncodeParamsError::Codec(_))
        ));
        let full = srgb.with_chroma_subsampling(ChromaSubsampling::Yuv444);
        assert!(matches!(
            full.clone()
                .with_color_space(1, 13, 0, false)
                .try_with_params(&request, &image, StillInputFormat::Yuv444),
            Err(EncodeParamsError::Codec(_))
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
        assert!(matches!(
            apply(
                template,
                &EncodeParams::new().with_fidelity(Fidelity::codec_quality(99.0))
            ),
            Err(EncodeParamsError::Codec(_))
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
            apply(AvifEncoder::new().with_chroma_q_override(12, 12), &lossless),
            Err(EncodeParamsError::UnsupportedKnob {
                axis: ResolutionAxis::Fidelity,
                ..
            })
        ));
        let (_, point) = apply(AvifEncoder::new().with_chroma_q_override(0, 0), &lossless).unwrap();
        assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
        let (_, point) = apply(AvifEncoder::new().with_chroma_q_override(12, 12), &lossy).unwrap();
        assert_eq!(point.effective_fidelity(), lossy.fidelity());

        for request in [&lossless, &lossy] {
            assert!(matches!(
                AvifEncoder::new()
                    .with_chroma_q_override(0, 0)
                    .try_with_params(request, &mono_image(), StillInputFormat::Monochrome,),
                Err(EncodeParamsError::UnsupportedKnob {
                    axis: ResolutionAxis::Custom,
                    ..
                })
            ));
        }
    }

    #[test]
    fn request_uses_the_same_configuration_validation_as_encode() {
        let image = mono_image();
        let apply = |request: &EncodeParams, input| {
            AvifEncoder::new().try_with_params(request, &image, input)
        };
        assert!(matches!(
            apply(
                &EncodeParams::new().with_decode_complexity(DecodeComplexity::Fast),
                StillInputFormat::Monochrome
            ),
            Err(EncodeParamsError::DecodeComplexity(_))
        ));
        let unsupported = EncodeParams::new().with_custom(
            SvtEncodeParams::new()
                .with_bit_depth(10)
                .with_chroma_subsampling(ChromaSubsampling::Yuv444),
        );
        assert!(matches!(
            apply(&unsupported, StillInputFormat::Yuv444),
            Err(EncodeParamsError::Codec(_))
        ));
        let inherited = AvifEncoder::new().with_lossless(true).with_quality(42.0);
        let (_, point) = inherited
            .try_with_params(&EncodeParams::new(), &image, StillInputFormat::Monochrome)
            .unwrap();
        assert_eq!(point.effective_fidelity(), Some(Fidelity::Lossless));
    }
}
