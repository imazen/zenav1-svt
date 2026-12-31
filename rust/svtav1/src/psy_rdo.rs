//! Perceptual rate-distortion optimization (RDO) via [`zenpsy_api`] dependency
//! injection.
//!
//! This module connects `zenav1-svt`'s native AV1 spatial RDO levers to any
//! external metric or visual-importance cue model implementing [`zenpsy_api`]
//! traits without adding any metric crate to `zenav1-svt`'s dependency graph:
//!
//! - **Tier 1 (zero extra pass)** — visual-importance cues
//!   ([`zenpsy_api::cues::CueEvaluation`]) mapped directly onto per-64x64
//!   `SbQindexPlan` and per-16x16 `SsimRdmult` lambda multipliers.
//! - **Tier 2 (iterative perceptual RDO)** — recon-only or byte-weighted probe
//!   passes against any [`zenpsy_api::PrepareReference`] metric (with optional
//!   heterogeneous veto metric and cue weighting), steering per-64x64
//!   superblock `delta_q` and per-16x16 lambda multipliers via single-pass
//!   `MapView::visit_rect_densities` pooling with deterministic fixed-point
//!   early stopping.
//! - **Tier 3 (post-filter incremental patch RDO)** — per-64x64 CDEF strength
//!   index and per-restoration-unit Wiener/SGR toggle refinement via
//!   [`zenpsy_api::PreparePatchSession`] / [`zenpsy_api::PatchSession`] before
//!   final entropy coding.
//!
//! Use [`crate::psy_rdo::PsyRdoRequest`] with [`crate::avif::AvifEncoder::encode_planar_with_psy_request`]
//! to compose any combination of Tiers 1–3 (including heterogeneous Tier 2 +
//! Tier 3, e.g. one metric for outer-loop spatial RDO and another for CDEF/LR
//! patch RDO, plus optional [`how_far::Pulse`] progress/cancellation), or use
//! the single-tier convenience helpers on [`crate::avif::AvifEncoder`].
//!
//! All `zenpsy` RDO entry points are Zen extensions and are explicitly refused
//! under [`crate::avif::EncodingPolicy::SvtParity`] and lossless encoding (`QP == 0`).

mod config;
mod patch_filter;
mod recon_buf;
mod steering;

pub use config::{
    EncodedAvifWithPsy, PsyRdoConfig, PsyRdoStats, PsyReconFormat, PsySteeringPolicy,
};

use core::cell::Cell;

use svtav1_encoder::pipeline::{EncodePipeline, RdmultFactorsOverride, SbQindexPlan};
use svtav1_types::chroma::ChromaFormat;
use zenpixels::{ChromaSiting, Cicp, PlanarView, PlaneRole};
use zenpsy_api::cues::{CueEvaluation, CueView};
use zenpsy_api::{
    EvalOpts, EvaluationRef, FrameView, InputFormatPreference, MetricResult, PatchSession,
    PreparePatchSession, PrepareReference, PreparedReference, ScoreScale, WarmReference,
    prepare_reference,
};

use patch_filter::PatchPostFilterRefiner;
use recon_buf::{ReconFrameBuf, fill_buf_from_pipeline_recon};
use steering::{
    build_cue_overrides, compute_b16_and_sb_mse, compute_next_spatial_plan,
    compute_tune_rdmult_if_active, pool_b16_and_sb_densities, resolve_steering_params,
};

use crate::At;
use crate::avif::{
    AvifEncoder, EncodeError, EncodedAvif, EncodingPolicy, NativePreset, StillInputFormat,
    metric_error,
};

// ============================================================================
// Composable request type & marker placeholders
// ============================================================================

/// Marker indicating no primary or veto metric is attached to a [`PsyRdoRequest`].
#[derive(Debug, Clone, Copy)]
pub struct NoMetric(());

/// Marker indicating no Tier 1 cues are attached to a [`PsyRdoRequest`].
#[derive(Debug, Clone, Copy)]
pub struct NoCues(());

/// Marker indicating no Tier 3 patch metric is attached to a [`PsyRdoRequest`].
#[derive(Debug, Clone, Copy)]
pub struct NoPatch(());

/// Composable perceptual RDO request for
/// [`AvifEncoder::encode_planar_with_psy_request`].
///
/// Attach any non-empty subset of:
/// - Tier 1 visual-importance cues ([`Self::with_cues`])
/// - Tier 2 iterative primary metric ([`Self::with_primary`])
/// - Tier 2 heterogeneous veto metric ([`Self::with_veto`])
/// - Tier 3 post-filter CDEF/LR patch metric ([`Self::with_patch_metric`])
/// - Unified [`how_far::Pulse`] ([`Self::with_pulse`]) and/or
///   [`enough::Stop`] ([`Self::with_stop`]) cancellation
///
/// Tier 2 outer iterations run **only** when [`Self::with_primary`] is
/// attached; attaching only [`Self::with_patch_metric`] always runs Tier 3
/// post-filter refinement on a single encode pass without requiring a spatial
/// error map. To combine Tier 2 and Tier 3 (with the same or different
/// metrics), attach both [`Self::with_primary`] and [`Self::with_patch_metric`].
pub struct PsyRdoRequest<'a, M = NoMetric, V = NoMetric, C = NoCues, P = NoPatch> {
    config: &'a PsyRdoConfig,
    primary: Option<&'a M>,
    veto: Option<&'a V>,
    cues: Option<&'a C>,
    patch: Option<&'a P>,
    pulse: Option<&'a dyn how_far::Pulse>,
    stop: &'a dyn enough::Stop,
}

impl<'a> PsyRdoRequest<'a, NoMetric, NoMetric, NoCues, NoPatch> {
    /// Start a new perceptual RDO request with `config` and no attached tiers.
    #[must_use]
    pub fn new(config: &'a PsyRdoConfig) -> Self {
        Self {
            config,
            primary: None,
            veto: None,
            cues: None,
            patch: None,
            pulse: None,
            stop: &enough::Unstoppable,
        }
    }
}

