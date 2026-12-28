//! Public configuration and telemetry types for `zenpsy-api` perceptual RDO.

use core::num::NonZeroUsize;

use crate::At;
use crate::avif::{EncodeError, EncodedAvif, NativePreset};

/// How spatial distortion maps are pooled and converted into multiplicative
/// superblock qstep and 16x16 lambda updates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[non_exhaustive]
pub enum PsySteeringPolicy {
    /// Inspect the metric's [`zenpsy_api::ScoreSpec`] (`SpatialPooling` and
    /// `ScoreScale`) automatically:
    /// - [`zenpsy_api::SpatialPooling::Max`] -> peak-oriented pooling with degree-1 damping.
    /// - [`zenpsy_api::ScoreScale::PerceptualDistance`] -> `L_p` / mean pooling with
    ///   degree-1 damping (`0.75`).
    /// - [`zenpsy_api::ScoreScale::LinearEnergy`] or other -> energy-like damping (`0.5`).
    #[default]
    Auto,
    /// Peak-oriented steering modeled on Butteraugli (`max` per block,
    /// degree-1 exponent `0.75`).
    Butteraugli,
    /// `L_4`-pooled steering modeled on Zensim-A (`p = 4.0`, exponent `0.5`).
    ZensimA,
    /// Explicit power-law steering: `ratio = (scale * tile_density / ref_density)`.
    /// Set `block_p_norm` to `f64::INFINITY` for max pooling, `1.0` for mean
    /// pooling, or any positive finite `p` for Minkowski `L_p` pooling.
    PowerLaw {
        /// Multiplicative scale applied to pooled block density.
        scale: f64,
        /// Damping exponent applied to the error ratio (`qstep *= ratio^(-strength * exponent)`).
        exponent: f64,
        /// Spatial pooling norm inside each block (`1.0` = mean, `p > 0` = `L_p`, `inf` = max).
        block_p_norm: f64,
    },
    /// Normalize each block's mean density directly against the frame's scalar
    /// loss (`tile_scale * tile_density / frame_loss`).
    RelativeToScore {
        /// Multiplier on block density relative to the frame scalar loss.
        tile_scale: f64,
    },
}

/// Pixel representation passed to the injected [`zenpsy_api`] metric.
///
/// Both the reference input and every encoder reconstruction pass through the
/// exact same conversion so lossless reconstruction produces zero distortion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum PsyReconFormat {
    /// Automatically select the lowest-overhead format from each metric's
    /// [`zenpsy_api::Metric::preferred_input_format`] on 8-bit SDR BT.709 color
    /// inputs, falling back to [`Self::LinearRgbF32Planar`] for unspecified
    /// metrics, 10-/12-bit inputs, HDR transfers (PQ/HLG), wide-gamut or
    /// unknown primaries, and monochrome inputs.
    #[default]
    Auto,
    /// Packed `f32` linear RGB (`formats::RGBF32_LINEAR` or wide-gamut linear
    /// RGB matching source primaries). Accepted by `butteraugli`, `zensim`,
    /// `fast-ssim2`, and high-bit-depth metrics.
    LinearRgbF32Packed,
    /// Three separate `f32` linear `[R, G, B]` planes (`FrameView::Planar`),
    /// avoiding packed-to-planar shuffles for planar-native perceptual metrics.
    LinearRgbF32Planar,
    /// Packed 8-bit sRGB (`formats::RGB8_SRGB`), compatible with every 8-bit
    /// RGB `zenpsy-api` metric.
    SrgbU8Packed,
    /// Reconstructed `[Y]`, `[Y, Cb, Cr]`, or `[R, G, B]` planes directly at
    /// the encoder's native bit depth (`u8` or `u16` LSB), without RGB or
    /// transfer conversion.
    NativePlanar,
}

/// Configuration for `zenpsy-api` perceptual RDO (Tiers 1, 2, and 3).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct PsyRdoConfig {
    iterations: usize,
    probe_preset: Option<NativePreset>,
    sb_q_strength: f64,
    lambda_strength: f64,
    multiply_tune_rdmult: bool,
    delta_q_res: u8,
    max_sb_delta_q: u8,
    policy: PsySteeringPolicy,
    recon_format: PsyReconFormat,
    patch_recon_format: Option<PsyReconFormat>,
    veto_recon_format: Option<PsyReconFormat>,
    score_key: Option<String>,
    patch_score_key: Option<String>,
    veto_score_key: Option<String>,
    map_key: Option<String>,
    target_loss: Option<f64>,
    veto_tolerance: f64,
    cue_weight: f64,
    enable_patch_cdef_rdo: bool,
    enable_patch_lr_rdo: bool,
    max_threads: Option<NonZeroUsize>,
    fixed_point_eps: f64,
    rate_weight: f64,
}

