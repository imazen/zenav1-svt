use std::sync::atomic::AtomicBool;

use super::*;

#[test]
fn zenpsy_013_contract_tier3_only_auto_format_rdo_score_fail_fast_try_and_staged() {
    let (w, h) = (128u32, 128u32);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    // 1. Fail-fast on `!supports_patch_session()` BEFORE running any Tier-2 probes.
    struct NoPatchSupportMetric {
        primary_evals: Arc<AtomicUsize>,
    }
    struct NoPatchSupportPrepared;
    struct DummyOut(f64);
    static DUMMY_SPEC: ScoreSpec = ScoreSpec::new("dummy", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::LinearEnergy);
    impl Evaluation for DummyOut {
        fn scores(&self) -> impl Iterator<Item = Score<'_>> {
            core::iter::once(Score::new(&DUMMY_SPEC, self.0))
        }
    }
    impl Metric for NoPatchSupportMetric {
        type Output = DummyOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.no_patch", implementation!(1))
        }
        fn evaluate(
            &mut self,
            _: &FrameView<'_>,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<DummyOut> {
            self.primary_evals.fetch_add(1, Ordering::Relaxed);
            Ok(DummyOut(0.0))
        }
    }
    impl PrepareReference for NoPatchSupportMetric {
        type Prepared = NoPatchSupportPrepared;
        fn warm_reference(
            &self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<NoPatchSupportPrepared> {
            Ok(NoPatchSupportPrepared)
        }
    }
    impl WarmReference for NoPatchSupportPrepared {
        type Output = DummyOut;
        fn evaluate(&mut self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<DummyOut> {
            Ok(DummyOut(0.0))
        }
    }
    struct UnreachableSession;
    impl PatchSession for UnreachableSession {
        type Output = DummyOut;
        fn with_current(
            &self,
            _: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
        ) -> MetricResult<()> {
            unreachable!()
        }
        fn reset_candidate(
            &mut self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<DummyOut> {
            unreachable!()
        }
        fn probe_patch(
            &mut self,
            _: PixelRect,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<DummyOut> {
            unreachable!()
        }
        fn apply_patch(
            &mut self,
            _: PixelRect,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<DummyOut> {
            unreachable!()
        }
    }
    impl PreparePatchSession for NoPatchSupportPrepared {
        type Session<'a> = UnreachableSession;
        fn supports_patch_session(&self) -> bool {
            false
        }
        fn warm_patch_session(
            &self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<UnreachableSession> {
            fail(MetricError::new(ErrorKind::UnsupportedRequest))
        }
    }

    struct CountingPrimary {
        inner: MockMetric,
        warm_calls: Arc<AtomicUsize>,
        saw_linear_planar: Arc<AtomicUsize>,
    }
    impl Metric for CountingPrimary {
        type Output = MockOutput;
        fn id(&self) -> MetricId {
            self.inner.id()
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<MockOutput> {
            self.inner.evaluate(r, c, o)
        }
    }
    impl PrepareReference for CountingPrimary {
        type Prepared = MockPrepared;
        fn warm_reference(
            &self,
            reference: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MockPrepared> {
            self.warm_calls.fetch_add(1, Ordering::Relaxed);
            if matches!(reference, FrameView::Planar(pv)
                if pv.plane_by_role(PlaneRole::R).is_some_and(|p| p.format().sample() == SampleType::F32))
            {
                self.saw_linear_planar.fetch_add(1, Ordering::Relaxed);
            }
            self.inner.warm_reference(reference, opts)
        }
    }

    let enc_p6 = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(6).unwrap());
    let primary_warm_calls = Arc::new(AtomicUsize::new(0));
    let no_patch = NoPatchSupportMetric {
        primary_evals: Arc::new(AtomicUsize::new(0)),
    };
    let primary_for_ff = CountingPrimary {
        inner: MockMetric::new(MockMode::DensityLinearMean),
        warm_calls: Arc::clone(&primary_warm_calls),
        saw_linear_planar: Arc::new(AtomicUsize::new(0)),
    };
    let err = enc_p6
        .encode_planar_with_psy_request(
            &view,
            PsyRdoRequest::new(&PsyRdoConfig::new())
                .with_primary(&primary_for_ff)
                .with_patch_metric(&no_patch),
        )
        .unwrap_err();
    assert!(
        matches!(err.error(), EncodeError::Metric(me) if me.kind() == ErrorKind::UnsupportedRequest),
        "must fail fast with UnsupportedRequest when supports_patch_session() is false, got: {:?}",
        err.error()
    );
    assert_eq!(
        primary_warm_calls.load(Ordering::Relaxed),
        0,
        "fail-fast must abort before warming primary Tier-2 reference"
    );

    // 2. Map-less StagedPatchSession metric declaring SrgbU8Packed preference and
    //    emitting SpatialPooling::Max first + Mean ("p1") + Lp2 ("p2"):
    //    - `encode_planar_with_patch_rdo(&m, &PsyRdoConfig::new())` (default iterations == 2!)
    //      MUST run Tier-3 ONLY (no NoMap crash!),
    //    - `Auto` MUST deliver RGB8_SRGB on 8-bit SDR and Planar F32 on 10-bit HBD,
    //    - `rdo_score()` MUST pick "p1" (Mean), NOT flat-gradient "max",
    //    - 1-alt decisions MUST invoke `try_patch`, >=2-alt MUST invoke `stage_patch`
    //      + `commit_staged` with ZERO `apply_patch` calls,
    //    - Post-T3 `evaluate` count MUST be 0 (reuses refiner.final_loss directly!).
    #[derive(Default)]
    struct StagedCounters {
        eval_calls: AtomicUsize,
        try_calls: AtomicUsize,
        stage_calls: AtomicUsize,
        commit_staged_calls: AtomicUsize,
        probe_calls: AtomicUsize,
        apply_calls: AtomicUsize,
        saw_srgb_u8: AtomicUsize,
        saw_linear_planar: AtomicUsize,
    }
    struct StagedMaplessMetric {
        pref: InputFormatPreference,
        counters: Arc<StagedCounters>,
    }
    struct StagedMaplessPrepared {
        w: u32,
        h: u32,
        counters: Arc<StagedCounters>,
    }
    struct MultiScoreOut {
        max_val: f64,
        p1_val: f64,
        p2_val: f64,
    }
    static SPEC_MULTI_MAX: ScoreSpec = ScoreSpec::new("multi.max", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::PerceptualDistance)
        .with_spatial_pooling(SpatialPooling::Max);
    static SPEC_MULTI_P1: ScoreSpec = ScoreSpec::new("multi.p1", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::PerceptualDistance)
        .with_spatial_pooling(SpatialPooling::Mean);
    static SPEC_MULTI_P2: ScoreSpec = ScoreSpec::new("multi.p2", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::PerceptualDistance)
        .with_spatial_pooling(SpatialPooling::Lp(2));
    impl Evaluation for MultiScoreOut {
        fn scores(&self) -> impl Iterator<Item = Score<'_>> {
            [
                Score::new(&SPEC_MULTI_MAX, self.max_val),
                Score::new(&SPEC_MULTI_P1, self.p1_val),
                Score::new(&SPEC_MULTI_P2, self.p2_val),
            ]
            .into_iter()
        }
    }
    fn record_format(frame: &FrameView<'_>, counters: &StagedCounters) {
        match frame {
            FrameView::Packed(p) if p.format().layout().sample() == SampleType::U8 => {
                counters.saw_srgb_u8.fetch_add(1, Ordering::Relaxed);
            }
            FrameView::Planar(pv)
                if pv
                    .plane_by_role(PlaneRole::R)
                    .is_some_and(|p| p.format().sample() == SampleType::F32) =>
            {
                counters.saw_linear_planar.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
    fn grad_scores(w: u32, h: u32, rgb: &[[f32; 3]]) -> MultiScoreOut {
        let mut grad = 0.0f64;
        for y in 0..h as usize {
            for x in 1..w as usize {
                let a = rgb[y * (w as usize) + x][0];
                let b = rgb[y * (w as usize) + x - 1][0];
                grad += f64::from((a - b).abs());
            }
        }
        let loss = (1.0 - grad / f64::from(w * h)).max(0.0);
        // `max_val` is constant 1.0 (flat gradient), `p1_val` decreases as edge sharpness
        // rises, and `p2_val` moves in the OPPOSITE direction so choosing `p2` instead of
        // `rdo_score()` ("p1") would produce opposite decisions.
        MultiScoreOut {
            max_val: 1.0,
            p1_val: loss,
            p2_val: (1.0 - loss).max(0.0),
        }
    }
    impl Metric for StagedMaplessMetric {
        type Output = MultiScoreOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.staged_mapless", implementation!(1))
        }
        fn preferred_input_format(&self) -> InputFormatPreference {
            self.pref
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<MultiScoreOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for StagedMaplessMetric {
        type Prepared = StagedMaplessPrepared;
        fn warm_reference(
            &self,
            reference: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<StagedMaplessPrepared> {
            opts.checkpoint()?;
            record_format(reference, &self.counters);
            let (w, h, _) = extract_rgb_f32(reference)?;
            Ok(StagedMaplessPrepared {
                w,
                h,
                counters: Arc::clone(&self.counters),
            })
        }
    }
    impl WarmReference for StagedMaplessPrepared {
        type Output = MultiScoreOut;
        fn evaluate(&mut self, c: &FrameView<'_>, o: EvalOpts<'_>) -> MetricResult<MultiScoreOut> {
            o.checkpoint()?;
            if o.diagnostics() {
                return fail(MetricError::new(ErrorKind::NoMap));
            }
            self.counters.eval_calls.fetch_add(1, Ordering::Relaxed);
            let (w, h, rgb) = extract_rgb_f32(c)?;
            Ok(grad_scores(w, h, &rgb))
        }
    }
    struct StagedMaplessSession<'a> {
        parent: &'a StagedMaplessPrepared,
        rgb: Vec<[f32; 3]>,
        staged: Option<(PixelRect, Vec<[f32; 3]>)>,
    }
    impl PreparePatchSession for StagedMaplessPrepared {
        type Session<'a> = StagedMaplessSession<'a>;
        fn warm_patch_session<'a>(
            &'a self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<StagedMaplessSession<'a>> {
            opts.checkpoint()?;
            record_format(baseline, &self.counters);
            let (_, _, rgb) = extract_rgb_f32(baseline)?;
            Ok(StagedMaplessSession {
                parent: self,
                rgb,
                staged: None,
            })
        }
    }
    impl PatchSession for StagedMaplessSession<'_> {
        type Output = MultiScoreOut;
        fn with_current(
            &self,
            consumer: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
        ) -> MetricResult<()> {
            let out = grad_scores(self.parent.w, self.parent.h, &self.rgb);
            consumer(&EvaluationRef::new(&out))
        }
        fn reset_candidate(
            &mut self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MultiScoreOut> {
            opts.checkpoint()?;
            self.staged = None;
            let (_, _, rgb) = extract_rgb_f32(baseline)?;
            self.rgb = rgb;
            Ok(grad_scores(self.parent.w, self.parent.h, &self.rgb))
        }
        fn probe_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MultiScoreOut> {
            opts.checkpoint()?;
            self.parent
                .counters
                .probe_calls
                .fetch_add(1, Ordering::Relaxed);
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            let mut tmp = self.rgb.clone();
            for dy in 0..region.height {
                for dx in 0..region.width {
                    tmp[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            Ok(grad_scores(self.parent.w, self.parent.h, &tmp))
        }
        fn apply_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MultiScoreOut> {
            opts.checkpoint()?;
            self.staged = None;
            self.parent
                .counters
                .apply_calls
                .fetch_add(1, Ordering::Relaxed);
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            for dy in 0..region.height {
                for dx in 0..region.width {
                    self.rgb[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            Ok(grad_scores(self.parent.w, self.parent.h, &self.rgb))
        }
        fn try_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
            decide: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<PatchDecision>,
        ) -> MetricResult<PatchDecision> {
            opts.checkpoint()?;
            self.parent
                .counters
                .try_calls
                .fetch_add(1, Ordering::Relaxed);
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            let mut tmp = self.rgb.clone();
            for dy in 0..region.height {
                for dx in 0..region.width {
                    tmp[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            let out = grad_scores(self.parent.w, self.parent.h, &tmp);
            let decision = decide(&EvaluationRef::new(&out))?;
            if decision == PatchDecision::Commit {
                self.rgb = tmp;
                self.staged = None;
            }
            Ok(decision)
        }
        fn as_staged(&self) -> Option<&dyn StagedPatchSession<Output = MultiScoreOut>> {
            Some(self)
        }
        fn as_staged_mut(&mut self) -> Option<&mut dyn StagedPatchSession<Output = MultiScoreOut>> {
            Some(self)
        }
    }
    impl StagedPatchSession for StagedMaplessSession<'_> {
        fn has_staged(&self) -> bool {
            self.staged.is_some()
        }
        fn stage_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
            decide: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<StageDecision>,
        ) -> MetricResult<StageDecision> {
            opts.checkpoint()?;
            self.parent
                .counters
                .stage_calls
                .fetch_add(1, Ordering::Relaxed);
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            let mut tmp = self.rgb.clone();
            for dy in 0..region.height {
                for dx in 0..region.width {
                    tmp[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            let out = grad_scores(self.parent.w, self.parent.h, &tmp);
            let decision = decide(&EvaluationRef::new(&out))?;
            if decision == StageDecision::KeepAsBest {
                self.staged = Some((region, prgb));
            }
            Ok(decision)
        }
        fn commit_staged(&mut self) -> MetricResult<()> {
            let Some((region, prgb)) = self.staged.take() else {
                return fail(MetricError::new(ErrorKind::InvalidConfig));
            };
            self.parent
                .counters
                .commit_staged_calls
                .fetch_add(1, Ordering::Relaxed);
            for dy in 0..region.height {
                for dx in 0..region.width {
                    self.rgb[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            Ok(())
        }
        fn discard_staged(&mut self) {
            self.staged = None;
        }
    }

    // 2a. Preset 6 on a 256x256 4-quadrant multi-texture image (>=2-alt CDEF & 2-alt Wiener LR)
    //     with DEFAULT PsyRdoConfig::new() (iterations=2!):
    //     Must NOT crash with NoMap, must pick SrgbU8Packed via Auto, must use rdo_score ("p1"),
    //     must use stage_patch + commit_staged with ZERO apply_patch and ZERO post-T3 evaluate!
    let (w2, h2) = (256u32, 256u32);
    let (cw2, ch2) = ((w2 / 2) as usize, (h2 / 2) as usize);
    let mut y2 = vec![0u8; (w2 * h2) as usize];
    let mut u2 = vec![128u8; cw2 * ch2];
    let mut v2 = vec![128u8; cw2 * ch2];
    for r in 0..h2 as usize {
        for c in 0..w2 as usize {
            let val = match (r >= 128, c >= 128) {
                (false, false) => 40 + ((r + c) / 2) as u8, // smooth diagonal ramp
                (false, true) => {
                    // sharp edges + checker
                    let edge = if ((c / 5) ^ (r / 7)) & 1 == 0 {
                        190
                    } else {
                        55
                    };
                    (edge + ((c * 3 + r * 5) % 23)) as u8
                }
                (true, false) => {
                    // medium stripes + noise
                    let s = if (r / 3) % 2 == 0 { 160 } else { 90 };
                    (s + ((c * 11 + r * 7) % 31)) as u8
                }
                (true, true) => {
                    // fine high-contrast diagonal + block edges
                    let d = (((c * 7 + r * 13) % 29) as i32 - 14) * 6;
                    (128 + d).clamp(20, 235) as u8
                }
            };
            y2[r * (w2 as usize) + c] = val;
        }
    }
    for r in 0..ch2 {
        for c in 0..cw2 {
            u2[r * cw2 + c] = (96 + ((c * 3 + r) % 64)) as u8;
            v2[r * cw2 + c] = (160 - ((r * 3 + c) % 64)) as u8;
        }
    }
    let view2 = view_yuv420_u8(&y2, &u2, &v2, w2, h2);
    let enc_p4 = AvifEncoder::new()
        .with_quality(42.0)
        .with_speed(NativePreset::new(4).unwrap());
    let staged_m = StagedMaplessMetric {
        pref: InputFormatPreference::SrgbU8Packed,
        counters: Arc::new(StagedCounters::default()),
    };
    let out_p4 = enc_p4
        .encode_planar_with_patch_rdo(
            &view2,
            &staged_m,
            &PsyRdoConfig::new().with_rate_weight(0.0),
        )
        .unwrap();
    assert_eq!(
        out_p4.stats().iterations_run(),
        0,
        "Tier 3 only must not run Tier 2"
    );
    assert_eq!(
        staged_m.counters.eval_calls.load(Ordering::Relaxed),
        0,
        "standalone Tier 3 must return refiner.final_loss directly with 0 post-T3 evaluate calls"
    );
    assert!(
        staged_m.counters.saw_srgb_u8.load(Ordering::Relaxed) >= 2,
        "Auto format must honor InputFormatPreference::SrgbU8Packed on 8-bit SDR"
    );
    assert!(
        staged_m.counters.stage_calls.load(Ordering::Relaxed) > 0,
        "preset 4 multi-alt CDEF/LR must invoke StagedPatchSession::stage_patch"
    );
    assert!(
        staged_m
            .counters
            .commit_staged_calls
            .load(Ordering::Relaxed)
            > 0,
        "rdo_score() must escape Max dead-zone and commit staged winners"
    );
    assert_eq!(
        staged_m.counters.apply_calls.load(Ordering::Relaxed),
        0,
        "staged session must never fall back to apply_patch"
    );
    assert!(
        out_p4.stats().cdef_blocks_changed() + out_p4.stats().lr_units_changed() > 0,
        "staged Tier 3 must commit at least one CDEF or LR block: {:?}",
        out_p4.stats()
    );
    assert!(
        out_p4.stats().final_loss() < out_p4.stats().baseline_loss(),
        "staged Tier 3 must strictly reduce baseline loss: {:?}",
        out_p4.stats()
    );
    assert!(
        out_p4.stats().cdef_baseline_loss().is_some()
            && out_p4.stats().cdef_final_loss().is_some()
            && out_p4.stats().cdef_final_loss().unwrap()
                < out_p4.stats().cdef_baseline_loss().unwrap(),
        "CDEF per-stage losses must record the CDEF improvement: {:?}",
        out_p4.stats()
    );
    assert!(
        out_p4.stats().lr_baseline_loss().is_some() && out_p4.stats().lr_final_loss().is_some(),
        "LR per-stage losses must be populated when LR refinement runs: {:?}",
        out_p4.stats()
    );
    assert_eq!(decode_av1_with_rav1d(out_p4.data()), (256, 256, 8));

    // Also confirm CDEF-only staged path strictly improves CDEF per-stage loss and
    // re-evaluates exact post-LR final_loss (1 fallback evaluate call because preset 4
    // still applies loop restoration after CDEF).
    let staged_cdef_only = StagedMaplessMetric {
        pref: InputFormatPreference::SrgbU8Packed,
        counters: Arc::new(StagedCounters::default()),
    };
    let out_p4_cdef = enc_p4
        .encode_planar_with_patch_rdo(
            &view2,
            &staged_cdef_only,
            &PsyRdoConfig::new()
                .with_rate_weight(0.0)
                .with_patch_lr_rdo(false),
        )
        .unwrap();
    assert!(out_p4_cdef.stats().cdef_blocks_changed() > 0);
    assert!(
        out_p4_cdef.stats().cdef_final_loss().unwrap()
            < out_p4_cdef.stats().cdef_baseline_loss().unwrap()
    );
    let cdef_delta = out_p4_cdef.stats().cdef_baseline_loss().unwrap()
        - out_p4_cdef.stats().cdef_final_loss().unwrap();
    let reported_delta = out_p4_cdef.stats().baseline_loss() - out_p4_cdef.stats().final_loss();
    assert!(
        (reported_delta - cdef_delta).abs() < 1e-9,
        "CDEF-only baseline_loss - final_loss must equal CDEF stage delta: reported={reported_delta} cdef={cdef_delta}"
    );
    assert!(out_p4_cdef.stats().lr_baseline_loss().is_none());
    assert_eq!(
        staged_cdef_only.counters.eval_calls.load(Ordering::Relaxed),
        1,
        "when patch LR is off but frame LR is active, final_loss must fall back to post-LR eval"
    );
    assert_eq!(
        staged_cdef_only
            .counters
            .apply_calls
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(decode_av1_with_rav1d(out_p4_cdef.data()), (256, 256, 8));

    // 2b. Preset 8 (cdef_bits 0 -> 1 single alternative): must use `try_patch`,
    //     commit at rate_weight=0.0, and roll back to plain encode bytes when gain is tiny!
    let enc_p8 = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(8).unwrap());
    let staged_p8 = StagedMaplessMetric {
        pref: InputFormatPreference::SrgbU8Packed,
        counters: Arc::new(StagedCounters::default()),
    };
    let out_p8 = enc_p8
        .encode_planar_with_patch_rdo(
            &view,
            &staged_p8,
            &PsyRdoConfig::new().with_rate_weight(0.0),
        )
        .unwrap();
    assert!(
        staged_p8.counters.try_calls.load(Ordering::Relaxed) > 0,
        "1-alt CDEF (cdef_bits 0->1) must use try_patch"
    );
    assert!(
        out_p8.stats().cdef_blocks_changed() > 0,
        "preset 8 with rate_weight=0.0 must commit at least one try_patch CDEF block"
    );
    assert_eq!(staged_p8.counters.eval_calls.load(Ordering::Relaxed), 0);
    assert_eq!(decode_av1_with_rav1d(out_p8.data()), (128, 128, 8));

    // 2c. 10-bit HBD with SrgbU8Packed preference under Auto MUST NOT truncate to u8!
    let (y10, u10, v10) = make_asymmetric_yuv420_hbd(w, h, 10);
    let view10 = view_yuv420_hbd(&y10, &u10, &v10, w, h, 10);
    let enc10 = AvifEncoder::new()
        .with_quality(48.0)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(8).unwrap());
    let staged_10 = StagedMaplessMetric {
        pref: InputFormatPreference::SrgbU8Packed,
        counters: Arc::new(StagedCounters::default()),
    };
    let out10 = enc10
        .encode_planar_with_patch_rdo(&view10, &staged_10, &PsyRdoConfig::new())
        .unwrap();
    assert_eq!(
        staged_10.counters.saw_srgb_u8.load(Ordering::Relaxed),
        0,
        "Auto must not truncate 10-bit HBD to 8-bit sRGB"
    );
    assert!(
        staged_10.counters.saw_linear_planar.load(Ordering::Relaxed) >= 2,
        "Auto must deliver LinearRgbF32Planar for 10-bit HBD"
    );
    assert_eq!(decode_av1_with_rav1d(out10.data()), (128, 128, 10));

    // 3. Heterogeneous Tier 2 + Tier 3 with split `with_patch_recon_format` and
    //    `with_patch_score_key("multi.p2")` must not leak into Tier 2!
    let primary_t2_planar = Arc::new(AtomicUsize::new(0));
    let primary_t2 = CountingPrimary {
        inner: MockMetric::new(MockMode::DensityLinearMean),
        warm_calls: Arc::new(AtomicUsize::new(0)),
        saw_linear_planar: Arc::clone(&primary_t2_planar),
    };
    let patch_t3 = StagedMaplessMetric {
        pref: InputFormatPreference::LinearRgbF32Planar,
        counters: Arc::new(StagedCounters::default()),
    };
    let hetero_cfg = PsyRdoConfig::new()
        .with_iterations(2)
        .with_recon_format(PsyReconFormat::LinearRgbF32Planar)
        .with_patch_recon_format(PsyReconFormat::SrgbU8Packed)
        .with_patch_score_key("multi.p2");
    let out_hetero = enc_p6
        .encode_planar_with_psy_request(
            &view2,
            PsyRdoRequest::new(&hetero_cfg)
                .with_primary(&primary_t2)
                .with_patch_metric(&patch_t3),
        )
        .unwrap();
    assert!(out_hetero.stats().iterations_run() >= 1);
    assert!(
        primary_t2_planar.load(Ordering::Relaxed) >= 1,
        "primary slot must receive LinearRgbF32Planar"
    );
    assert_eq!(
        patch_t3.counters.saw_linear_planar.load(Ordering::Relaxed),
        0,
        "with_patch_recon_format(SrgbU8Packed) must override patch slot preference"
    );
    assert!(
        patch_t3.counters.saw_srgb_u8.load(Ordering::Relaxed) >= 2,
        "with_patch_recon_format(SrgbU8Packed) must apply only to patch slot"
    );
    assert_eq!(decode_av1_with_rav1d(out_hetero.data()), (256, 256, 8));

    // 4. Mistyped score key must return ErrorKind::UnsupportedRequest naming the key.
    let bad_key_err = enc_p8
        .encode_planar_with_patch_rdo(
            &view,
            &patch_t3,
            &PsyRdoConfig::new().with_patch_score_key("no.such.key"),
        )
        .unwrap_err();
    assert!(
        matches!(
            bad_key_err.error(),
            EncodeError::Metric(me)
                if me.kind() == ErrorKind::UnsupportedRequest
                    && me.to_string().contains("no.such.key")
        ),
        "mistyped score key must fail with UnsupportedRequest naming key, got: {:?}",
        bad_key_err.error()
    );

    // 5. Patch metric with both patch toggles disabled must be refused cleanly.
    let noop_patch_err = enc_p8
        .encode_planar_with_patch_rdo(
            &view,
            &patch_t3,
            &PsyRdoConfig::new()
                .with_patch_cdef_rdo(false)
                .with_patch_lr_rdo(false),
        )
        .unwrap_err();
    assert!(
        matches!(noop_patch_err.error(), EncodeError::UnsupportedConfig(_)),
        "patch metric with both toggles off must return UnsupportedConfig, got: {:?}",
        noop_patch_err.error()
    );
}

#[test]
fn zenpsy_013_decoded_loss_parity_primaries_stop_pulse_and_tier3_veto() {
    use zenpixels::{AlphaMode, Cicp, ColorSpace, Primaries, Transfer};
    use zenpsy_api::{
        ErrorKind, EvalOpts, Evaluation, EvaluationRef, FrameView, InputFormatPreference, Metric,
        MetricId, MetricResult, PatchSession, PreparePatchSession, PrepareReference, Score,
        ScoreScale, ScoreSpec, StageDecision, StagedPatchSession, WarmReference, implementation,
    };

    type NativePlanes = Vec<(usize, usize, Vec<i32>)>;

    fn grab_native(f: &FrameView<'_>) -> NativePlanes {
        let FrameView::Planar(pv) = f else {
            panic!("expected NativePlanar FrameView");
        };
        pv.planes()
            .iter()
            .map(|p| {
                let (w, h) = (p.width() as usize, p.height() as usize);
                let mut d = Vec::with_capacity(w * h);
                for y in 0..h {
                    let row = p.row(y as u32);
                    if p.format().sample() == SampleType::U8 {
                        d.extend(row[..w].iter().map(|&v| i32::from(v)));
                    } else {
                        d.extend(
                            (0..w).map(|x| {
                                i32::from(u16::from_ne_bytes([row[x * 2], row[x * 2 + 1]]))
                            }),
                        );
                    }
                }
                (w, h, d)
            })
            .collect()
    }

    fn decode_native_rav1d(obu: &[u8], mono: bool) -> NativePlanes {
        let mut settings = rav1d_safe::Settings::default();
        settings.threads = 1;
        let mut decoder = rav1d_safe::Decoder::with_settings(settings).unwrap();
        let frame = match decoder.decode(obu).unwrap() {
            Some(f) => f,
            None => decoder.flush().unwrap().into_iter().next().unwrap(),
        };
        let mut out = Vec::new();
        macro_rules! grab_plane {
            ($p:expr) => {{
                let rows: Vec<Vec<i32>> = $p
                    .rows()
                    .map(|r| r.iter().map(|&v| i32::from(v)).collect())
                    .collect();
                (rows[0].len(), rows.len(), rows.concat())
            }};
        }
        match frame.planes() {
            rav1d_safe::Planes::Depth8(p) => {
                out.push(grab_plane!(p.y()));
                if let Some(u) = p.u() {
                    out.push(grab_plane!(u));
                }
                if let Some(v) = p.v() {
                    out.push(grab_plane!(v));
                }
            }
            rav1d_safe::Planes::Depth16(p) => {
                out.push(grab_plane!(p.y()));
                if let Some(u) = p.u() {
                    out.push(grab_plane!(u));
                }
                if let Some(v) = p.v() {
                    out.push(grab_plane!(v));
                }
            }
        }
        if mono {
            out.truncate(1);
        }
        out
    }

    fn contrast_loss(planes: &NativePlanes) -> f64 {
        let (mut g, mut n) = (0i64, 0i64);
        for (w, h, d) in planes {
            for y in 0..*h {
                for x in 1..*w {
                    g += i64::from((d[y * w + x] - d[y * w + x - 1]).abs());
                    n += 1;
                }
            }
        }
        10_000.0 - g as f64 / n as f64
    }

    static SPEC_EXACT: ScoreSpec = ScoreSpec::new("exact.contrast", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::LinearEnergy);
    struct ExactOut(f64);
    impl Evaluation for ExactOut {
        fn scores(&self) -> impl Iterator<Item = Score<'_>> {
            core::iter::once(Score::new(&SPEC_EXACT, self.0))
        }
    }
    struct ExactContrastMetric {
        staged: bool,
    }
    struct ExactPrepared {
        staged: bool,
    }
    struct ExactSession<'a> {
        p: &'a ExactPrepared,
        cur: NativePlanes,
        best: Option<NativePlanes>,
    }
    impl Metric for ExactContrastMetric {
        type Output = ExactOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.exact_contrast", implementation!(1))
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for ExactContrastMetric {
        type Prepared = ExactPrepared;
        fn warm_reference(
            &self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<ExactPrepared> {
            Ok(ExactPrepared {
                staged: self.staged,
            })
        }
    }
    impl WarmReference for ExactPrepared {
        type Output = ExactOut;
        fn evaluate(&mut self, c: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<ExactOut> {
            Ok(ExactOut(contrast_loss(&grab_native(c))))
        }
    }
    impl PreparePatchSession for ExactPrepared {
        type Session<'a> = ExactSession<'a>;
        fn warm_patch_session<'a>(
            &'a self,
            b: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<ExactSession<'a>> {
            Ok(ExactSession {
                p: self,
                cur: grab_native(b),
                best: None,
            })
        }
    }
    impl ExactSession<'_> {
        fn apply_rect(&self, r: PixelRect, patch: &FrameView<'_>) -> NativePlanes {
            let pp = grab_native(patch);
            let mut t = self.cur.clone();
            let fw = t[0].0;
            for (dst, src) in t.iter_mut().zip(&pp) {
                let ss = usize::from(dst.0 != fw);
                let (x0, y0) = ((r.x as usize) >> ss, (r.y as usize) >> ss);
                for y in 0..src.1 {
                    for x in 0..src.0 {
                        dst.2[(y0 + y) * dst.0 + x0 + x] = src.2[y * src.0 + x];
                    }
                }
            }
            t
        }
    }
    impl PatchSession for ExactSession<'_> {
        type Output = ExactOut;
        fn with_current(
            &self,
            f: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
        ) -> MetricResult<()> {
            f(&EvaluationRef::new(&ExactOut(contrast_loss(&self.cur))))
        }
        fn reset_candidate(
            &mut self,
            b: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.best = None;
            self.cur = grab_native(b);
            Ok(ExactOut(contrast_loss(&self.cur)))
        }
        fn probe_patch(
            &mut self,
            r: PixelRect,
            p: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            Ok(ExactOut(contrast_loss(&self.apply_rect(r, p))))
        }
        fn apply_patch(
            &mut self,
            r: PixelRect,
            p: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.cur = self.apply_rect(r, p);
            self.best = None;
            Ok(ExactOut(contrast_loss(&self.cur)))
        }
        fn as_staged(&self) -> Option<&dyn StagedPatchSession<Output = ExactOut>> {
            self.p.staged.then_some(self)
        }
        fn as_staged_mut(&mut self) -> Option<&mut dyn StagedPatchSession<Output = ExactOut>> {
            self.p.staged.then_some(self)
        }
    }
    impl StagedPatchSession for ExactSession<'_> {
        fn has_staged(&self) -> bool {
            self.best.is_some()
        }
        fn stage_patch(
            &mut self,
            r: PixelRect,
            p: &FrameView<'_>,
            _: EvalOpts<'_>,
            d: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<StageDecision>,
        ) -> MetricResult<StageDecision> {
            let t = self.apply_rect(r, p);
            let k = d(&EvaluationRef::new(&ExactOut(contrast_loss(&t))))?;
            if k == StageDecision::KeepAsBest {
                self.best = Some(t);
            }
            Ok(k)
        }
        fn commit_staged(&mut self) -> MetricResult<()> {
            self.cur = self.best.take().expect("staged");
            Ok(())
        }
        fn discard_staged(&mut self) {
            self.best = None;
        }
    }

    // 1. Decoded-output exact `final_loss` parity on:
    //    (a) 256x200 mono preset 6 with patch LR disabled (frame still applies LR!),
    //    (b) 133x97 odd 4:2:0 preset 6 (decoder_chroma_recon_stage),
    //    (c) Staged vs unstaged byte-identical bitstreams!
    let (mw, mh) = (256u32, 200u32);
    let mut mono_y = vec![0u8; (mw * mh) as usize];
    for r in 0..mh as usize {
        for c in 0..mw as usize {
            let noise = ((c * 7919 + r * 104_729) ^ (c * r)) % 23;
            let v = if c > (mw as usize) / 3 {
                let e = if ((c / 5) + (r / 7)) % 2 == 0 {
                    40
                } else {
                    -40i32
                };
                128 + e + ((c * 3 + r * 5) % 17) as i32 * 3 - 24 + noise as i32
            } else {
                70 + (r * 80 / (mh as usize)) as i32 + (noise / 6) as i32
            };
            mono_y[r * (mw as usize) + c] = v.clamp(17, 234) as u8;
        }
    }
    let mono_view = view_mono_u8(&mono_y, mw, mh);
    let enc_mono = AvifEncoder::new()
        .with_quality(35.0)
        .with_speed(NativePreset::new(6).unwrap())
        .with_policy(EncodingPolicy::Zen);
    let cfg_cdef_only = PsyRdoConfig::new()
        .with_recon_format(PsyReconFormat::NativePlanar)
        .with_rate_weight(0.0)
        .with_patch_lr_rdo(false);
    let out_mono_s = enc_mono
        .encode_planar_with_patch_rdo(
            &mono_view,
            &ExactContrastMetric { staged: true },
            &cfg_cdef_only,
        )
        .unwrap();
    let out_mono_u = enc_mono
        .encode_planar_with_patch_rdo(
            &mono_view,
            &ExactContrastMetric { staged: false },
            &cfg_cdef_only,
        )
        .unwrap();
    assert_eq!(
        out_mono_s.data(),
        out_mono_u.data(),
        "staged vs unstaged must be byte-identical"
    );
    let mono_truth = contrast_loss(&decode_native_rav1d(out_mono_s.data(), true));
    assert!(
        (out_mono_s.stats().final_loss() - mono_truth).abs() < 1e-9,
        "CDEF-only with active LR must match decoded loss: stats={} decoded={}",
        out_mono_s.stats().final_loss(),
        mono_truth
    );

    let (ow, oh) = (133u32, 97u32);
    let (oy, ou, ov) = make_asymmetric_yuv420_u8(ow, oh);
    let odd_view = view_yuv420_u8(&oy, &ou, &ov, ow, oh);
    let enc_odd = AvifEncoder::new()
        .with_quality(35.0)
        .with_speed(NativePreset::new(6).unwrap());
    let cfg_both = PsyRdoConfig::new()
        .with_recon_format(PsyReconFormat::NativePlanar)
        .with_rate_weight(0.0);
    let out_odd_s = enc_odd
        .encode_planar_with_patch_rdo(&odd_view, &ExactContrastMetric { staged: true }, &cfg_both)
        .unwrap();
    let out_odd_u = enc_odd
        .encode_planar_with_patch_rdo(&odd_view, &ExactContrastMetric { staged: false }, &cfg_both)
        .unwrap();
    assert_eq!(
        out_odd_s.data(),
        out_odd_u.data(),
        "odd 4:2:0 staged vs unstaged must be byte-identical"
    );
    let odd_truth = contrast_loss(&decode_native_rav1d(out_odd_s.data(), false));
    assert!(
        (out_odd_s.stats().final_loss() - odd_truth).abs() < 1e-9,
        "odd 4:2:0 final_loss must match decoded output: stats={} decoded={}",
        out_odd_s.stats().final_loss(),
        odd_truth
    );

    // 2. Wide-gamut (Display P3 CICP 12), DCI-P3 (CICP 11), and monochrome under Auto:
    //    must ignore SrgbU8Packed hint and preserve exact primaries (never relabel to BT.709).
    struct FormatRecorder {
        pref: InputFormatPreference,
        observed: Arc<std::sync::Mutex<Vec<(bool, Primaries)>>>,
        trip_stop_in_warm: Option<Arc<AtomicBool>>,
        check_stop_hit: Arc<AtomicBool>,
    }
    struct FormatRecorderPrep {
        check_stop_hit: Arc<AtomicBool>,
    }
    impl Metric for FormatRecorder {
        type Output = ExactOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.format_recorder", implementation!(1))
        }
        fn preferred_input_format(&self) -> InputFormatPreference {
            self.pref
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for FormatRecorder {
        type Prepared = FormatRecorderPrep;
        fn warm_reference(
            &self,
            r: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<FormatRecorderPrep> {
            if let Some(flag) = &self.trip_stop_in_warm {
                flag.store(true, Ordering::Relaxed);
            }
            if o.checkpoint().is_err() {
                self.check_stop_hit.store(true, Ordering::Relaxed);
                return o.checkpoint().map(|()| unreachable!());
            }
            let (is_srgb_u8, primaries) = match r {
                FrameView::Packed(p) => (
                    p.format().layout().sample() == SampleType::U8,
                    match p.format().color() {
                        ColorSpace::Rgb { primaries, .. } => *primaries,
                        _ => Primaries::Unknown,
                    },
                ),
                FrameView::Planar(pv) => (
                    false,
                    match pv.color() {
                        Some(ColorSpace::Rgb { primaries, .. }) => *primaries,
                        _ => Primaries::Unknown,
                    },
                ),
                _ => (false, Primaries::Unknown),
            };
            self.observed.lock().unwrap().push((is_srgb_u8, primaries));
            Ok(FormatRecorderPrep {
                check_stop_hit: Arc::clone(&self.check_stop_hit),
            })
        }
    }
    impl WarmReference for FormatRecorderPrep {
        type Output = ExactOut;
        fn evaluate(&mut self, _: &FrameView<'_>, o: EvalOpts<'_>) -> MetricResult<ExactOut> {
            if o.checkpoint().is_err() {
                self.check_stop_hit.store(true, Ordering::Relaxed);
                return o.checkpoint().map(|()| unreachable!());
            }
            Ok(ExactOut(1.0))
        }
    }

    let (w, h) = (128u32, 128u32);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view_p3 = view_yuv420_u8(&y, &u, &v, w, h)
        .with_color(ColorSpace::rgb_full(Primaries::DisplayP3, Transfer::Srgb));
    let obs_p3 = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rec_p3 = FormatRecorder {
        pref: InputFormatPreference::SrgbU8Packed,
        observed: Arc::clone(&obs_p3),
        trip_stop_in_warm: None,
        check_stop_hit: Arc::new(AtomicBool::new(false)),
    };
    let enc_p8 = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(8).unwrap());
    enc_p8
        .encode_planar_with_psy(&view_p3, &rec_p3, &PsyRdoConfig::new().with_iterations(1))
        .unwrap();
    assert_eq!(
        *obs_p3.lock().unwrap(),
        vec![(false, Primaries::DisplayP3)],
        "Auto must ignore SrgbU8Packed for Display P3 and preserve DisplayP3 primaries"
    );

    let obs_dci = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rec_dci = FormatRecorder {
        pref: InputFormatPreference::SrgbU8Packed,
        observed: Arc::clone(&obs_dci),
        trip_stop_in_warm: None,
        check_stop_hit: Arc::new(AtomicBool::new(false)),
    };
    let enc_dci = enc_p8.clone().with_cicp(Cicp::new(11, 13, 1, false));
    enc_dci
        .encode_planar_with_psy(
            &view_yuv420_u8(&y, &u, &v, w, h),
            &rec_dci,
            &PsyRdoConfig::new().with_iterations(1),
        )
        .unwrap();
    assert_eq!(
        *obs_dci.lock().unwrap(),
        vec![(false, Primaries::DciP3)],
        "DCI-P3 (CICP 11) must be preserved, never relabeled BT.709"
    );

    let obs_mono = Arc::new(std::sync::Mutex::new(Vec::new()));
    let rec_mono = FormatRecorder {
        pref: InputFormatPreference::SrgbU8Packed,
        observed: Arc::clone(&obs_mono),
        trip_stop_in_warm: None,
        check_stop_hit: Arc::new(AtomicBool::new(false)),
    };
    enc_mono
        .encode_planar_with_psy(
            &view_mono_u8(&y, w, h),
            &rec_mono,
            &PsyRdoConfig::new().with_iterations(1),
        )
        .unwrap();
    assert!(
        !obs_mono.lock().unwrap()[0].0,
        "Auto must ignore SrgbU8Packed for monochrome inputs"
    );

    // 3. Combined `with_stop` + `with_pulse`: firing `with_stop` must reach `opts.checkpoint()`
    //    inside the metric even when an uncancelled `with_pulse` is also set!
    struct FlagStop(Arc<AtomicBool>);
    impl enough::Stop for FlagStop {
        fn check(&self) -> Result<(), enough::StopReason> {
            if self.0.load(Ordering::Relaxed) {
                Err(enough::StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
        fn may_stop(&self) -> bool {
            true
        }
    }
    let trip_flag = Arc::new(AtomicBool::new(false));
    let stop_hit = Arc::new(AtomicBool::new(false));
    let rec_stop = FormatRecorder {
        pref: InputFormatPreference::LinearRgbF32Planar,
        observed: Arc::new(std::sync::Mutex::new(Vec::new())),
        trip_stop_in_warm: Some(Arc::clone(&trip_flag)),
        check_stop_hit: Arc::clone(&stop_hit),
    };
    let flag_stop = FlagStop(trip_flag);
    let live_pulse = &how_far::NoPulse;
    let cancel_err = enc_p8
        .encode_planar_with_psy_request(
            &view_yuv420_u8(&y, &u, &v, w, h),
            PsyRdoRequest::new(&PsyRdoConfig::new().with_iterations(1))
                .with_primary(&rec_stop)
                .with_pulse(live_pulse)
                .with_stop(&flag_stop),
        )
        .unwrap_err();
    assert!(
        matches!(cancel_err.error(), EncodeError::Cancelled(_)),
        "combined stop + pulse must cancel cleanly, got: {:?}",
        cancel_err.error()
    );
    assert!(
        stop_hit.load(Ordering::Relaxed),
        "with_stop must reach metric opts.checkpoint() even when with_pulse is set"
    );

    // 4. Tier 3 veto enforcement: if Tier 3 worsens the veto metric past `veto_tolerance = 0.0`,
    //    Tier 3 changes must be rejected and `veto_final_loss <= veto_baseline_loss`.
    struct AntiContrastVeto;
    struct AntiContrastPrep;
    impl Metric for AntiContrastVeto {
        type Output = ExactOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.anti_contrast_veto", implementation!(1))
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for AntiContrastVeto {
        type Prepared = AntiContrastPrep;
        fn warm_reference(
            &self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<AntiContrastPrep> {
            Ok(AntiContrastPrep)
        }
    }
    impl WarmReference for AntiContrastPrep {
        type Output = ExactOut;
        fn evaluate(&mut self, c: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<ExactOut> {
            // Moves opposite to ExactContrastMetric (penalizes higher contrast!).
            Ok(ExactOut(
                (20_000.0 - contrast_loss(&grab_native(c))).max(0.0),
            ))
        }
    }

    let primary_t2 = MockMetric::new(MockMode::DensityLinearMean);
    let patch_t3 = ExactContrastMetric { staged: true };
    let veto_cfg = PsyRdoConfig::new()
        .with_iterations(1)
        .with_recon_format(PsyReconFormat::LinearRgbF32Planar)
        .with_patch_recon_format(PsyReconFormat::NativePlanar)
        .with_veto_recon_format(PsyReconFormat::NativePlanar)
        .with_rate_weight(0.0)
        .with_veto_tolerance(0.0);
    let out_veto = enc_odd
        .encode_planar_with_psy_request(
            &odd_view,
            PsyRdoRequest::new(&veto_cfg)
                .with_primary(&primary_t2)
                .with_patch_metric(&patch_t3)
                .with_veto(&AntiContrastVeto),
        )
        .unwrap();
    let vbase = out_veto.stats().veto_baseline_loss().unwrap();
    let vfin = out_veto.stats().veto_final_loss().unwrap();
    assert!(
        vfin <= vbase + 1e-12,
        "Tier 3 must not silently violate veto_tolerance: baseline={vbase} final={vfin} rejections={}",
        out_veto.stats().veto_rejections()
    );
    assert!(
        out_veto.stats().veto_rejections() >= 1,
        "Tier 3 veto violation must increment veto_rejections and fall back cleanly"
    );
    // 5. Tier 2 with iterations > 1 on a metric emitting no spatial map must fail with NoMap.
    let no_map_err = enc_p8
        .encode_planar_with_psy(
            &view_yuv420_u8(&y, &u, &v, w, h),
            &rec_p3,
            &PsyRdoConfig::new().with_iterations(2),
        )
        .unwrap_err();
    assert!(
        matches!(no_map_err.error(), EncodeError::Metric(me) if me.kind() == ErrorKind::NoMap),
        "Tier 2 with iterations > 1 on map-less metric must fail with NoMap, got: {:?}",
        no_map_err.error()
    );

    // 6. cdef_bits 0 -> 1 rollback at rate_weight=1.0 on tiny relative gain must
    //    produce the exact plain-encode bitstream and exact decoded final_loss.
    let enc_p8_plain = enc_p8
        .encode_planar(&view_yuv420_u8(&y, &u, &v, w, h))
        .unwrap();
    let out_p8_rb = enc_p8
        .encode_planar_with_patch_rdo(
            &view_yuv420_u8(&y, &u, &v, w, h),
            &ExactContrastMetric { staged: true },
            &PsyRdoConfig::new()
                .with_recon_format(PsyReconFormat::NativePlanar)
                .with_rate_weight(1.0)
                .with_patch_lr_rdo(false),
        )
        .unwrap();
    assert_eq!(out_p8_rb.stats().cdef_blocks_changed(), 0);
    assert_eq!(
        out_p8_rb.data(),
        enc_p8_plain.data(),
        "rolled-back cdef_bits 0->1 must match plain encode bytes exactly"
    );
    let p8_truth = contrast_loss(&decode_native_rav1d(out_p8_rb.data(), false));
    assert!(
        (out_p8_rb.stats().final_loss() - p8_truth).abs() < 1e-9,
        "rolled-back cdef_bits 0->1 final_loss must match decoded output"
    );

    // 7. PQ (CICP 16) tags DiffuseWhite::BT2408 & scales linear samples to 1.0 == 203 nits,
    //    refuses SrgbU8Packed; HLG (CICP 18) refuses RGB recon formats and succeeds on NativePlanar.
    type HdrLog = Arc<std::sync::Mutex<Vec<(Option<zenpixels::DiffuseWhite>, f32)>>>;
    #[derive(Clone)]
    struct HdrInspector {
        seen: HdrLog,
    }
    struct HdrPrep {
        seen: HdrLog,
    }
    impl Metric for HdrInspector {
        type Output = ExactOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.hdr_inspector", implementation!(1))
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<ExactOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for HdrInspector {
        type Prepared = HdrPrep;
        fn warm_reference(&self, r: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<HdrPrep> {
            let (dw, max_val) = match r {
                FrameView::Planar(pv) => {
                    let dw = pv.color().and_then(|c| c.diffuse_white());
                    let p0 = &pv.planes()[0];
                    let mx = if p0.format().sample() == SampleType::F32 {
                        (0..pv.height())
                            .flat_map(|row| {
                                p0.row(row)
                                    .as_chunks::<4>()
                                    .0
                                    .iter()
                                    .map(|&b| f32::from_ne_bytes(b))
                            })
                            .fold(0.0f32, f32::max)
                    } else {
                        0.0
                    };
                    (dw, mx)
                }
                FrameView::Packed(pv) => {
                    let dw = pv.format().color().diffuse_white();
                    let mx = (0..pv.height())
                        .flat_map(|row| {
                            pv.row(row)
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|&b| f32::from_ne_bytes(b))
                        })
                        .fold(0.0f32, f32::max);
                    (dw, mx)
                }
                _ => (None, 0.0),
            };
            self.seen.lock().unwrap().push((dw, max_val));
            Ok(HdrPrep {
                seen: Arc::clone(&self.seen),
            })
        }
    }
    impl WarmReference for HdrPrep {
        type Output = ExactOut;
        fn evaluate(&mut self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<ExactOut> {
            let _ = &self.seen;
            Ok(ExactOut(1.0))
        }
    }

    let (pq_w, pq_h) = (64usize, 64usize);
    let pq_y10: Vec<u16> = vec![940u16; pq_w * pq_h]; // Peak narrow-range 10-bit PQ (~10,000 nits)
    let pq_uv10: Vec<u16> = vec![512u16; (pq_w / 2) * (pq_h / 2)];
    let view_hdr10 = |cicp: Cicp| {
        let py = PlaneView::from_samples_strided(
            &pq_y10,
            pq_w as u32,
            pq_h as u32,
            SampleStride(pq_w),
            PlaneFormat::new(PlaneRole::Y, SampleType::U16)
                .try_with_packing(BitPacking::U10_LSB)
                .unwrap(),
        )
        .unwrap();
        let pu = PlaneView::from_samples_strided(
            &pq_uv10,
            (pq_w / 2) as u32,
            (pq_h / 2) as u32,
            SampleStride(pq_w / 2),
            PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
                .try_with_packing(BitPacking::U10_LSB)
                .unwrap()
                .with_subsampling(2, 2),
        )
        .unwrap();
        let pv = PlaneView::from_samples_strided(
            &pq_uv10,
            (pq_w / 2) as u32,
            (pq_h / 2) as u32,
            SampleStride(pq_w / 2),
            PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
                .try_with_packing(BitPacking::U10_LSB)
                .unwrap()
                .with_subsampling(2, 2),
        )
        .unwrap();
        let mut plan = PlanarView::new(pq_w as u32, pq_h as u32, &[py, pu, pv]).unwrap();
        let id = Cicp::new(
            cicp.color_primaries,
            cicp.transfer_characteristics,
            0,
            false,
        );
        if let Ok(cs) = id.to_color_space(AlphaMode::None) {
            plan = plan.with_color(cs);
        }
        plan.with_matrix_coefficients(cicp.matrix())
            .with_range_override(SignalRange::Narrow)
    };
    let enc_hdr10 = AvifEncoder::new()
        .with_bit_depth(10)
        .with_speed(NativePreset::new(8).unwrap())
        .with_quality(45.0)
        .with_num_threads(Some(1));
    let pq_cicp = Cicp::new(9, 16, 9, false);
    let hlg_cicp = Cicp::new(9, 18, 9, false);

    // PQ planar & packed both carry DiffuseWhite::BT2408 and peak ~49.26 (10000/203).
    for fmt in [
        PsyReconFormat::LinearRgbF32Planar,
        PsyReconFormat::LinearRgbF32Packed,
    ] {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let insp = HdrInspector {
            seen: Arc::clone(&seen),
        };
        enc_hdr10
            .encode_planar_with_psy(
                &view_hdr10(pq_cicp),
                &insp,
                &PsyRdoConfig::new()
                    .with_iterations(1)
                    .with_recon_format(fmt),
            )
            .unwrap();
        let got = seen.lock().unwrap();
        assert_eq!(got[0].0, Some(zenpixels::DiffuseWhite::BT2408));
        assert!(
            (got[0].1 - (10_000.0 / 203.0)).abs() < 0.5,
            "PQ peak linear value must scale by 10000/203 (~49.26), got {}",
            got[0].1
        );
    }

    // PQ + SrgbU8Packed refused.
    let pq_srgb_err = enc_hdr10
        .encode_planar_with_psy(
            &view_hdr10(pq_cicp),
            &HdrInspector {
                seen: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_recon_format(PsyReconFormat::SrgbU8Packed),
        )
        .unwrap_err();
    assert!(matches!(
        pq_srgb_err.error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("PQ")
    ));

    // HLG + Auto/Linear/SrgbU8 refused; HLG + NativePlanar succeeds.
    for fmt in [
        PsyReconFormat::Auto,
        PsyReconFormat::LinearRgbF32Planar,
        PsyReconFormat::LinearRgbF32Packed,
        PsyReconFormat::SrgbU8Packed,
    ] {
        let hlg_err = enc_hdr10
            .encode_planar_with_psy(
                &view_hdr10(hlg_cicp),
                &HdrInspector {
                    seen: Arc::new(std::sync::Mutex::new(Vec::new())),
                },
                &PsyRdoConfig::new()
                    .with_iterations(1)
                    .with_recon_format(fmt),
            )
            .unwrap_err();
        assert!(matches!(
            hlg_err.error(),
            EncodeError::UnsupportedConfig(msg) if msg.contains("HLG")
        ));
    }
    enc_hdr10
        .encode_planar_with_psy(
            &view_hdr10(hlg_cicp),
            &HdrInspector {
                seen: Arc::new(std::sync::Mutex::new(Vec::new())),
            },
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_recon_format(PsyReconFormat::NativePlanar),
        )
        .unwrap();

    // Unlisted CICP transfer (e.g. 9 = Log100) and matrix (e.g. 8 = YCgCo, 10 = BT.2020 CL)
    // refuse on RGB recon formats and succeed on NativePlanar.
    for bad_cicp in [
        Cicp::new(9, 9, 9, false),
        Cicp::new(9, 13, 8, false),
        Cicp::new(9, 13, 10, false),
    ] {
        let err = enc_hdr10
            .encode_planar_with_psy(
                &view_hdr10(bad_cicp),
                &HdrInspector {
                    seen: Arc::new(std::sync::Mutex::new(Vec::new())),
                },
                &PsyRdoConfig::new()
                    .with_iterations(1)
                    .with_recon_format(PsyReconFormat::LinearRgbF32Planar),
            )
            .unwrap_err();
        assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
        enc_hdr10
            .encode_planar_with_psy(
                &view_hdr10(bad_cicp),
                &HdrInspector {
                    seen: Arc::new(std::sync::Mutex::new(Vec::new())),
                },
                &PsyRdoConfig::new()
                    .with_iterations(1)
                    .with_recon_format(PsyReconFormat::NativePlanar),
            )
            .unwrap();
    }
}