impl<'a, M, V, C, P> PsyRdoRequest<'a, M, V, C, P> {
    /// Attach a Tier 2 iterative primary metric.
    #[must_use]
    pub fn with_primary<M2: PrepareReference>(
        self,
        primary: &'a M2,
    ) -> PsyRdoRequest<'a, M2, V, C, P> {
        PsyRdoRequest {
            config: self.config,
            primary: Some(primary),
            veto: self.veto,
            cues: self.cues,
            patch: self.patch,
            pulse: self.pulse,
            stop: self.stop,
        }
    }

    /// Attach a heterogeneous veto metric that rejects Tier 2 proposals and
    /// Tier 3 post-filter refinements regressing past
    /// `veto_baseline * (1.0 + config.veto_tolerance())`.
    #[must_use]
    pub fn with_veto<V2: PrepareReference>(self, veto: &'a V2) -> PsyRdoRequest<'a, M, V2, C, P> {
        PsyRdoRequest {
            config: self.config,
            primary: self.primary,
            veto: Some(veto),
            cues: self.cues,
            patch: self.patch,
            pulse: self.pulse,
            stop: self.stop,
        }
    }

    /// Attach Tier 1 visual-importance cues and/or semantic regions.
    #[must_use]
    pub fn with_cues<C2: CueEvaluation>(self, cues: &'a C2) -> PsyRdoRequest<'a, M, V, C2, P> {
        PsyRdoRequest {
            config: self.config,
            primary: self.primary,
            veto: self.veto,
            cues: Some(cues),
            patch: self.patch,
            pulse: self.pulse,
            stop: self.stop,
        }
    }

    /// Attach a Tier 3 incremental [`PreparePatchSession`] metric for CDEF and
    /// loop-restoration refinement on the final encode pass.
    #[must_use]
    pub fn with_patch_metric<P2>(self, patch: &'a P2) -> PsyRdoRequest<'a, M, V, C, P2>
    where
        P2: PrepareReference,
        P2::Prepared: PreparePatchSession,
    {
        PsyRdoRequest {
            config: self.config,
            primary: self.primary,
            veto: self.veto,
            cues: self.cues,
            patch: Some(patch),
            pulse: self.pulse,
            stop: self.stop,
        }
    }

    /// Attach a call-scoped [`how_far::Pulse`] forwarded into metric
    /// evaluations and checked for encoder cancellation.
    #[must_use]
    pub fn with_pulse(mut self, pulse: &'a dyn how_far::Pulse) -> Self {
        self.pulse = Some(pulse);
        self
    }

    /// Attach a call-scoped [`enough::Stop`] cancellation token.
    #[must_use]
    pub fn with_stop(mut self, stop: &'a dyn enough::Stop) -> Self {
        self.stop = stop;
        self
    }
}

// ============================================================================
// Public entry points on AvifEncoder
// ============================================================================

impl AvifEncoder {
    /// Encode a still image with any composed combination of Tiers 1–3
    /// perceptual RDO described by [`PsyRdoRequest`].
    pub fn encode_planar_with_psy_request<'a, M, V, C, P>(
        &self,
        view: &PlanarView<'_>,
        request: PsyRdoRequest<'a, M, V, C, P>,
    ) -> Result<EncodedAvifWithPsy, At<EncodeError>>
    where
        M: PrepareReference,
        V: PrepareReference,
        C: CueEvaluation,
        P: PrepareReference,
        P::Prepared: PreparePatchSession,
    {
        if request.primary.is_none() && request.cues.is_none() && request.patch.is_none() {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoRequest requires at least one of cues, primary metric, or patch metric",
            )));
        }
        let runs_tier2 = request.primary.is_some();
        if request.veto.is_some() && !runs_tier2 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoRequest::with_veto requires Tier 2 iterative RDO (attach with_primary)",
            )));
        }
        let config = request.config;
        if request.patch.is_some()
            && !config.enable_patch_cdef_rdo()
            && !config.enable_patch_lr_rdo()
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PsyRdoRequest::with_patch_metric requires at least one of enable_patch_cdef_rdo or enable_patch_lr_rdo",
            )));
        }
        let input = self.validate_psy_input(view, config)?;
        let base_stop = self.packed_stop(request.stop);
        let combined_stop = DualStop {
            primary: &base_stop,
            secondary: request.pulse.map(|p| p as &dyn enough::Stop),
        };
        check_stop(&combined_stop)?;

        let combined_pulse_holder = request
            .pulse
            .map(|p| how_far::WithStop::borrowed(p, &base_stop));
        let fallback_pulse = how_far::StopOnly::borrowed(&combined_stop);
        let pulse: &dyn how_far::Pulse = match combined_pulse_holder.as_ref() {
            Some(cp) => cp,
            None => &fallback_pulse,
        };

        // Tier 1 only (zero extra encode pass, zero frame conversion).
        if request.primary.is_none() && request.patch.is_none() {
            return self.run_cues_only(
                view,
                &input,
                request.cues.expect("checked non-empty above"),
                config,
                &combined_stop,
            );
        }

        let base_opts = build_base_eval_opts(pulse, config);
        let patch_configured_fmt = config.patch_recon_format().unwrap_or(if runs_tier2 {
            PsyReconFormat::Auto
        } else {
            config.recon_format()
        });
        let patch_fmt = request.patch.map(|p| {
            resolve_recon_format(
                patch_configured_fmt,
                p.preferred_input_format(),
                self.bit_depth(),
                input.cicp,
                input.chroma_format,
            )
        });
        let primary_fmt = request.primary.map(|m| {
            resolve_recon_format(
                config.recon_format(),
                m.preferred_input_format(),
                self.bit_depth(),
                input.cicp,
                input.chroma_format,
            )
        });
        let veto_fmt = request.veto.map(|v| {
            resolve_recon_format(
                config.veto_recon_format().unwrap_or(PsyReconFormat::Auto),
                v.preferred_input_format(),
                self.bit_depth(),
                input.cicp,
                input.chroma_format,
            )
        });
        for fmt in [patch_fmt, primary_fmt, veto_fmt].into_iter().flatten() {
            validate_recon_format_for_cicp(fmt, input.cicp, input.chroma_format)?;
        }
        let patch_score_key = config
            .patch_score_key()
            .or_else(|| if runs_tier2 { None } else { config.score_key() });
        let veto_score_key = config.veto_score_key();

        let mut ref_cache: Option<(PsyReconFormat, ReconFrameBuf)> = None;
        let bit_depth = self.bit_depth();

        // Prepare Tier 3 patch reference first and fail fast if the metric's
        // active configuration does not support PatchSession (before spending
        // time on Tier 2 reference preparation or outer iterations).
        let mut prepared_patch = if let Some(p) = request.patch {
            let fmt = patch_fmt.expect("patch_fmt present");
            let ref_frame = get_or_fill_ref_buf(&mut ref_cache, fmt, &input, bit_depth, view)?
                .as_frame_view()?;
            let prep = prepare_reference(p, &ref_frame, base_opts).map_err(metric_error)?;
            if !prep.supports_patch_session() {
                return Err(metric_error(whereat::at(
                    zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::UnsupportedRequest)
                        .with_message(
                            "patch metric does not support PatchSession for its active configuration",
                        ),
                )));
            }
            Some(prep)
        } else {
            None
        };
        let mut prepared_primary = if let Some(m) = request.primary {
            let fmt = primary_fmt.expect("primary_fmt present");
            let ref_frame = get_or_fill_ref_buf(&mut ref_cache, fmt, &input, bit_depth, view)?
                .as_frame_view()?;
            Some(prepare_reference(m, &ref_frame, base_opts).map_err(metric_error)?)
        } else {
            None
        };
        let mut prepared_veto = if let Some(v) = request.veto {
            let fmt = veto_fmt.expect("veto_fmt present");
            let ref_frame = get_or_fill_ref_buf(&mut ref_cache, fmt, &input, bit_depth, view)?
                .as_frame_view()?;
            Some(prepare_reference(v, &ref_frame, base_opts).map_err(metric_error)?)
        } else {
            None
        };
        drop(ref_cache);

        let mut primary_cand_buf =
            primary_fmt.map(|fmt| make_recon_buf(fmt, &input, self.bit_depth()));
        let mut veto_cand_buf = match (primary_fmt, veto_fmt) {
            (Some(pf), Some(vf)) if pf != vf => Some(make_recon_buf(vf, &input, self.bit_depth())),
            _ => None,
        };

        let has_patch = prepared_patch.is_some();
        let mut outcome = if let Some(primary_ref) = prepared_primary.as_mut() {
            self.execute_outer_iterations(
                view,
                &input,
                primary_ref,
                prepared_veto.as_mut(),
                request.cues,
                config,
                &combined_stop,
                pulse,
                primary_cand_buf.as_mut().expect("primary cand_buf"),
                veto_cand_buf.as_mut(),
                veto_score_key,
                !has_patch,
            )?
        } else {
            self.init_tier1_only_outcome(&input, request.cues, config)?
        };

        // Final normative encode (with optional Tier 3 PatchPostFilterRefiner).
        let bitstream = if let Some(cached) = outcome.best_bitstream.take() {
            cached
        } else {
            let mut fallback_patch_cand_buf: Option<ReconFrameBuf> = None;
            let mut final_pass = self.encode_final_pass(
                view,
                &input,
                &outcome,
                prepared_patch.as_ref(),
                patch_fmt,
                patch_score_key,
                config,
                &combined_stop,
                pulse,
                primary_cand_buf.as_mut(),
                veto_cand_buf.as_mut(),
                &mut fallback_patch_cand_buf,
            )?;
            outcome.stats.cdef_blocks_changed = final_pass.cdef_blocks_changed;
            outcome.stats.lr_units_changed = final_pass.lr_units_changed;
            outcome.stats.cdef_baseline_loss = final_pass.cdef_baseline_loss;
            outcome.stats.cdef_final_loss = final_pass.cdef_final_loss;
            outcome.stats.lr_baseline_loss = final_pass.lr_baseline_loss;
            outcome.stats.lr_final_loss = final_pass.lr_final_loss;

            if let Some(primary_ref) = prepared_primary.as_mut() {
                let tier3_changed =
                    final_pass.cdef_blocks_changed > 0 || final_pass.lr_units_changed > 0;
                if outcome.needs_final_rescore || tier3_changed {
                    let score_opts = build_base_eval_opts(pulse, config);
                    let mut tier3_veto_rejected = false;
                    if let Some(pv) = prepared_veto.as_mut() {
                        let veto_frame = match veto_cand_buf.as_ref() {
                            Some(vb) => vb.as_frame_view()?,
                            None => primary_cand_buf
                                .as_ref()
                                .expect("primary cand_buf")
                                .as_frame_view()?,
                        };
                        let v_loss = eval_scalar_loss(pv, &veto_frame, score_opts, veto_score_key)?;
                        let veto_ok = match outcome.stats.veto_baseline_loss {
                            Some(vbase) if tier3_changed => {
                                v_loss <= vbase * (1.0 + config.veto_tolerance()) + 1e-12
                            }
                            _ => true,
                        };
                        if !veto_ok {
                            outcome.stats.veto_rejections += 1;
                            tier3_veto_rejected = true;
                        } else {
                            outcome.stats.veto_final_loss = Some(v_loss);
                        }
                    }

                    if tier3_veto_rejected {
                        // Re-encode the final pass without Tier 3 post-filter changes so Tier 3
                        // does not worsen the veto metric beyond the allowed tolerance.
                        let mut rescore_outcome = OuterLoopOutcome {
                            best_plan: outcome.best_plan.clone(),
                            apply_best_override: outcome.apply_best_override,
                            best_bitstream: None,
                            stats: outcome.stats.clone(),
                            needs_final_rescore: true,
                        };
                        let mut unused_fb = None;
                        final_pass = self.encode_final_pass::<P::Prepared>(
                            view,
                            &input,
                            &rescore_outcome,
                            None,
                            None,
                            None,
                            config,
                            &combined_stop,
                            pulse,
                            primary_cand_buf.as_mut(),
                            veto_cand_buf.as_mut(),
                            &mut unused_fb,
                        )?;
                        rescore_outcome.best_bitstream = None;
                        outcome.stats.cdef_blocks_changed = 0;
                        outcome.stats.lr_units_changed = 0;
                        outcome.stats.cdef_baseline_loss = None;
                        outcome.stats.cdef_final_loss = None;
                        outcome.stats.lr_baseline_loss = None;
                        outcome.stats.lr_final_loss = None;
                        let cb = primary_cand_buf.as_ref().expect("primary cand_buf");
                        let cand_frame = cb.as_frame_view()?;
                        outcome.stats.final_loss = eval_scalar_loss(
                            primary_ref,
                            &cand_frame,
                            score_opts,
                            config.score_key(),
                        )?;
                        if let Some(pv) = prepared_veto.as_mut() {
                            let veto_frame = match veto_cand_buf.as_ref() {
                                Some(vb) => vb.as_frame_view()?,
                                None => cand_frame,
                            };
                            outcome.stats.veto_final_loss = Some(eval_scalar_loss(
                                pv,
                                &veto_frame,
                                score_opts,
                                veto_score_key,
                            )?);
                        }
                    } else {
                        let cb = primary_cand_buf.as_ref().expect("primary cand_buf");
                        let cand_frame = cb.as_frame_view()?;
                        outcome.stats.final_loss = eval_scalar_loss(
                            primary_ref,
                            &cand_frame,
                            score_opts,
                            config.score_key(),
                        )?;
                    }
                }
            } else {
                let final_loss = if let Some(fl) = final_pass.refiner_final_loss {
                    fl
                } else if let (Some(patch_ref), Some(fb)) =
                    (prepared_patch.as_mut(), fallback_patch_cand_buf.as_ref())
                {
                    let cand_frame = fb.as_frame_view()?;
                    let score_opts = build_base_eval_opts(pulse, config);
                    eval_scalar_loss(patch_ref, &cand_frame, score_opts, patch_score_key)?
                } else {
                    f64::NAN
                };
                outcome.stats.final_loss = final_loss;
                outcome.stats.baseline_loss =
                    if final_pass.cdef_blocks_changed == 0 && final_pass.lr_units_changed == 0 {
                        // Output bitstream is bit-identical to the plain encode.
                        final_loss
                    } else if let (Some(cb), Some(cf), Some(lb), Some(lf)) = (
                        final_pass.cdef_baseline_loss,
                        final_pass.cdef_final_loss,
                        final_pass.lr_baseline_loss,
                        final_pass.lr_final_loss,
                    ) {
                        // Estimated pre-Tier-3 baseline combining both stages' deltas.
                        final_loss + (cb - cf) + (lb - lf)
                    } else if let Some(lb) = final_pass.lr_baseline_loss {
                        lb
                    } else if let (Some(cb), Some(cf)) =
                        (final_pass.cdef_baseline_loss, final_pass.cdef_final_loss)
                    {
                        // Exact when the frame has no LR (`final_loss == cf`); estimated
                        // baseline when patch LR is disabled on a frame that still runs LR.
                        final_loss + (cb - cf)
                    } else {
                        final_loss
                    };
            }
            final_pass.bitstream
        };

        let encoded =
            EncodedAvif::from_parts(bitstream, input.width, input.height, self.bit_depth());
        Ok(EncodedAvifWithPsy {
            encoded,
            stats: outcome.stats,
        })
    }

    /// **Tier 1 (zero extra pass)** convenience helper: encode a still image
    /// using visual-importance cues ([`CueEvaluation`]).
    ///
    /// For cancellation, progress, or multi-tier composition use
    /// [`Self::encode_planar_with_psy_request`].
    pub fn encode_planar_with_cues<C: CueEvaluation>(
        &self,
        view: &PlanarView<'_>,
        cues: &C,
        config: &PsyRdoConfig,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        let req = PsyRdoRequest::new(config).with_cues(cues);
        self.encode_planar_with_psy_request(view, req)
            .map(EncodedAvifWithPsy::into_encoded)
    }

    /// **Tier 2 (iterative perceptual RDO)** convenience helper against any
    /// [`zenpsy_api::PrepareReference`] metric.
    ///
    /// When `config.iterations() > 1` (the default is 3), the primary metric
    /// must emit a spatial error map; map-less metrics fail with
    /// [`zenpsy_api::ErrorKind::NoMap`]. For map-less Tier 3 post-filter RDO
    /// use [`Self::encode_planar_with_patch_rdo`]. For veto metrics, cues,
    /// Tier 3 composition, or cancellation/progress use
    /// [`Self::encode_planar_with_psy_request`].
    pub fn encode_planar_with_psy<M: PrepareReference>(
        &self,
        view: &PlanarView<'_>,
        metric: &M,
        config: &PsyRdoConfig,
    ) -> Result<EncodedAvifWithPsy, At<EncodeError>> {
        let req = PsyRdoRequest::new(config).with_primary(metric);
        self.encode_planar_with_psy_request(view, req)
    }

    /// **Tier 3 (post-filter incremental patch RDO)** convenience helper:
    /// runs a single encode pass refining per-64x64 CDEF strengths and per-RU
    /// loop restoration decisions via [`PreparePatchSession`] without running
    /// Tier 2 outer iterations or requiring a spatial error map.
    ///
    /// To compose Tier 2 iterative RDO and Tier 3 patch RDO (with the same or
    /// different metrics), cues, veto, or cancellation/progress, use
    /// [`Self::encode_planar_with_psy_request`].
    pub fn encode_planar_with_patch_rdo<M>(
        &self,
        view: &PlanarView<'_>,
        metric: &M,
        config: &PsyRdoConfig,
    ) -> Result<EncodedAvifWithPsy, At<EncodeError>>
    where
        M: PrepareReference,
        M::Prepared: PreparePatchSession,
    {
        let req = PsyRdoRequest::new(config).with_patch_metric(metric);
        self.encode_planar_with_psy_request(view, req)
    }
}