impl Default for PsyRdoConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PsyRdoConfig {
    /// Default perceptual RDO configuration: 3 outer iterations, per-16x16
    /// Lagrangian lambda modulation (`0.90`, multiplying active tune factors),
    /// per-64x64 SB `delta_q` opt-in (`0.0`, `res = 2`, max `±12`), auto
    /// policy, [`PsyReconFormat::Auto`] driven by each metric's
    /// [`zenpsy_api::Metric::preferred_input_format`], iso-bitrate rate weight
    /// `1.0`, and patch CDEF+LR refinement enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            iterations: 3,
            probe_preset: None,
            sb_q_strength: 0.0,
            lambda_strength: 0.90,
            multiply_tune_rdmult: true,
            delta_q_res: 2,
            max_sb_delta_q: 12,
            policy: PsySteeringPolicy::Auto,
            recon_format: PsyReconFormat::Auto,
            patch_recon_format: None,
            veto_recon_format: None,
            score_key: None,
            patch_score_key: None,
            veto_score_key: None,
            map_key: None,
            target_loss: None,
            veto_tolerance: 0.02,
            cue_weight: 0.50,
            enable_patch_cdef_rdo: true,
            enable_patch_lr_rdo: true,
            max_threads: None,
            fixed_point_eps: 1e-3,
            rate_weight: 1.0,
        }
    }

    /// Number of outer recon-only probe evaluations (including the baseline
    /// probe at iteration 0). Must be in `1..=32`.
    #[must_use]
    pub fn with_iterations(mut self, iterations: usize) -> Self {
        self.iterations = iterations;
        self
    }

    /// Optional faster [`NativePreset`] for recon-only probe iterations while
    /// keeping the encoder's configured preset for the final normative encode.
    #[must_use]
    pub fn with_probe_preset(mut self, preset: Option<NativePreset>) -> Self {
        self.probe_preset = preset;
        self
    }

    /// Gain for per-64x64 superblock `delta_q` updates (`0.0` disables SB
    /// `delta_q` steering; valid range `0.0..=4.0`).
    #[must_use]
    pub fn with_sb_q_strength(mut self, strength: f64) -> Self {
        self.sb_q_strength = strength;
        self
    }

    /// Gain for per-16x16 `SsimRdmult` lambda scaling (`0.0` disables 16x16
    /// lambda modulation; valid range `0.0..=4.0`).
    #[must_use]
    pub fn with_lambda_strength(mut self, strength: f64) -> Self {
        self.lambda_strength = strength;
        self
    }

    /// Whether 16x16 perceptual lambda factors multiply the active tune's
    /// `SsimRdmult` factors (`true`, default) or replace them (`false`).
    #[must_use]
    pub fn with_multiply_tune_rdmult(mut self, multiply: bool) -> Self {
        self.multiply_tune_rdmult = multiply;
        self
    }

    /// AV1 frame-header `delta_q_res` (`1`, `2`, `4`, or `8`).
    #[must_use]
    pub fn with_delta_q_res(mut self, res: u8) -> Self {
        self.delta_q_res = res;
        self
    }

    /// Maximum magnitude `|sb_qindex - base_qindex|` per superblock (`0..=127`).
    #[must_use]
    pub fn with_max_sb_delta_q(mut self, max_delta: u8) -> Self {
        self.max_sb_delta_q = max_delta;
        self
    }

    /// Spatial pooling and step-damping policy.
    #[must_use]
    pub fn with_policy(mut self, policy: PsySteeringPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Frame format delivered to the primary (Tier 2) metric, or to the
    /// Tier 3 patch metric when no primary metric is attached and
    /// [`Self::with_patch_recon_format`] is unset.
    ///
    /// Defaults to [`PsyReconFormat::Auto`], which resolves independently per
    /// attached metric slot via [`zenpsy_api::Metric::preferred_input_format`].
    /// Use [`Self::with_patch_recon_format`] and [`Self::with_veto_recon_format`]
    /// to override those slots independently on heterogeneous requests.
    #[must_use]
    pub fn with_recon_format(mut self, format: PsyReconFormat) -> Self {
        self.recon_format = format;
        self
    }

    /// Override the frame format delivered to the Tier 3 patch metric
    /// independently of [`Self::with_recon_format`].
    #[must_use]
    pub fn with_patch_recon_format(mut self, format: PsyReconFormat) -> Self {
        self.patch_recon_format = Some(format);
        self
    }

    /// Override the frame format delivered to the Tier 2 veto metric
    /// independently of [`Self::with_recon_format`].
    #[must_use]
    pub fn with_veto_recon_format(mut self, format: PsyReconFormat) -> Self {
        self.veto_recon_format = Some(format);
        self
    }

    /// Select an explicit scalar score key for the primary (Tier 2) metric
    /// instead of [`zenpsy_api::EvaluationRef::rdo_score`].
    ///
    /// Also applies to Tier 3 when no separate primary metric or
    /// [`Self::with_patch_score_key`] is set.
    #[must_use]
    pub fn with_score_key(mut self, key: impl Into<String>) -> Self {
        self.score_key = Some(key.into());
        self
    }

    /// Select an explicit scalar score key for the Tier 3 patch metric
    /// independently of [`Self::with_score_key`].
    ///
    /// When unset on a heterogeneous Tier 2 + Tier 3 request, Tier 3 selects
    /// its scalar via [`zenpsy_api::EvaluationRef::rdo_score`].
    #[must_use]
    pub fn with_patch_score_key(mut self, key: impl Into<String>) -> Self {
        self.patch_score_key = Some(key.into());
        self
    }

    /// Select an explicit scalar score key for the Tier 2 veto metric
    /// instead of [`zenpsy_api::EvaluationRef::rdo_score`].
    #[must_use]
    pub fn with_veto_score_key(mut self, key: impl Into<String>) -> Self {
        self.veto_score_key = Some(key.into());
        self
    }

    /// Select an explicit diagnostic map key instead of `EvalOpts::with_native_map()`.
    #[must_use]
    pub fn with_map_key(mut self, key: impl Into<String>) -> Self {
        self.map_key = Some(key.into());
        self
    }

    /// Optional explicit target distortion density. When `None` (default),
    /// updates self-normalize around the frame's mean density so average
    /// bitrate stays anchored to the encoder's configured quality.
    #[must_use]
    pub fn with_target_loss(mut self, target_loss: Option<f64>) -> Self {
        self.target_loss = target_loss;
        self
    }

    /// Maximum allowed relative regression of the veto metric above its
    /// baseline loss (`0.02` = 2% tolerance).
    #[must_use]
    pub fn with_veto_tolerance(mut self, tolerance: f64) -> Self {
        self.veto_tolerance = tolerance;
        self
    }

    /// Weighting strength in `[0.0, 1.0]` for Tier 1 [`zenpsy_api::cues::CueEvaluation`]
    /// maps and [`zenpsy_api::cues::SemanticRegion`] boosts.
    #[must_use]
    pub fn with_cue_weight(mut self, weight: f64) -> Self {
        self.cue_weight = weight;
        self
    }

    /// Enable or disable per-64x64 CDEF strength refinement in Tier 3 patch RDO.
    #[must_use]
    pub fn with_patch_cdef_rdo(mut self, enable: bool) -> Self {
        self.enable_patch_cdef_rdo = enable;
        self
    }

    /// Enable or disable per-restoration-unit Wiener/SGR toggle refinement in
    /// Tier 3 patch RDO.
    #[must_use]
    pub fn with_patch_lr_rdo(mut self, enable: bool) -> Self {
        self.enable_patch_lr_rdo = enable;
        self
    }

    /// Advisory maximum worker threads forwarded to [`zenpsy_api::EvalOpts::with_max_threads`].
    #[must_use]
    pub fn with_max_threads(mut self, threads: Option<NonZeroUsize>) -> Self {
        self.max_threads = threads;
        self
    }

    /// Fixed-point early-stop threshold on max relative 16x16 lambda change
    /// once per-SB qindexes have converged.
    #[must_use]
    pub fn with_fixed_point_eps(mut self, eps: f64) -> Self {
        self.fixed_point_eps = eps;
        self
    }

    /// Iso-BD-rate trade-off exponent weighting probe bitstream bytes against
    /// perceptual distortion (`0.0` = pure distortion with recon-only probes;
    /// default `1.0` measures probe bytes and guards bitrate drift).
    #[must_use]
    pub fn with_rate_weight(mut self, weight: f64) -> Self {
        self.rate_weight = weight;
        self
    }

    /// Configured outer iteration limit.
    pub const fn iterations(&self) -> usize {
        self.iterations
    }

    /// Configured optional fast probe preset.
    pub const fn probe_preset(&self) -> Option<NativePreset> {
        self.probe_preset
    }

    /// Configured per-SB `delta_q` gain.
    pub const fn sb_q_strength(&self) -> f64 {
        self.sb_q_strength
    }

    /// Configured per-16x16 lambda gain.
    pub const fn lambda_strength(&self) -> f64 {
        self.lambda_strength
    }

    /// Configured `delta_q_res`.
    pub const fn delta_q_res(&self) -> u8 {
        self.delta_q_res
    }

    /// Configured max `|sb_q - base_q|`.
    pub const fn max_sb_delta_q(&self) -> u8 {
        self.max_sb_delta_q
    }

    /// Configured steering policy.
    pub const fn policy(&self) -> PsySteeringPolicy {
        self.policy
    }

    /// Configured reconstruction format for the injected metric(s).
    pub const fn recon_format(&self) -> PsyReconFormat {
        self.recon_format
    }

    /// Explicit reconstruction format override for the Tier 3 patch metric, if set.
    pub const fn patch_recon_format(&self) -> Option<PsyReconFormat> {
        self.patch_recon_format
    }

    /// Explicit reconstruction format override for the Tier 2 veto metric, if set.
    pub const fn veto_recon_format(&self) -> Option<PsyReconFormat> {
        self.veto_recon_format
    }

    /// Configured veto relative tolerance.
    pub const fn veto_tolerance(&self) -> f64 {
        self.veto_tolerance
    }

    /// Configured Tier 1 cue weighting strength.
    pub const fn cue_weight(&self) -> f64 {
        self.cue_weight
    }

    /// Whether 16x16 perceptual lambda factors multiply active tune factors.
    pub const fn multiply_tune_rdmult(&self) -> bool {
        self.multiply_tune_rdmult
    }

    /// Explicit scalar score key override for the primary metric, if configured.
    pub fn score_key(&self) -> Option<&str> {
        self.score_key.as_deref()
    }

    /// Explicit scalar score key override for the Tier 3 patch metric, if configured.
    pub fn patch_score_key(&self) -> Option<&str> {
        self.patch_score_key.as_deref()
    }

    /// Explicit scalar score key override for the Tier 2 veto metric, if configured.
    pub fn veto_score_key(&self) -> Option<&str> {
        self.veto_score_key.as_deref()
    }

    /// Explicit diagnostic map key override, if configured.
    pub fn map_key(&self) -> Option<&str> {
        self.map_key.as_deref()
    }

    /// Explicit target distortion density, if configured.
    pub const fn target_loss(&self) -> Option<f64> {
        self.target_loss
    }

    /// Whether Tier 3 per-64x64 CDEF patch RDO is enabled.
    pub const fn enable_patch_cdef_rdo(&self) -> bool {
        self.enable_patch_cdef_rdo
    }

    /// Whether Tier 3 per-RU loop-restoration patch RDO is enabled.
    pub const fn enable_patch_lr_rdo(&self) -> bool {
        self.enable_patch_lr_rdo
    }

    /// Advisory worker thread ceiling forwarded to `EvalOpts`.
    pub const fn max_threads(&self) -> Option<NonZeroUsize> {
        self.max_threads
    }

    /// Fixed-point early-stop threshold on max relative lambda change.
    pub const fn fixed_point_eps(&self) -> f64 {
        self.fixed_point_eps
    }

    /// Iso-BD-rate probe byte weight (`0.0` = distortion-only recon probes).
    pub const fn rate_weight(&self) -> f64 {
        self.rate_weight
    }

    pub(super) fn validate(&self) -> Result<(), At<EncodeError>> {
        if !(1..=32).contains(&self.iterations) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::iterations must be in 1..=32",
            )));
        }
        if !matches!(self.delta_q_res, 1 | 2 | 4 | 8) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::delta_q_res must be 1, 2, 4, or 8",
            )));
        }
        if self.max_sb_delta_q > 127 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::max_sb_delta_q must be in 0..=127",
            )));
        }
        if !self.sb_q_strength.is_finite() || !(0.0..=4.0).contains(&self.sb_q_strength) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::sb_q_strength must be finite and in 0.0..=4.0",
            )));
        }
        if !self.lambda_strength.is_finite() || !(0.0..=4.0).contains(&self.lambda_strength) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::lambda_strength must be finite and in 0.0..=4.0",
            )));
        }
        if !self.veto_tolerance.is_finite() || self.veto_tolerance < 0.0 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::veto_tolerance must be finite and >= 0.0",
            )));
        }
        if !self.cue_weight.is_finite() || !(0.0..=1.0).contains(&self.cue_weight) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::cue_weight must be finite and in 0.0..=1.0",
            )));
        }
        if !self.fixed_point_eps.is_finite() || self.fixed_point_eps < 0.0 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::fixed_point_eps must be finite and >= 0.0",
            )));
        }
        if !self.rate_weight.is_finite() || !(0.0..=4.0).contains(&self.rate_weight) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::rate_weight must be finite and in 0.0..=4.0",
            )));
        }
        if let Some(t) = self.target_loss
            && (!t.is_finite() || t <= 0.0)
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoConfig::target_loss must be finite and > 0.0",
            )));
        }
        match self.policy {
            PsySteeringPolicy::PowerLaw {
                scale,
                exponent,
                block_p_norm,
            } => {
                if !scale.is_finite()
                    || scale <= 0.0
                    || !exponent.is_finite()
                    || exponent <= 0.0
                    || block_p_norm.is_nan()
                    || block_p_norm <= 0.0
                {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "PsySteeringPolicy::PowerLaw parameters must be positive (scale/exponent finite)",
                    )));
                }
            }
            PsySteeringPolicy::RelativeToScore { tile_scale } => {
                if !tile_scale.is_finite() || tile_scale <= 0.0 {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "PsySteeringPolicy::RelativeToScore::tile_scale must be finite and > 0.0",
                    )));
                }
            }
            PsySteeringPolicy::Auto
            | PsySteeringPolicy::Butteraugli
            | PsySteeringPolicy::ZensimA => {}
        }
        Ok(())
    }
}

