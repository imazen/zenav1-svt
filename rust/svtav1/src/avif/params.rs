//! Shared zencodec parameters for native AV1 still encodes.

use zencodec::{
    ImageFormat,
    encode::{
        ConflictPolicy, ConflictResolution, CustomCodecParams, CustomParamsError, DecodeComplexity,
        DecodeComplexityError, DecodeComplexityOption, Effort, EffortError, EncodeParams,
        EncodeParamsError, Fidelity, FidelityTargetError, LossyTarget, OperatingPoint,
        ResolutionAdjustment, ResolutionAxis, custom_params_eq,
    },
    estimate::ImageCharacteristics,
};

use super::{
    AvifEncoder, ChromaSubsampling, FastDecode, NativePreset, Speed, StillInputFormat,
    SvtReference, SvtTune,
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
    fast_decode: Option<FastDecode>,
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
            fast_decode: None,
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

    /// Set the output bit depth. The still encoder supports 8, 10, and 12
    /// (12-bit Profile 2 stills require [`super::EncodingPolicy::Zen`]).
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

    /// Select the native in-loop filter policy.
    pub const fn with_fast_decode(mut self, fast_decode: FastDecode) -> Self {
        self.fast_decode = Some(fast_decode);
        self
    }

    /// Selected native in-loop filter policy.
    pub const fn fast_decode(&self) -> Option<FastDecode> {
        self.fast_decode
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

const DECODE_OPTIONS: [(FastDecode, DecodeComplexityOption); 3] = [
    (
        FastDecode::Fastest,
        DecodeComplexityOption::new(DecodeComplexity::Fastest, "no in-loop filters")
            .with_native_level(FastDecode::Fastest.level() as i32),
    ),
    (
        FastDecode::Fast,
        DecodeComplexityOption::new(DecodeComplexity::Fast, "no loop restoration")
            .with_native_level(FastDecode::Fast.level() as i32),
    ),
    (
        FastDecode::Normal,
        DecodeComplexityOption::new(DecodeComplexity::Normal, "preset filters")
            .with_alias(DecodeComplexity::Unconstrained)
            .with_native_level(FastDecode::Normal.level() as i32),
    ),
];

impl AvifEncoder {
    /// Still-image decode tiers in fastest-first order.
    pub const fn supported_decode_complexities() -> &'static [DecodeComplexityOption] {
        &[
            DECODE_OPTIONS[0].1,
            DECODE_OPTIONS[1].1,
            DECODE_OPTIONS[2].1,
        ]
    }

    /// Apply a zencodec request and report the settings used for a raw AV1 still.
    ///
    /// Use the returned encoder with the declared dimensions and input format.
    /// Encoding checks plane lengths, sample packing, and any metadata
    /// supplied by a planar view.
    /// Codec-specific and generic integer effort use SVT's signed preset scale.
    /// An explicit native preset in the custom patch or template shares the
    /// effort axis. The custom patch supplies the native preset when both set it.
    ///
    /// Decode complexity selects the sequence's filter policy. The effective
    /// level describes that policy, including for coded-lossless frames, which
    /// bypass all in-loop filters independently of the configured level.
    /// A false streaming preference is satisfied by the complete-frame route.
    /// Work budgets and perceptual targets require calibration.
    /// Lossless requests require source-preserving settings. Codec quality
    /// values that map to QP 0 require `SnapToSupported` when requested explicitly.
    pub fn try_with_params(
        self,
        params: &EncodeParams,
        image: &ImageCharacteristics,
        input: StillInputFormat,
    ) -> Result<(Self, OperatingPoint), crate::At<super::EncodeError>> {
        self.apply_params(params, image, input)
            .map_err(|error| whereat::at!(super::EncodeError::Params(error)))
    }

    fn apply_params(
        mut self,
        params: &EncodeParams,
        image: &ImageCharacteristics,
        input: StillInputFormat,
    ) -> Result<(Self, OperatingPoint), EncodeParamsError> {
        let policy = params.conflict_policy();
        let (custom, foreign) = policy.extract_custom::<SvtEncodeParams>(params)?;
        let (fast_decode, mut point) = resolve_decode(
            self.fast_decode,
            custom.and_then(SvtEncodeParams::fast_decode),
            params.decode_complexity(),
            policy,
        )?;
        self.fast_decode = fast_decode;
        if let Some(adjustment) = foreign {
            point = point.with_adjustment(adjustment);
        }
        if let Some(custom) = custom {
            self.reference = custom.reference.unwrap_or(self.reference);
            self.tune = custom.tune.unwrap_or(self.tune);
            self.bit_depth = custom.bit_depth.unwrap_or(self.bit_depth);
            self.chroma_subsampling = custom.chroma_subsampling.unwrap_or(self.chroma_subsampling);
        }
        let requested_fidelity = params.fidelity();
        if let Some(fidelity) = requested_fidelity {
            self.apply_requested_fidelity(fidelity)?;
            point = point.with_requested_fidelity(fidelity);
        }
        point = advisory_adjustments(params, point)?;
        if image.frame_count() != 1 {
            return Err(EncodeParamsError::InvalidValue {
                axis: ResolutionAxis::Custom,
                detail: "SVT still params require exactly one frame",
            });
        }
        let (speed, point) = resolve_speed(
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
        let (fidelity, point) = self.resolve_fidelity(requested_fidelity, policy, point)?;
        self.validate_configuration_for_input(image.width(), image.height(), input)
            .map_err(|error| EncodeParamsError::Codec(Box::new(error)))?;
        let preset = self.resolved_native_preset();
        let effective = match speed {
            Speed::Effort(_) => Effort::Fixed(f32::from(9 - preset.value()) / 10.0),
            _ => Effort::CodecSpecific(i32::from(preset.value())),
        };
        let point = point
            .with_effective_fidelity(fidelity)
            .with_effective_effort(effective)
            .with_effective_native_effort(i32::from(preset.value()))
            .with_resolved_custom(
                SvtEncodeParams::new()
                    .with_preset(preset)
                    .with_reference(self.reference)
                    .with_tune(self.tune)
                    .with_bit_depth(self.bit_depth)
                    .with_chroma_subsampling(self.chroma_subsampling)
                    .with_fast_decode(self.fast_decode),
            );
        Ok((self, point))
    }

    fn apply_requested_fidelity(&mut self, request: Fidelity) -> Result<(), FidelityTargetError> {
        match request {
            Fidelity::Lossless => self.lossless = true,
            Fidelity::Lossy(LossyTarget::CodecSpecificQuality(quality)) => {
                if !quality.is_finite() {
                    return Err(FidelityTargetError::NonFinite);
                }
                self.lossless = false;
                self.quality = quality;
            }
            _ => return Err(FidelityTargetError::Unreported),
        }
        Ok(())
    }

    fn resolve_fidelity(
        &mut self,
        request: Option<Fidelity>,
        policy: ConflictPolicy,
        mut point: OperatingPoint,
    ) -> Result<(Fidelity, OperatingPoint), EncodeParamsError> {
        if self.resolved_qp() != 0 {
            return Ok((Fidelity::codec_quality(self.quality()), point));
        }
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
        if matches!(request, Some(Fidelity::Lossy(_))) {
            if policy != ConflictPolicy::SnapToSupported {
                return Err(FidelityTargetError::Substituted {
                    resolved: Fidelity::Lossless,
                }
                .into());
            }
            point = point.with_adjustment(ResolutionAdjustment::Snapped {
                axis: ResolutionAxis::Fidelity,
                detail: "this SVT quality resolves to lossless QP 0",
            });
        }

        // The native 10-bit 4:4:4 validator also needs this flag for QP-0 aliases.
        self.lossless = true;
        Ok((Fidelity::Lossless, point))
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

fn resolve_decode(
    template: FastDecode,
    custom: Option<FastDecode>,
    tier: Option<DecodeComplexity>,
    policy: ConflictPolicy,
) -> Result<(FastDecode, OperatingPoint), EncodeParamsError> {
    let axis = ResolutionAxis::DecodeComplexity;
    let mut effective = custom.unwrap_or(template);
    let mut adjustment = None;
    if let Some(tier) = tier {
        if let Some(&(requested, _)) = DECODE_OPTIONS.iter().find(|(_, opt)| opt.matches(tier)) {
            if custom.is_some_and(|native| native != requested) {
                let detail = "native filter policy conflicts with requested decode complexity";
                let (winner, change) = policy.resolve_conflict(axis, "fast_decode", detail)?;
                adjustment = Some(change);
                if winner == ConflictResolution::UseStandard {
                    effective = requested;
                }
            } else {
                effective = requested;
            }
        } else if policy == ConflictPolicy::SnapToSupported {
            adjustment = Some(ResolutionAdjustment::Snapped {
                axis,
                detail: "decode complexity resolved to the configured SVT filter policy",
            });
        } else {
            return Err(DecodeComplexityError::Unsupported.into());
        }
    }
    let option = DECODE_OPTIONS
        .iter()
        .find(|(native, _)| *native == effective)
        .expect("every SVT filter policy has a decode option")
        .1;
    let mut point = OperatingPoint::new(option.tier())
        .with_effective_decode_level(i32::from(effective.level()));
    if let Some(tier) = tier {
        point = point.with_requested_decode_complexity(tier);
    }
    if let Some(adjustment) = adjustment {
        point = point.with_adjustment(adjustment);
    }
    Ok((effective, point))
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
    let inherited = preset.map_or(template, Speed::from);
    let Some(requested) = requested else {
        return Ok((inherited, record_preset_clamp(inherited, point)));
    };
    requested.validate()?;
    point = point.with_requested_effort(requested);
    let (standard, evaluated_level) = effort_speed(requested, policy, image)?;
    if preset.is_some() && standard.resolved_native_preset() != inherited.resolved_native_preset() {
        let detail = "native preset conflicts with effort";
        let (winner, adjustment) = policy.resolve_conflict(axis, "preset", detail)?;
        point = point.with_adjustment(adjustment);
        if winner == ConflictResolution::UseCustom {
            return Ok((inherited, record_preset_clamp(inherited, point)));
        }
    }

    if let (Speed::Effort(effort), Some(level)) = (standard, evaluated_level) {
        let bucket = f32::from(9 - standard.resolved_native_preset().value()) / 10.0;
        if level > 1.0 {
            point = point.with_adjustment(ResolutionAdjustment::Clamped {
                axis,
                detail: "SVT-AV1 still effort is capped at 1.0",
            });
        }
        if bucket != effort.value() || matches!(requested, Effort::Adaptive(_)) {
            point = point.with_adjustment(ResolutionAdjustment::Snapped {
                axis,
                detail: "effort resolved to a discrete SVT-AV1 still preset",
            });
        }
    }
    Ok((standard, record_preset_clamp(standard, point)))
}

fn record_preset_clamp(speed: Speed, point: OperatingPoint) -> OperatingPoint {
    match speed {
        Speed::Preset(preset) if preset.value() > 9 => {
            point.with_adjustment(ResolutionAdjustment::Clamped {
                axis: ResolutionAxis::Effort,
                detail: "all-intra presets above M9 resolve to M9",
            })
        }
        _ => point,
    }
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
mod tests;