// ============================================================================
// Internal types, placeholder trait impls & validation
// ============================================================================

struct ValidatedPsyInput {
    width: u32,
    height: u32,
    chroma_format: ChromaFormat,
    chroma_siting: ChromaSiting,
    chroma_sample_position: u8,
    cicp: Cicp,
    base_qindex: u8,
    is_rgb_identity: bool,
}

#[derive(Clone)]
struct SpatialPlan {
    base_qindex: u8,
    delta_q_res: u8,
    sb_qindex: Vec<u8>,
    rdmult_factors: Vec<f64>,
}

struct OuterLoopOutcome {
    best_plan: SpatialPlan,
    apply_best_override: bool,
    best_bitstream: Option<Vec<u8>>,
    stats: PsyRdoStats,
    needs_final_rescore: bool,
}

struct ProbeEvalResult {
    loss: f64,
    score_scale: ScoreScale,
    resolved_exponent: f64,
    has_map: bool,
}

struct FinalPassOutput {
    bitstream: Vec<u8>,
    cdef_blocks_changed: usize,
    lr_units_changed: usize,
    cdef_baseline_loss: Option<f64>,
    cdef_final_loss: Option<f64>,
    lr_baseline_loss: Option<f64>,
    lr_final_loss: Option<f64>,
    refiner_final_loss: Option<f64>,
}

struct DualStop<'a> {
    primary: &'a dyn enough::Stop,
    secondary: Option<&'a dyn enough::Stop>,
}

impl enough::Stop for DualStop<'_> {
    fn check(&self) -> Result<(), enough::StopReason> {
        self.primary.check()?;
        if let Some(s) = self.secondary {
            s.check()?;
        }
        Ok(())
    }

    fn may_stop(&self) -> bool {
        self.primary.may_stop() || self.secondary.is_some_and(enough::Stop::may_stop)
    }
}