/// Telemetry recorded during a perceptual RDO encode.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct PsyRdoStats {
    pub(super) iterations_run: usize,
    pub(super) early_stopped: bool,
    pub(super) baseline_loss: f64,
    pub(super) final_loss: f64,
    pub(super) veto_baseline_loss: Option<f64>,
    pub(super) veto_final_loss: Option<f64>,
    pub(super) veto_rejections: usize,
    pub(super) base_qindex: u8,
    pub(super) sb_qindex_min: u8,
    pub(super) sb_qindex_max: u8,
    pub(super) cdef_blocks_changed: usize,
    pub(super) lr_units_changed: usize,
    pub(super) cdef_baseline_loss: Option<f64>,
    pub(super) cdef_final_loss: Option<f64>,
    pub(super) lr_baseline_loss: Option<f64>,
    pub(super) lr_final_loss: Option<f64>,
}

impl PsyRdoStats {
    pub(super) fn empty(base_qindex: u8, sb_qindex_min: u8, sb_qindex_max: u8) -> Self {
        Self {
            iterations_run: 0,
            early_stopped: false,
            baseline_loss: f64::NAN,
            final_loss: f64::NAN,
            veto_baseline_loss: None,
            veto_final_loss: None,
            veto_rejections: 0,
            base_qindex,
            sb_qindex_min,
            sb_qindex_max,
            cdef_blocks_changed: 0,
            lr_units_changed: 0,
            cdef_baseline_loss: None,
            cdef_final_loss: None,
            lr_baseline_loss: None,
            lr_final_loss: None,
        }
    }

    /// Number of probe evaluations executed in the outer loop.
    pub const fn iterations_run(&self) -> usize {
        self.iterations_run
    }

    /// Whether the outer loop terminated early at a deterministic fixed point.
    pub const fn early_stopped(&self) -> bool {
        self.early_stopped
    }

    /// Metric loss on the baseline reconstruction (`NaN` for cues-only encodes
    /// with no metric).
    ///
    /// For Tier 2 requests this is the primary metric's iteration-0 loss. For
    /// standalone Tier 3 requests where CDEF refinement ran on a frame that
    /// also runs loop restoration, this is an estimate (`final_loss` plus the
    /// refined stage delta(s)); inspect [`Self::cdef_baseline_loss`]/
    /// [`Self::cdef_final_loss`] and [`Self::lr_baseline_loss`]/
    /// [`Self::lr_final_loss`] for exact per-stage measurements.
    pub const fn baseline_loss(&self) -> f64 {
        self.baseline_loss
    }

    /// Metric loss on the winning final decoded reconstruction (`NaN` for
    /// cues-only encodes with no metric).
    ///
    /// For Tier 2 requests this is evaluated by the primary metric; for
    /// standalone Tier 3 requests it is evaluated by the patch metric.
    pub const fn final_loss(&self) -> f64 {
        self.final_loss
    }