fn check_stop(stop: &dyn enough::Stop) -> Result<(), At<EncodeError>> {
    stop.check()
        .map_err(|reason| whereat::at!(EncodeError::Cancelled(reason)))
}

fn validate_recon_format_for_cicp(
    fmt: PsyReconFormat,
    cicp: Cicp,
    chroma_format: ChromaFormat,
) -> Result<(), At<EncodeError>> {
    if fmt == PsyReconFormat::NativePlanar {
        return Ok(());
    }
    match cicp.transfer_characteristics {
        1 | 2 | 4 | 5 | 6 | 8 | 13 | 14 | 15 => {}
        16 if fmt == PsyReconFormat::SrgbU8Packed => {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "PQ (CICP transfer 16) cannot be converted to SrgbU8Packed without tone mapping; use LinearRgbF32Planar, LinearRgbF32Packed, NativePlanar, or Auto",
            )));
        }
        16 => {}
        18 => {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "HLG (CICP transfer 18) requires display OOTF rendering and cannot be converted to linear/sRGB RGB; use PsyReconFormat::NativePlanar",
            )));
        }
        _ => {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "unsupported CICP transfer_characteristics for RGB recon conversion; use PsyReconFormat::NativePlanar",
            )));
        }
    }
    if chroma_format != ChromaFormat::Yuv400
        && !matches!(cicp.matrix_coefficients, 0 | 1 | 2 | 5 | 6 | 7 | 9)
    {
        return Err(whereat::at!(EncodeError::UnsupportedConfig(
            "unsupported CICP matrix_coefficients for RGB recon conversion; use PsyReconFormat::NativePlanar",
        )));
    }
    Ok(())
}

fn resolve_recon_format(
    configured: PsyReconFormat,
    pref: InputFormatPreference,
    bit_depth: u8,
    cicp: Cicp,
    chroma_format: ChromaFormat,
) -> PsyReconFormat {
    if configured != PsyReconFormat::Auto {
        return configured;
    }
    let is_sdr_bt709_8bit_color = bit_depth <= 8
        && chroma_format != ChromaFormat::Yuv400
        && cicp.color_primaries == 1
        && !matches!(cicp.transfer_characteristics, 16 | 18);
    if !is_sdr_bt709_8bit_color {
        return match pref {
            InputFormatPreference::LinearRgbF32Packed => PsyReconFormat::LinearRgbF32Packed,
            // Ignore SrgbU8Packed for >8-bit, HDR, wide-gamut, unknown primaries, and monochrome.
            _ => PsyReconFormat::LinearRgbF32Planar,
        };
    }
    match pref {
        InputFormatPreference::SrgbU8Packed => PsyReconFormat::SrgbU8Packed,
        InputFormatPreference::LinearRgbF32Packed => PsyReconFormat::LinearRgbF32Packed,
        // LinearRgbF32Planar, Unspecified, or future variants.
        _ => PsyReconFormat::LinearRgbF32Planar,
    }
}

fn get_or_fill_ref_buf<'b>(
    cache: &'b mut Option<(PsyReconFormat, ReconFrameBuf)>,
    fmt: PsyReconFormat,
    input: &ValidatedPsyInput,
    bit_depth: u8,
    view: &PlanarView<'_>,
) -> Result<&'b ReconFrameBuf, At<EncodeError>> {
    if cache.as_ref().is_none_or(|(f, _)| *f != fmt) {
        let mut buf = make_recon_buf(fmt, input, bit_depth);
        buf.fill_from_planar_view(view)?;
        *cache = Some((fmt, buf));
    }
    Ok(&cache.as_ref().expect("initialized above").1)
}

fn make_recon_buf(
    recon_format: PsyReconFormat,
    input: &ValidatedPsyInput,
    bit_depth: u8,
) -> ReconFrameBuf {
    ReconFrameBuf::new(
        recon_format,
        input.width,
        input.height,
        input.chroma_format,
        input.chroma_siting,
        bit_depth,
        input.cicp,
        input.is_rgb_identity,
    )
}

#[doc(hidden)]
pub struct NoEval(());
impl zenpsy_api::Evaluation for NoEval {
    fn scores(&self) -> impl Iterator<Item = zenpsy_api::Score<'_>> {
        core::iter::empty()
    }
}

impl zenpsy_api::Metric for NoMetric {
    type Output = NoEval;
    fn id(&self) -> zenpsy_api::MetricId {
        unreachable!("NoMetric is a marker for an absent metric slot")
    }
    fn evaluate(
        &mut self,
        _: &FrameView<'_>,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        unreachable!("NoMetric is a marker for an absent metric slot")
    }
}