    /// Veto metric loss on the baseline reconstruction, when a veto was used.
    pub const fn veto_baseline_loss(&self) -> Option<f64> {
        self.veto_baseline_loss
    }

    /// Veto metric loss on the winning final reconstruction, when a veto was used.
    pub const fn veto_final_loss(&self) -> Option<f64> {
        self.veto_final_loss
    }

    /// Number of Tier 2 outer-loop proposals and Tier 3 refinements rejected
    /// by the veto metric.
    pub const fn veto_rejections(&self) -> usize {
        self.veto_rejections
    }

    /// Frame `base_qindex` of the winning encode.
    pub const fn base_qindex(&self) -> u8 {
        self.base_qindex
    }

    /// Minimum per-64x64 superblock qindex in the winning plan.
    pub const fn sb_qindex_min(&self) -> u8 {
        self.sb_qindex_min
    }

    /// Maximum per-64x64 superblock qindex in the winning plan.
    pub const fn sb_qindex_max(&self) -> u8 {
        self.sb_qindex_max
    }

    /// Number of 64x64 CDEF filter blocks changed by Tier 3 patch RDO.
    pub const fn cdef_blocks_changed(&self) -> usize {
        self.cdef_blocks_changed
    }

    /// Number of loop-restoration units changed by Tier 3 patch RDO.
    pub const fn lr_units_changed(&self) -> usize {
        self.lr_units_changed
    }