impl WarmReference for NoMetric {
    type Output = NoEval;
    fn evaluate(&mut self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<Self::Output> {
        unreachable!("NoMetric is a marker for an absent metric slot")
    }
}

impl PrepareReference for NoMetric {
    type Prepared = NoMetric;
    fn warm_reference(&self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<Self::Prepared> {
        unreachable!("NoMetric is a marker for an absent metric slot")
    }
}

impl CueEvaluation for NoCues {
    fn cues(&self) -> impl Iterator<Item = CueView<'_>> {
        core::iter::empty()
    }
}

impl zenpsy_api::Metric for NoPatch {
    type Output = NoEval;
    fn id(&self) -> zenpsy_api::MetricId {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
    fn evaluate(
        &mut self,
        _: &FrameView<'_>,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
}

impl WarmReference for NoPatch {
    type Output = NoEval;
    fn evaluate(&mut self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<Self::Output> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
}

impl PrepareReference for NoPatch {
    type Prepared = NoPatch;
    fn warm_reference(&self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<Self::Prepared> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
}

impl PatchSession for NoPatch {
    type Output = NoEval;
    fn with_current(
        &self,
        _: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
    ) -> MetricResult<()> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
    fn reset_candidate(
        &mut self,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
    fn probe_patch(
        &mut self,
        _: zenpixels::PixelRect,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
    fn apply_patch(
        &mut self,
        _: zenpixels::PixelRect,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
}

impl PreparePatchSession for NoPatch {
    type Session<'a> = NoPatch;
    fn warm_patch_session<'a>(
        &'a self,
        _: &FrameView<'_>,
        _: EvalOpts<'_>,
    ) -> MetricResult<Self::Session<'a>> {
        unreachable!("NoPatch is a marker for an absent patch-metric slot")
    }
}

impl AvifEncoder {
    fn validate_psy_input(
        &self,
        view: &PlanarView<'_>,
        config: &PsyRdoConfig,
    ) -> Result<ValidatedPsyInput, At<EncodeError>> {
        if matches!(self.policy_setting(), Some(EncodingPolicy::SvtParity(_))) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "SvtParity forbids zenpsy perceptual RDO; select EncodingPolicy::Zen or leave policy unset",
            )));
        }
        if self.resolved_qp() == 0 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "zenpsy perceptual RDO requires lossy encoding (QP > 0)",
            )));
        }
        config.validate()?;

        let planes = view.planes();
        if planes.iter().any(|p| p.format().role() == PlaneRole::Alpha) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encode_planar_with_psy emits one raw AV1 bitstream and cannot carry PlaneRole::Alpha",
            )));
        }
        let (input_format, chroma_format, is_rgb_identity) = match planes.len() {
            1 if view.plane_by_role(PlaneRole::Y).is_some() => {
                (StillInputFormat::Monochrome, ChromaFormat::Yuv400, false)
            }
            3 if view.plane_by_role(PlaneRole::Y).is_some()
                && view.plane_by_role(PlaneRole::Cb).is_some()
                && view.plane_by_role(PlaneRole::Cr).is_some() =>
            {
                let cb = view.plane_by_role(PlaneRole::Cb).unwrap();
                match cb.format().subsampling_divisors() {
                    (2, 2) => (StillInputFormat::Yuv420, ChromaFormat::Yuv420, false),
                    (1, 1) => (StillInputFormat::Yuv444, ChromaFormat::Yuv444, false),
                    _ => {
                        return Err(whereat::at!(EncodeError::UnsupportedConfig(
                            "AvifEncoder::encode_planar supports 4:2:0 or 4:4:4 chroma subsampling only",
                        )));
                    }
                }
            }
            3 if view.plane_by_role(PlaneRole::R).is_some()
                && view.plane_by_role(PlaneRole::G).is_some()
                && view.plane_by_role(PlaneRole::B).is_some() =>
            {
                (StillInputFormat::Yuv444, ChromaFormat::Yuv444, true)
            }
            _ => {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "PlanarView must contain [Y], [Y, Cb, Cr], or [R, G, B]",
                )));
            }
        };

        let width = view.width();
        let height = view.height();
        let cicp = self.effective_cicp_for_planar(view);
        self.validate_still_input(width, height, input_format, cicp)?;
        if let Some(probe) = config.probe_preset() {
            self.clone().with_speed(probe).validate_still_input(
                width,
                height,
                input_format,
                cicp,
            )?;
        }
        svtav1_encoder::pipeline::validate_planar_view(view, width, height, self.bit_depth())
            .map_err(Self::from_pipeline_error)?;
        let chroma_siting = view.chroma_siting();
        let chroma_sample_position = if chroma_format == ChromaFormat::Yuv420 {
            svtav1_encoder::pipeline::av1_chroma_sample_position(chroma_siting)
                .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?
        } else {
            0
        };
        let base_qindex = svtav1_encoder::rate_control::qp_to_qindex(self.resolved_qp());

        Ok(ValidatedPsyInput {
            width,
            height,
            chroma_format,
            chroma_siting,
            chroma_sample_position,
            cicp,
            base_qindex,
            is_rgb_identity,
        })
    }

    fn build_psy_pipeline<'stop>(
        &self,
        input: &ValidatedPsyInput,
        stop: &'stop dyn enough::Stop,
        preset_override: Option<NativePreset>,
    ) -> EncodePipeline<'stop> {
        let enc_for_build;
        let builder = if let Some(preset) = preset_override {
            enc_for_build = self.clone().with_speed(preset);
            &enc_for_build
        } else {
            self
        };
        builder
            .build_pipeline(input.width, input.height)
            .with_borrowed_stop(stop)
            .with_chroma_sample_position(input.chroma_sample_position)
            .with_cicp(input.cicp)
            .with_chroma_format(match input.chroma_format {
                ChromaFormat::Yuv400 => None,
                fmt => Some(fmt),
            })
    }

    fn run_cues_only<C: CueEvaluation>(
        &self,
        view: &PlanarView<'_>,
        input: &ValidatedPsyInput,
        cues: &C,
        config: &PsyRdoConfig,
        stop: &dyn enough::Stop,
    ) -> Result<EncodedAvifWithPsy, At<EncodeError>> {
        let (sb_plan, rdmult_override) = build_cue_overrides(
            cues,
            input.width,
            input.height,
            input.base_qindex,
            self.bit_depth(),
            config,
        )?;
        let (qmin, qmax) = sb_plan
            .as_ref()
            .map(|p| {
                let mn = p.sb_qindex.iter().copied().min().unwrap_or(p.base_qindex);
                let mx = p.sb_qindex.iter().copied().max().unwrap_or(p.base_qindex);
                (mn, mx)
            })
            .unwrap_or((input.base_qindex, input.base_qindex));

        let mut pipeline = self.build_psy_pipeline(input, stop, None);
        if let Some(plan) = sb_plan {
            pipeline.set_sb_qindex_override(Some(plan));
        }
        if let Some(rd) = rdmult_override {
            pipeline.set_rdmult_factors_override(Some(rd));
        }
        let data = pipeline
            .try_encode_planar(view)
            .map_err(Self::from_pipeline_error)?;
        let encoded = EncodedAvif::from_parts(data, input.width, input.height, self.bit_depth());
        Ok(EncodedAvifWithPsy {
            encoded,
            stats: PsyRdoStats::empty(input.base_qindex, qmin, qmax),
        })
    }

    fn init_spatial_plan<C: CueEvaluation>(
        &self,
        input: &ValidatedPsyInput,
        cues: Option<&C>,
        config: &PsyRdoConfig,
    ) -> Result<SpatialPlan, At<EncodeError>> {
        let aligned_w = (input.width as usize).next_multiple_of(8);
        let aligned_h = (input.height as usize).next_multiple_of(8);
        let sb_cols = aligned_w.div_ceil(64);
        let sb_rows = aligned_h.div_ceil(64);
        let b16_cols = aligned_w.div_ceil(16);
        let b16_rows = aligned_h.div_ceil(16);

        let mut plan = SpatialPlan {
            base_qindex: input.base_qindex,
            delta_q_res: config.delta_q_res(),
            sb_qindex: vec![input.base_qindex; sb_cols * sb_rows],
            rdmult_factors: vec![1.0; b16_cols * b16_rows],
        };
        if let Some(c) = cues {
            let (sb_init, rd_init) = build_cue_overrides(
                c,
                input.width,
                input.height,
                input.base_qindex,
                self.bit_depth(),
                config,
            )?;
            if let Some(sb) = sb_init {
                plan.base_qindex = sb.base_qindex;
                plan.delta_q_res = sb.delta_q_res;
                plan.sb_qindex = sb.sb_qindex;
            }
            if let Some(rd) = rd_init {
                plan.rdmult_factors = rd.factors;
            }
        }
        Ok(plan)
    }

    fn init_tier1_only_outcome<C: CueEvaluation>(
        &self,
        input: &ValidatedPsyInput,
        cues: Option<&C>,
        config: &PsyRdoConfig,
    ) -> Result<OuterLoopOutcome, At<EncodeError>> {
        let best_plan = self.init_spatial_plan(input, cues, config)?;
        let qmin = best_plan
            .sb_qindex
            .iter()
            .copied()
            .min()
            .unwrap_or(best_plan.base_qindex);
        let qmax = best_plan
            .sb_qindex
            .iter()
            .copied()
            .max()
            .unwrap_or(best_plan.base_qindex);
        Ok(OuterLoopOutcome {
            best_plan,
            apply_best_override: cues.is_some(),
            best_bitstream: None,
            stats: PsyRdoStats::empty(input.base_qindex, qmin, qmax),
            needs_final_rescore: true,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_final_pass<P: PreparePatchSession>(
        &self,
        view: &PlanarView<'_>,
        input: &ValidatedPsyInput,
        outcome: &OuterLoopOutcome,
        prepared_patch: Option<&PreparedReference<P>>,
        patch_fmt: Option<PsyReconFormat>,
        patch_score_key: Option<&str>,
        config: &PsyRdoConfig,
        combined_stop: &dyn enough::Stop,
        pulse: &dyn how_far::Pulse,
        primary_cand_buf: Option<&mut ReconFrameBuf>,
        veto_cand_buf: Option<&mut ReconFrameBuf>,
        fallback_patch_cand_buf: &mut Option<ReconFrameBuf>,
    ) -> Result<FinalPassOutput, At<EncodeError>> {
        if let Some(patch_ref) = prepared_patch {
            let pfmt = patch_fmt.expect("patch_fmt present");
            let has_final_loss = Cell::new(false);
            let odd_420 = input.chroma_format == ChromaFormat::Yuv420
                && (input.width | input.height) & 1 == 1;
            let changed_any = Cell::new(false);
            let mut refiner = PatchPostFilterRefiner::new(
                patch_ref,
                view,
                input,
                self.bit_depth(),
                config,
                pfmt,
                patch_score_key,
                pulse,
                &has_final_loss,
                &changed_any,
            );
            let encode_res = {
                let mut pipeline = self.build_psy_pipeline(input, combined_stop, None);
                if outcome.apply_best_override {
                    apply_spatial_plan_mut(&mut pipeline, &outcome.best_plan, input, config);
                }
                pipeline.set_recon_output(true);
                match pipeline.try_encode_planar_with_filter_rdo(view, &mut refiner) {
                    Ok(d) => {
                        if let Some(cb) = primary_cand_buf {
                            if outcome.needs_final_rescore || changed_any.get() {
                                fill_buf_from_pipeline_recon(
                                    &pipeline,
                                    input,
                                    self.bit_depth(),
                                    cb,
                                )?;
                                if let Some(vb) = veto_cand_buf {
                                    fill_buf_from_pipeline_recon(
                                        &pipeline,
                                        input,
                                        self.bit_depth(),
                                        vb,
                                    )?;
                                }
                            }
                        } else if !has_final_loss.get() || odd_420 {
                            let mut fb = make_recon_buf(pfmt, input, self.bit_depth());
                            fill_buf_from_pipeline_recon(
                                &pipeline,
                                input,
                                self.bit_depth(),
                                &mut fb,
                            )?;
                            *fallback_patch_cand_buf = Some(fb);
                        }
                        Ok(d)
                    }
                    Err(e) => Err(e),
                }
            };
            let stashed_err = refiner.metric_err.take();
            let stashed_encode_err = refiner.encode_err.take();
            let cdef_blocks_changed = refiner.cdef_blocks_changed;
            let lr_units_changed = refiner.lr_units_changed;
            let cdef_baseline_loss = refiner.cdef_baseline_loss;
            let cdef_final_loss = refiner.cdef_final_loss;
            let lr_baseline_loss = refiner.lr_baseline_loss;
            let lr_final_loss = refiner.lr_final_loss;
            let refiner_final_loss = if odd_420 { None } else { refiner.final_loss };
            let bitstream = match encode_res {
                Ok(d) => d,
                Err(_) if stashed_err.is_some() => {
                    return Err(metric_error(stashed_err.unwrap()));
                }
                Err(_) if stashed_encode_err.is_some() => {
                    return Err(stashed_encode_err.unwrap());
                }
                Err(e) => return Err(Self::from_pipeline_error(e)),
            };
            Ok(FinalPassOutput {
                bitstream,
                cdef_blocks_changed,
                lr_units_changed,
                cdef_baseline_loss,
                cdef_final_loss,
                lr_baseline_loss,
                lr_final_loss,
                refiner_final_loss,
            })
        } else {
            let want_recon = outcome.needs_final_rescore && primary_cand_buf.is_some();
            let mut pipeline = self.build_psy_pipeline(input, combined_stop, None);
            if outcome.apply_best_override {
                apply_spatial_plan_mut(&mut pipeline, &outcome.best_plan, input, config);
            }
            if want_recon {
                pipeline.set_recon_output(true);
            }
            let bitstream = pipeline
                .try_encode_planar(view)
                .map_err(Self::from_pipeline_error)?;
            if want_recon {
                if let Some(cb) = primary_cand_buf {
                    fill_buf_from_pipeline_recon(&pipeline, input, self.bit_depth(), cb)?;
                }
                if let Some(vb) = veto_cand_buf {
                    fill_buf_from_pipeline_recon(&pipeline, input, self.bit_depth(), vb)?;
                }
            }
            Ok(FinalPassOutput {
                bitstream,
                cdef_blocks_changed: 0,
                lr_units_changed: 0,
                cdef_baseline_loss: None,
                cdef_final_loss: None,
                lr_baseline_loss: None,
                lr_final_loss: None,
                refiner_final_loss: None,
            })
        }
    }

    // ========================================================================
    // Tier 2 iterative outer loop (reusable probe pipeline + single-pass map)
    // ========================================================================

    #[allow(clippy::too_many_arguments)]
    fn execute_outer_iterations<P, VP, C>(
        &self,
        view: &PlanarView<'_>,
        input: &ValidatedPsyInput,
        prepared: &mut PreparedReference<P>,
        mut prepared_veto: Option<&mut PreparedReference<VP>>,
        cues: Option<&C>,
        config: &PsyRdoConfig,
        combined_stop: &dyn enough::Stop,
        pulse: &dyn how_far::Pulse,
        cand_buf: &mut ReconFrameBuf,
        mut veto_cand_buf: Option<&mut ReconFrameBuf>,
        veto_score_key: Option<&str>,
        allow_reuse_probe_obu: bool,
    ) -> Result<OuterLoopOutcome, At<EncodeError>>
    where
        P: WarmReference,
        VP: WarmReference,
        C: CueEvaluation,
    {
        let aligned_w = (input.width as usize).next_multiple_of(8);
        let aligned_h = (input.height as usize).next_multiple_of(8);
        let sb_cols = aligned_w.div_ceil(64);
        let sb_rows = aligned_h.div_ceil(64);
        let b16_cols = aligned_w.div_ceil(16);
        let b16_rows = aligned_h.div_ceil(16);

        let mut cur_plan = self.init_spatial_plan(input, cues, config)?;
        let measure_probe_bytes = config.rate_weight() > 0.0 && config.target_loss().is_none();
        let can_reuse_probe_obu =
            allow_reuse_probe_obu && measure_probe_bytes && config.probe_preset().is_none();
        let mut init_sb_qindex = cur_plan.sb_qindex.clone();
        let mut init_base_qindex = cur_plan.base_qindex;

        // Reuse ONE probe EncodePipeline across iterations via `reset_still_probe`,
        // preserving its PA/ME scratch allocations instead of rebuilding every pass.
        let mut probe_pipeline =
            self.build_psy_pipeline(input, combined_stop, config.probe_preset());
        if measure_probe_bytes {
            probe_pipeline.set_recon_output(true);
        } else {
            probe_pipeline.set_recon_only_probe(true);
        }

        let mut best_plan = cur_plan.clone();
        let mut apply_best_override = cues.is_some();
        let mut best_bitstream: Option<Vec<u8>> = None;
        let mut baseline_loss = 0.0f64;
        let mut baseline_bytes = 0usize;
        let mut best_loss = f64::INFINITY;
        let mut best_objective = f64::INFINITY;
        let mut veto_baseline_loss: Option<f64> = None;
        let mut best_veto_loss: Option<f64> = None;
        let mut veto_rejections = 0usize;
        let mut step_scale = 1.0f64;
        let mut iterations_run = 0usize;
        let mut early_stopped = false;

        let map_opts = build_map_eval_opts(pulse, config);
        let score_opts = build_base_eval_opts(pulse, config);
        let primary_cue: Option<CueView<'_>> = cues.and_then(|c| c.cues().next());
        let cue_regions = cues.map_or(&[][..], CueEvaluation::regions);

        let mut sb_densities = vec![0.0f64; sb_cols * sb_rows];
        let mut b16_densities = vec![0.0f64; b16_cols * b16_rows];
        let mut sb_mse = vec![0.0f64; sb_cols * sb_rows];
        let mut b16_mse = vec![0.0f64; b16_cols * b16_rows];
        let mut best_sb_densities = vec![0.0f64; sb_cols * sb_rows];
        let mut best_b16_densities = vec![0.0f64; b16_cols * b16_rows];
        let mut best_sb_mse = vec![0.0f64; sb_cols * sb_rows];
        let mut best_b16_mse = vec![0.0f64; b16_cols * b16_rows];
        let mut best_exponent = 0.5f64;
        let mut best_iter_loss = 0.0f64;
        let mut rate_qstep_bias = 0.0f64;
        let mut rate_lambda_bias = 0.0f64;
        let mut prev_rate_point: Option<(f64, f64)> = None;
        let mut prev_rd_point: Option<(f64, f64)> = None;
        let mut observed_beta: Option<f64> = None;

        let tune_rdmult = compute_tune_rdmult_if_active(
            view,
            input,
            self.bit_depth(),
            self.tune(),
            config.multiply_tune_rdmult(),
        );

        for iter in 0..config.iterations() {
            check_stop(combined_stop)?;

            if iter > 0 {
                probe_pipeline.reset_still_probe();
            }
            if iter > 0 || cues.is_some() {
                apply_spatial_plan_mut(&mut probe_pipeline, &cur_plan, input, config);
            } else {
                probe_pipeline.set_sb_qindex_override(None);
                probe_pipeline.set_rdmult_factors_override(None);
            }

            let probe_obu = probe_pipeline
                .try_encode_planar(view)
                .map_err(Self::from_pipeline_error)?;
            let iter_bytes = probe_obu.len();

            // On iter 0 without a cue override, seed cur_plan from the encoder's
            // actual SB qindex plan (e.g. SvtTune::Iq variance boost) so later
            // iterations refine it instead of wiping it back to flat QP.
            if iter == 0
                && cues.is_none()
                && let Some(actual) = probe_pipeline.last_sb_qindex_plan.as_ref()
                && actual.sb_qindex.len() == sb_cols * sb_rows
            {
                cur_plan.base_qindex = actual.base_qindex;
                cur_plan.delta_q_res = actual.delta_q_res;
                cur_plan.sb_qindex = actual.sb_qindex.clone();
                init_base_qindex = actual.base_qindex;
                init_sb_qindex = actual.sb_qindex.clone();
            }

            compute_b16_and_sb_mse(
                view,
                &probe_pipeline,
                input,
                self.bit_depth(),
                b16_cols,
                b16_rows,
                sb_cols,
                sb_rows,
                &mut b16_mse,
                &mut sb_mse,
            );

            fill_buf_from_pipeline_recon(&probe_pipeline, input, self.bit_depth(), cand_buf)?;
            let cand_frame = cand_buf.as_frame_view()?;

            let eval_res = eval_probe_map(
                prepared,
                &cand_frame,
                map_opts,
                primary_cue.as_ref(),
                cue_regions,
                input,
                config,
                b16_cols,
                b16_rows,
                sb_cols,
                sb_rows,
                &mut b16_densities,
                &mut sb_densities,
            )?;

            let iter_veto_loss = if let Some(pv) = prepared_veto.as_deref_mut() {
                if let Some(vb) = veto_cand_buf.as_deref_mut() {
                    fill_buf_from_pipeline_recon(&probe_pipeline, input, self.bit_depth(), vb)?;
                    let veto_frame = vb.as_frame_view()?;
                    Some(eval_scalar_loss(
                        pv,
                        &veto_frame,
                        score_opts,
                        veto_score_key,
                    )?)
                } else {
                    Some(eval_scalar_loss(
                        pv,
                        &cand_frame,
                        score_opts,
                        veto_score_key,
                    )?)
                }
            } else {
                None
            };

            iterations_run += 1;
            let rate_ratio = if measure_probe_bytes && baseline_bytes > 0 && iter_bytes > 0 {
                (iter_bytes as f64) / (baseline_bytes as f64)
            } else {
                1.0
            };

            // Update local observed RD slope beta = -d(ln loss) / d(ln bytes)
            // from any two probe points with meaningful rate separation.
            if measure_probe_bytes && iter > 0 && eval_res.loss > 0.0 && baseline_loss > 0.0 {
                let ln_r = rate_ratio.ln();
                let ln_l = (eval_res.loss / baseline_loss).ln();
                if let Some((pr, pl)) = prev_rd_point {
                    let dr = ln_r - pr;
                    let dl = ln_l - pl;
                    if dr.abs() >= 0.03 && dr * dl < 0.0 {
                        let b = (-dl / dr).clamp(0.5, 8.0);
                        observed_beta = Some(observed_beta.map_or(b, |old| old.max(b)));
                    }
                }
                prev_rd_point = Some((ln_r, ln_l));
            }

            let iter_objective = compute_rd_objective(
                eval_res.loss,
                rate_ratio,
                eval_res.score_scale,
                measure_probe_bytes,
                config.rate_weight(),
                observed_beta,
            );

            let mut veto_rejected_this_iter = false;
            if iter == 0 {
                baseline_loss = eval_res.loss;
                baseline_bytes = iter_bytes;
                best_loss = eval_res.loss;
                best_objective = iter_objective;
                veto_baseline_loss = iter_veto_loss;
                best_veto_loss = iter_veto_loss;
                best_plan = cur_plan.clone();
                if can_reuse_probe_obu {
                    best_bitstream = Some(probe_obu);
                }
                best_sb_densities.copy_from_slice(&sb_densities);
                best_b16_densities.copy_from_slice(&b16_densities);
                best_sb_mse.copy_from_slice(&sb_mse);
                best_b16_mse.copy_from_slice(&b16_mse);
                best_exponent = eval_res.resolved_exponent;
                best_iter_loss = eval_res.loss;
                prev_rd_point = Some((0.0, 0.0));
            } else {
                let veto_ok = match (iter_veto_loss, veto_baseline_loss) {
                    (Some(vl), Some(vbase)) => {
                        vl <= vbase * (1.0 + config.veto_tolerance()) + 1e-12
                    }
                    _ => true,
                };
                if !veto_ok {
                    veto_rejections += 1;
                    veto_rejected_this_iter = true;
                    step_scale *= 0.5;
                    cur_plan = best_plan.clone();
                } else if iter_objective < best_objective {
                    best_objective = iter_objective;
                    best_loss = eval_res.loss;
                    best_veto_loss = iter_veto_loss;
                    best_plan = cur_plan.clone();
                    apply_best_override = true;
                    if can_reuse_probe_obu {
                        best_bitstream = Some(probe_obu);
                    }
                    best_sb_densities.copy_from_slice(&sb_densities);
                    best_b16_densities.copy_from_slice(&b16_densities);
                    best_sb_mse.copy_from_slice(&sb_mse);
                    best_b16_mse.copy_from_slice(&b16_mse);
                    best_exponent = eval_res.resolved_exponent;
                    best_iter_loss = eval_res.loss;
                }
            }

            if !eval_res.has_map && config.iterations() > 1 {
                return Err(metric_error(whereat::at(
                    zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::NoMap).with_message(
                        "Tier 2 iterative RDO requires a spatial error map from the primary metric",
                    ),
                )));
            }
            if iter + 1 >= config.iterations() || !eval_res.has_map || step_scale < 1e-3 {
                break;
            }

            // Update iso-bitrate qstep/lambda bias using secant / proportional
            // feedback from observed probe bytes so spatial redistribution
            // stays matched to baseline_bytes instead of drifting bitrate.
            if measure_probe_bytes && iter > 0 && rate_ratio.is_finite() && rate_ratio > 0.0 {
                let ln_rr = rate_ratio.clamp(0.5, 2.0).ln();
                if config.sb_q_strength() > 0.0 {
                    let slope = if let Some((pb, pln)) = prev_rate_point {
                        let db = rate_qstep_bias - pb;
                        let dr = ln_rr - pln;
                        if db.abs() >= 0.015 && dr.abs() >= 0.015 && db * dr < 0.0 {
                            (-db / dr).clamp(0.35, 1.50)
                        } else {
                            0.72
                        }
                    } else {
                        0.72
                    };
                    prev_rate_point = Some((rate_qstep_bias, ln_rr));
                    rate_qstep_bias = (rate_qstep_bias + slope * ln_rr).clamp(-0.35, 0.35);
                } else if config.lambda_strength() > 0.0 {
                    rate_lambda_bias = (rate_lambda_bias + 1.35 * ln_rr).clamp(-0.75, 0.75);
                }
            }

            let (step_sb, step_b16, step_sb_mse, step_b16_mse, step_exp, step_loss) =
                if veto_rejected_this_iter {
                    (
                        best_sb_densities.as_slice(),
                        best_b16_densities.as_slice(),
                        best_sb_mse.as_slice(),
                        best_b16_mse.as_slice(),
                        best_exponent,
                        best_iter_loss,
                    )
                } else {
                    (
                        sb_densities.as_slice(),
                        b16_densities.as_slice(),
                        sb_mse.as_slice(),
                        b16_mse.as_slice(),
                        eval_res.resolved_exponent,
                        eval_res.loss,
                    )
                };

            let next_plan = compute_next_spatial_plan(
                &cur_plan,
                &init_sb_qindex,
                step_sb,
                step_b16,
                step_sb_mse,
                step_b16_mse,
                tune_rdmult.as_deref(),
                b16_cols,
                sb_cols,
                init_base_qindex,
                rate_qstep_bias,
                rate_lambda_bias,
                self.bit_depth(),
                config,
                step_exp,
                step_loss,
                step_scale,
            );

            if !veto_rejected_this_iter
                && plans_converged(&cur_plan, &next_plan, config.fixed_point_eps())
            {
                early_stopped = true;
                break;
            }
            cur_plan = next_plan;
        }

        let sb_qindex_min = best_plan
            .sb_qindex
            .iter()
            .copied()
            .min()
            .unwrap_or(best_plan.base_qindex);
        let sb_qindex_max = best_plan
            .sb_qindex
            .iter()
            .copied()
            .max()
            .unwrap_or(best_plan.base_qindex);

        Ok(OuterLoopOutcome {
            best_plan: best_plan.clone(),
            apply_best_override,
            best_bitstream,
            stats: PsyRdoStats {
                iterations_run,
                early_stopped,
                baseline_loss,
                final_loss: best_loss,
                veto_baseline_loss,
                veto_final_loss: best_veto_loss,
                veto_rejections,
                base_qindex: best_plan.base_qindex,
                sb_qindex_min,
                sb_qindex_max,
                cdef_blocks_changed: 0,
                lr_units_changed: 0,
                cdef_baseline_loss: None,
                cdef_final_loss: None,
                lr_baseline_loss: None,
                lr_final_loss: None,
            },
            needs_final_rescore: config.probe_preset().is_some(),
        })
    }
}

// ============================================================================
// Outer-loop & metric evaluation helpers
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn eval_probe_map<P: WarmReference>(
    prepared: &mut PreparedReference<P>,
    cand_frame: &FrameView<'_>,
    map_opts: EvalOpts<'_>,
    primary_cue: Option<&CueView<'_>>,
    cue_regions: &[zenpsy_api::cues::SemanticRegion],
    input: &ValidatedPsyInput,
    config: &PsyRdoConfig,
    b16_cols: usize,
    b16_rows: usize,
    sb_cols: usize,
    sb_rows: usize,
    b16_densities: &mut [f64],
    sb_densities: &mut [f64],
) -> Result<ProbeEvalResult, At<EncodeError>> {
    let mut loss = f64::NAN;
    let mut resolved_exponent = 0.5f64;
    let mut score_scale = ScoreScale::Unspecified;
    let mut has_map = false;

    prepared
        .with_evaluation(cand_frame, map_opts, &mut |eval| {
            let score = select_score(*eval, config.score_key())?;
            score_scale = score.spec.scale();
            loss = score.loss().ok_or_else(|| {
                whereat::at(
                    zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::Internal)
                        .with_message("selected score lacks finite loss semantics"),
                )
            })?;

            let map_opt = match config.map_key() {
                Some(k) => eval.map(k),
                None => eval.primary_map(),
            };
            if let Some(map) = map_opt {
                has_map = true;
                let (p_norm, exp, tile_scale, square_to_energy) =
                    resolve_steering_params(config.policy(), score.spec, map.spec);
                resolved_exponent = exp;
                pool_b16_and_sb_densities(
                    &map,
                    primary_cue,
                    cue_regions,
                    config.cue_weight(),
                    input.width,
                    input.height,
                    b16_cols,
                    b16_rows,
                    sb_cols,
                    sb_rows,
                    p_norm,
                    tile_scale,
                    square_to_energy,
                    b16_densities,
                    sb_densities,
                )?;
            }
            Ok(())
        })
        .map_err(metric_error)?;

    Ok(ProbeEvalResult {
        loss,
        score_scale,
        resolved_exponent,
        has_map,
    })
}

fn compute_rd_objective(
    loss: f64,
    rate_ratio: f64,
    _score_scale: ScoreScale,
    measure_probe_bytes: bool,
    rate_weight: f64,
    observed_beta: Option<f64>,
) -> f64 {
    if !measure_probe_bytes || !(rate_ratio > 0.0 && rate_ratio.is_finite()) || rate_weight <= 0.0 {
        return loss;
    }
    // Minimax-robust iso-BD-rate objective:
    // - Upward byte drift (rate_ratio > 1) faces a conservative slope floor
    //   `max(observed_beta, rate_weight, 1.0)` (raised to >= 1.25 above +3%
    //   drift) so bitrate inflation cannot masquerade as perceptual gain.
    // - Downward byte savings (rate_ratio < 1) receive conservative credit
    //   `min(observed_beta, rate_weight).clamp(0.5, 1.25)` so aggressive
    //   bit-starvation cannot trade away visible quality cheaply.
    let eff_beta = if rate_ratio > 1.0 {
        let floor = if rate_ratio > 1.03 { 1.25 } else { 1.0 };
        rate_weight.max(floor).max(observed_beta.unwrap_or(floor))
    } else {
        observed_beta
            .map_or(rate_weight, |b| b.min(rate_weight))
            .clamp(0.5, 1.25)
    };
    loss * rate_ratio.powf(eff_beta)
}