    /// Exact patch-metric loss immediately before Tier 3 CDEF refinement, when
    /// the CDEF patch stage ran.
    pub const fn cdef_baseline_loss(&self) -> Option<f64> {
        self.cdef_baseline_loss
    }

    /// Exact patch-metric loss immediately after Tier 3 CDEF refinement, when
    /// the CDEF patch stage ran.
    pub const fn cdef_final_loss(&self) -> Option<f64> {
        self.cdef_final_loss
    }

    /// Exact patch-metric loss immediately before Tier 3 loop-restoration
    /// refinement, when the LR patch stage ran.
    pub const fn lr_baseline_loss(&self) -> Option<f64> {
        self.lr_baseline_loss
    }

    /// Exact patch-metric loss immediately after Tier 3 loop-restoration
    /// refinement, when the LR patch stage ran.
    pub const fn lr_final_loss(&self) -> Option<f64> {
        self.lr_final_loss
    }
}

/// Raw AV1 still output paired with perceptual RDO telemetry.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct EncodedAvifWithPsy {
    pub(super) encoded: EncodedAvif,
    pub(super) stats: PsyRdoStats,
}

impl EncodedAvifWithPsy {
    /// Borrow the encoded AV1 still.
    pub fn encoded(&self) -> &EncodedAvif {
        &self.encoded
    }

    /// Consume and return the encoded AV1 still.
    pub fn into_encoded(self) -> EncodedAvif {
        self.encoded
    }

    /// Borrow perceptual RDO statistics.
    pub fn stats(&self) -> &PsyRdoStats {
        &self.stats
    }

    /// Borrow the raw AV1 OBU bitstream bytes.
    pub fn data(&self) -> &[u8] {
        self.encoded.data()
    }

    /// Consume and return the raw AV1 OBU bitstream bytes.
    pub fn into_data(self) -> Vec<u8> {
        self.encoded.into_data()
    }
}