fn plans_converged(cur: &SpatialPlan, next: &SpatialPlan, eps: f64) -> bool {
    if next.sb_qindex != cur.sb_qindex {
        return false;
    }
    let max_rd_rel_diff = next
        .rdmult_factors
        .iter()
        .zip(cur.rdmult_factors.iter())
        .map(|(a, b)| (a / b - 1.0).abs())
        .fold(0.0f64, f64::max);
    max_rd_rel_diff <= eps
}

fn apply_spatial_plan_mut(
    pipeline: &mut EncodePipeline<'_>,
    plan: &SpatialPlan,
    input: &ValidatedPsyInput,
    config: &PsyRdoConfig,
) {
    let aligned_w = (input.width as usize).next_multiple_of(8);
    let aligned_h = (input.height as usize).next_multiple_of(8);
    let b16_cols = aligned_w.div_ceil(16);
    let b16_rows = aligned_h.div_ceil(16);

    if config.sb_q_strength() > 0.0
        && (plan.base_qindex != input.base_qindex
            || plan.sb_qindex.iter().any(|&q| q != plan.base_qindex))
    {
        pipeline.set_sb_qindex_override(Some(SbQindexPlan {
            base_qindex: plan.base_qindex,
            sb_qindex: plan.sb_qindex.clone(),
            delta_q_res: plan.delta_q_res,
        }));
    } else {
        pipeline.set_sb_qindex_override(None);
    }

    if config.lambda_strength() > 0.0 && plan.rdmult_factors.iter().any(|&f| (f - 1.0).abs() > 1e-6)
    {
        pipeline.set_rdmult_factors_override(Some(RdmultFactorsOverride {
            factors: plan.rdmult_factors.clone(),
            num_cols: b16_cols,
            num_rows: b16_rows,
            multiply_tune: config.multiply_tune_rdmult(),
        }));
    } else {
        pipeline.set_rdmult_factors_override(None);
    }
}

fn build_base_eval_opts<'a>(pulse: &'a dyn how_far::Pulse, config: &PsyRdoConfig) -> EvalOpts<'a> {
    let mut opts = EvalOpts::new().with_pulse(pulse);
    if let Some(t) = config.max_threads() {
        opts = opts.with_max_threads(t);
    }
    opts
}

fn build_map_eval_opts<'a>(
    pulse: &'a dyn how_far::Pulse,
    config: &'a PsyRdoConfig,
) -> EvalOpts<'a> {
    let base = build_base_eval_opts(pulse, config);
    match config.map_key() {
        Some(key) => base.with_map(key),
        None => base.with_native_map(),
    }
}

fn select_score<'a>(
    eval: EvaluationRef<'a>,
    key: Option<&str>,
) -> MetricResult<zenpsy_api::Score<'a>> {
    match key {
        Some(k) => eval.score(k).ok_or_else(|| {
            whereat::at(
                zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::UnsupportedRequest)
                    .with_message(format!(
                        "metric evaluation does not contain score key '{k}'"
                    )),
            )
        }),
        None => eval.rdo_score().ok_or_else(|| {
            whereat::at(
                zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::Internal)
                    .with_message("metric returned no usable scalar score"),
            )
        }),
    }
}

fn eval_scalar_loss<P: WarmReference>(
    prepared: &mut PreparedReference<P>,
    candidate: &FrameView<'_>,
    opts: EvalOpts<'_>,
    score_key: Option<&str>,
) -> Result<f64, At<EncodeError>> {
    let mut loss = f64::NAN;
    prepared
        .with_evaluation(candidate, opts, &mut |eval| {
            let sc = select_score(*eval, score_key)?;
            loss = sc.loss().ok_or_else(|| {
                whereat::at(
                    zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::Internal)
                        .with_message("selected score lacks finite loss semantics"),
                )
            })?;
            Ok(())
        })
        .map_err(metric_error)?;
    Ok(loss)
}

#[cfg(test)]
mod tests {
    use svtav1_encoder::pipeline::{EncodePipeline, PostFilterRdoRefiner};
    use svtav1_encoder::rate_control::RcConfig;
    use svtav1_types::error::EncodeError;
    use svtav1_types::frame::PredStructure;
    use zenpixels::{PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleType};

    struct NoopRefiner;
    impl PostFilterRdoRefiner for NoopRefiner {}

    #[test]
    fn encode_pipeline_remains_send_with_zenpsy_enabled() {
        fn assert_send<T: Send>() {}
        fn assert_pipeline_send<'stop>(_: core::marker::PhantomData<EncodePipeline<'stop>>) {
            assert_send::<EncodePipeline<'stop>>();
        }
        assert_send::<EncodePipeline<'static>>();
        assert_pipeline_send(core::marker::PhantomData);
    }

    #[test]
    fn try_encode_planar_with_filter_rdo_refuses_random_access() {
        let mut pipeline = EncodePipeline::new(64, 64, 8, RcConfig::default(), 0, 8)
            .with_chroma_420(true)
            .with_pred_structure(PredStructure::RandomAccess);
        let y = vec![128u8; 64 * 64];
        let uv = vec![128u8; 32 * 32];
        let y_pv =
            PlaneView::from_samples(&y, 64, 64, PlaneFormat::new(PlaneRole::Y, SampleType::U8))
                .unwrap();
        let cb_pv = PlaneView::from_samples(
            &uv,
            32,
            32,
            PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 2),
        )
        .unwrap();
        let cr_pv = PlaneView::from_samples(
            &uv,
            32,
            32,
            PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 2),
        )
        .unwrap();
        let view = PlanarView::new(64, 64, &[y_pv, cb_pv, cr_pv]).unwrap();
        let mut refiner = NoopRefiner;
        let err = pipeline
            .try_encode_planar_with_filter_rdo(&view, &mut refiner)
            .unwrap_err();
        assert!(
            matches!(err.error(), EncodeError::UnsupportedConfig(_)),
            "expected UnsupportedConfig, got {err:?}"
        );
    }
}
