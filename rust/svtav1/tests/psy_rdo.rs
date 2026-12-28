//! Integration tests for `zenpsy-api` perceptual RDO (Tiers 1, 2, and 3).
//!
//! Uses deterministic in-memory `zenpsy-api` mock metrics, `PrecomputedCues`,
//! and an incremental `PatchSession` implementation to verify:
//! - Policy/config refusals (`SvtParity`, lossless QP 0, bad knobs, cancellation)
//! - Tier 1 zero-extra-pass cue & semantic-region steering
//! - Tier 2 outer loop across `Density` vs `AdditiveShare`, `LinearEnergy` vs
//!   `Psychophysical`, `Mean` / `Lp` / `Max` pooling, `probe_preset`, fixed-point
//!   early stop, cue-weighted maps, heterogeneous veto rejection, and 8/10/12-bit
//!   4:2:0 / 4:4:4 / monochrome inputs
//! - Tier 3 incremental `PatchSession` CDEF + Wiener LR refinement
//! - Independent normative decode of every emitted AV1 bitstream via `rav1d-safe`.

#![cfg(feature = "zenpsy")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use zenav1_svt::avif::{
    AvifEncoder, ChromaSubsampling, EncodeError, EncodingPolicy, NativePreset, SvtReference,
    SvtTune,
};
use zenav1_svt::psy_rdo::{PsyRdoConfig, PsyRdoRequest, PsyReconFormat, PsySteeringPolicy};
use zenav1_svt::zenpixels::{
    BitPacking, ChromaSiting, PixelRect, PlanarView, PlaneFormat, PlaneRole, PlaneView,
    SampleStride, SampleType, SignalRange,
};
use zenav1_svt::zenpsy_api::cues::{
    CueScale, CueSpec, PrecomputedCues, RegionKind, SemanticRegion,
};
use zenav1_svt::zenpsy_api::{
    Direction, ErrorKind, EvalOpts, Evaluation, EvaluationRef, FrameView, InputFormatPreference,
    MapGrid, MapNormalization, MapView, Metric, MetricError, MetricId, MetricResult, PatchDecision,
    PatchSession, PreparePatchSession, PrepareReference, Score, ScoreScale, ScoreSpec,
    SpatialPooling, StageDecision, StagedPatchSession, WarmReference, fail, implementation,
};

// ============================================================================
// Independent AV1 decode helper (rav1d-safe)
// ============================================================================

fn decode_av1_with_rav1d(obu: &[u8]) -> (usize, usize, u8) {
    let mut decoder = rav1d_safe::Decoder::new().expect("rav1d-safe init");
    let frame = match decoder.decode(obu).expect("rav1d-safe decode") {
        Some(f) => f,
        None => decoder
            .flush()
            .expect("rav1d-safe flush")
            .into_iter()
            .next()
            .expect("rav1d-safe produced a frame"),
    };
    (
        frame.width() as usize,
        frame.height() as usize,
        frame.bit_depth(),
    )
}

// ============================================================================
// Synthetic test images (asymmetric complexity so spatial RDO has real work)
// ============================================================================

/// 128x128 YUV 4:2:0 image: left half smooth gradient, right half high-contrast
/// textured edges + fine stripes so spatial error is strongly non-uniform.
fn make_asymmetric_yuv420_u8(w: u32, h: u32) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (wu, hu) = (w as usize, h as usize);
    let (cw, ch) = (wu.div_ceil(2), hu.div_ceil(2));
    let mut y = vec![0u8; wu * hu];
    let mut u = vec![128u8; cw * ch];
    let mut v = vec![128u8; cw * ch];
    for r in 0..hu {
        for c in 0..wu {
            let val = if c < wu / 2 {
                // Smooth low-frequency ramp
                64 + ((r * 80) / hu) as u8 + ((c * 40) / wu) as u8
            } else {
                // High-contrast mixed frequency pattern (edges + checkerboard + stripes)
                let wave = (((c * 3 + r * 5) % 17) as i32 - 8) * 11;
                let edge = if ((c / 7) + (r / 9)) % 2 == 0 {
                    45
                } else {
                    -45
                };
                (128 + wave + edge).clamp(16, 235) as u8
            };
            y[r * wu + c] = val;
        }
    }
    for r in 0..ch {
        for c in 0..cw {
            u[r * cw + c] = (100 + ((c * 56) / cw.max(1)) as u8).clamp(16, 240);
            v[r * cw + c] = (156 - ((r * 56) / ch.max(1)) as u8).clamp(16, 240);
        }
    }
    (y, u, v)
}

fn make_asymmetric_yuv444_u8(w: u32, h: u32) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (wu, hu) = (w as usize, h as usize);
    let mut y = vec![0u8; wu * hu];
    let mut u = vec![128u8; wu * hu];
    let mut v = vec![128u8; wu * hu];
    for r in 0..hu {
        for c in 0..wu {
            y[r * wu + c] = if c < wu / 2 {
                80 + ((r * 60) / hu) as u8
            } else {
                if ((c / 5) ^ (r / 5)) & 1 == 0 {
                    195
                } else {
                    55
                }
            };
            u[r * wu + c] = (110 + ((c * 36) / wu) as u8).clamp(16, 240);
            v[r * wu + c] = (146 - ((r * 36) / hu) as u8).clamp(16, 240);
        }
    }
    (y, u, v)
}

fn make_asymmetric_yuv420_hbd(w: u32, h: u32, bd: u8) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
    let shift = bd - 8;
    let (y8, u8_p, v8_p) = make_asymmetric_yuv420_u8(w, h);
    (
        y8.into_iter().map(|p| u16::from(p) << shift).collect(),
        u8_p.into_iter().map(|p| u16::from(p) << shift).collect(),
        v8_p.into_iter().map(|p| u16::from(p) << shift).collect(),
    )
}

fn view_yuv420_u8<'a>(y: &'a [u8], u: &'a [u8], v: &'a [u8], w: u32, h: u32) -> PlanarView<'a> {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let py =
        PlaneView::from_bytes(y, w, h, PlaneFormat::new(PlaneRole::Y, SampleType::U8)).unwrap();
    let pcb = PlaneView::from_bytes(
        u,
        cw,
        ch,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    let pcr = PlaneView::from_bytes(
        v,
        cw,
        ch,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    PlanarView::new(w, h, &[py, pcb, pcr])
        .unwrap()
        .with_chroma_siting(ChromaSiting::Left)
        .with_range_override(SignalRange::Narrow)
}

fn view_yuv444_u8<'a>(y: &'a [u8], u: &'a [u8], v: &'a [u8], w: u32, h: u32) -> PlanarView<'a> {
    let py =
        PlaneView::from_bytes(y, w, h, PlaneFormat::new(PlaneRole::Y, SampleType::U8)).unwrap();
    let pcb =
        PlaneView::from_bytes(u, w, h, PlaneFormat::new(PlaneRole::Cb, SampleType::U8)).unwrap();
    let pcr =
        PlaneView::from_bytes(v, w, h, PlaneFormat::new(PlaneRole::Cr, SampleType::U8)).unwrap();
    PlanarView::new(w, h, &[py, pcb, pcr])
        .unwrap()
        .with_range_override(SignalRange::Narrow)
}

fn view_mono_u8<'a>(y: &'a [u8], w: u32, h: u32) -> PlanarView<'a> {
    let py =
        PlaneView::from_bytes(y, w, h, PlaneFormat::new(PlaneRole::Y, SampleType::U8)).unwrap();
    PlanarView::new(w, h, &[py])
        .unwrap()
        .with_range_override(SignalRange::Narrow)
}

fn view_yuv420_hbd<'a>(
    y: &'a [u16],
    u: &'a [u16],
    v: &'a [u16],
    w: u32,
    h: u32,
    bd: u8,
) -> PlanarView<'a> {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let packing = if bd == 12 {
        BitPacking::U12_LSB
    } else {
        BitPacking::U10_LSB
    };
    let py = PlaneView::from_samples_strided(
        y,
        w,
        h,
        SampleStride(w as usize),
        PlaneFormat::new(PlaneRole::Y, SampleType::U16)
            .try_with_packing(packing)
            .unwrap(),
    )
    .unwrap();
    let pcb = PlaneView::from_samples_strided(
        u,
        cw,
        ch,
        SampleStride(cw as usize),
        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(packing)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    let pcr = PlaneView::from_samples_strided(
        v,
        cw,
        ch,
        SampleStride(cw as usize),
        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(packing)
            .unwrap()
            .with_subsampling(2, 2),
    )
    .unwrap();
    PlanarView::new(w, h, &[py, pcb, pcr])
        .unwrap()
        .with_chroma_siting(ChromaSiting::Left)
        .with_range_override(SignalRange::Narrow)
}

// ============================================================================
// Configurable deterministic mock zenpsy-api metric (supports Density,
// AdditiveShare, LinearEnergy, Psychophysical, Mean/Lp/Max, and PatchSession)
// ============================================================================

#[derive(Clone, Copy)]
enum MockMode {
    DensityLinearMean,
    AdditiveSharePsychophysicalLp4,
    DensityMax,
    /// Strongly weights the left half so a veto can be triggered deterministically
    /// when a primary metric steals bits from the left half.
    LeftHalfBiasedVeto,
}

struct MockMetric {
    mode: MockMode,
    patch_probes: Arc<AtomicUsize>,
    patch_commits: Arc<AtomicUsize>,
    patch_sessions_created: Arc<AtomicUsize>,
    patch_resets: Arc<AtomicUsize>,
}

impl MockMetric {
    fn new(mode: MockMode) -> Self {
        Self {
            mode,
            patch_probes: Arc::new(AtomicUsize::new(0)),
            patch_commits: Arc::new(AtomicUsize::new(0)),
            patch_sessions_created: Arc::new(AtomicUsize::new(0)),
            patch_resets: Arc::new(AtomicUsize::new(0)),
        }
    }
}

static SPEC_DENSITY_ENERGY: ScoreSpec = ScoreSpec::new("mock.mse", Direction::Lower)
    .with_perfect(0.0)
    .with_scale(ScoreScale::LinearEnergy);
static SPEC_PSYCHOPHYS: ScoreSpec = ScoreSpec::new("mock.score", Direction::Higher)
    .with_perfect(100.0)
    .with_scale(ScoreScale::Psychophysical);
static SPEC_MAX: ScoreSpec = ScoreSpec::new("mock.max", Direction::Lower)
    .with_perfect(0.0)
    .with_scale(ScoreScale::PerceptualDistance);

static MAP_DENSITY_MEAN: ScoreSpec = ScoreSpec::new("mock.map", Direction::Lower)
    .with_perfect(0.0)
    .with_map_normalization(MapNormalization::Density)
    .with_spatial_pooling(SpatialPooling::Mean);
static MAP_ADDITIVE_LP4: ScoreSpec = ScoreSpec::new("mock.map", Direction::Lower)
    .with_perfect(0.0)
    .with_map_normalization(MapNormalization::AdditiveShare)
    .with_spatial_pooling(SpatialPooling::Lp(4));
static MAP_DENSITY_MAX: ScoreSpec = ScoreSpec::new("mock.map", Direction::Lower)
    .with_perfect(0.0)
    .with_map_normalization(MapNormalization::Density)
    .with_spatial_pooling(SpatialPooling::Max);

struct MockOutput {
    mode: MockMode,
    energy: f64,
    peak: f64,
    map: Option<(Vec<f32>, u32, u32)>,
}

impl Evaluation for MockOutput {
    fn scores(&self) -> impl Iterator<Item = Score<'_>> {
        let s = match self.mode {
            MockMode::DensityLinearMean | MockMode::LeftHalfBiasedVeto => {
                Score::new(&SPEC_DENSITY_ENERGY, self.energy)
            }
            MockMode::AdditiveSharePsychophysicalLp4 => {
                // Concave psychophysical score: 100 - 10 * sqrt(energy)
                Score::new(
                    &SPEC_PSYCHOPHYS,
                    (100.0 - 10.0 * self.energy.sqrt()).max(-100.0),
                )
            }
            MockMode::DensityMax => Score::new(&SPEC_MAX, self.peak),
        };
        core::iter::once(s)
    }

    fn maps(&self) -> impl Iterator<Item = MapView<'_>> {
        let spec = match self.mode {
            MockMode::DensityLinearMean | MockMode::LeftHalfBiasedVeto => &MAP_DENSITY_MEAN,
            MockMode::AdditiveSharePsychophysicalLp4 => &MAP_ADDITIVE_LP4,
            MockMode::DensityMax => &MAP_DENSITY_MAX,
        };
        self.map
            .as_ref()
            .map(|(v, w, h)| MapView::from_f32(spec, v, *w, *h).unwrap())
            .into_iter()
    }
}

struct MockPrepared {
    mode: MockMode,
    w: u32,
    h: u32,
    /// Normalized 3-channel f32 pixels in `[0, 1]` (or luma-replicated for mono).
    ref_rgb: Vec<[f32; 3]>,
    patch_probes: Arc<AtomicUsize>,
    patch_commits: Arc<AtomicUsize>,
    patch_sessions_created: Arc<AtomicUsize>,
    patch_resets: Arc<AtomicUsize>,
}

fn extract_rgb_f32(frame: &FrameView<'_>) -> MetricResult<(u32, u32, Vec<[f32; 3]>)> {
    match frame {
        FrameView::Packed(p) => {
            let (w, h) = (p.width(), p.height());
            let mut out = Vec::with_capacity((w * h) as usize);
            if p.format().layout().sample() == SampleType::F32 {
                for y in 0..h {
                    let row = p
                        .row_as::<f32>(y)
                        .map_err(|_| whereat::at(MetricError::new(ErrorKind::UnsupportedInput)))?;
                    for x in 0..w as usize {
                        out.push([row[x * 3], row[x * 3 + 1], row[x * 3 + 2]]);
                    }
                }
            } else if p.format().layout().sample() == SampleType::U8 {
                for y in 0..h {
                    let row = p.row(y);
                    for x in 0..w as usize {
                        out.push([
                            f32::from(row[x * 3]) / 255.0,
                            f32::from(row[x * 3 + 1]) / 255.0,
                            f32::from(row[x * 3 + 2]) / 255.0,
                        ]);
                    }
                }
            } else {
                return fail(MetricError::new(ErrorKind::UnsupportedInput));
            }
            Ok((w, h, out))
        }
        FrameView::Planar(pv) => {
            let (w, h) = (pv.width(), pv.height());
            let mut out = vec![[0.0f32; 3]; (w * h) as usize];
            if let (Some(pr), Some(pg), Some(pb)) = (
                pv.plane_by_role(PlaneRole::R),
                pv.plane_by_role(PlaneRole::G),
                pv.plane_by_role(PlaneRole::B),
            ) && pr.format().sample() == SampleType::F32
            {
                for y in 0..h {
                    let rr = pr.row_as::<f32>(y).unwrap();
                    let rg = pg.row_as::<f32>(y).unwrap();
                    let rb = pb.row_as::<f32>(y).unwrap();
                    for x in 0..w as usize {
                        out[(y as usize) * (w as usize) + x] = [rr[x], rg[x], rb[x]];
                    }
                }
                return Ok((w, h, out));
            }
            // Native Y / YCbCr u8 or u16: score luma plane.
            let py = pv
                .plane_by_role(PlaneRole::Y)
                .ok_or_else(|| whereat::at(MetricError::new(ErrorKind::UnsupportedInput)))?;
            let max_s = match py.format().sample() {
                SampleType::U8 => 255.0f32,
                SampleType::U16 => {
                    if py.format().packing() == BitPacking::U12_LSB {
                        4095.0f32
                    } else {
                        1023.0f32
                    }
                }
                _ => return fail(MetricError::new(ErrorKind::UnsupportedInput)),
            };
            for y in 0..h {
                let row = py.row(y);
                for x in 0..w as usize {
                    let v = match py.format().sample() {
                        SampleType::U8 => f32::from(row[x]) / max_s,
                        SampleType::U16 => {
                            f32::from(u16::from_ne_bytes([row[x * 2], row[x * 2 + 1]])) / max_s
                        }
                        _ => unreachable!(),
                    };
                    out[(y as usize) * (w as usize) + x] = [v, v, v];
                }
            }
            Ok((w, h, out))
        }
        _ => fail(MetricError::new(ErrorKind::UnsupportedInput)),
    }
}

impl MockPrepared {
    fn pixel_err(&self, x: u32, _y: u32, a: [f32; 3], b: [f32; 3]) -> f64 {
        let d0 = f64::from(a[0] - b[0]);
        let d1 = f64::from(a[1] - b[1]);
        let d2 = f64::from(a[2] - b[2]);
        let mse = (d0 * d0 + d1 * d1 + d2 * d2) / 3.0;
        match self.mode {
            MockMode::LeftHalfBiasedVeto => {
                // Strongly weight the left half so moving bits away from left triggers veto!
                let weight = if x < self.w / 2 { 50.0 } else { 0.1 };
                mse * weight
            }
            _ => mse,
        }
    }

    fn eval_rgb(&self, cand: &[[f32; 3]], want_map: bool) -> MockOutput {
        let n = (self.w * self.h) as usize;
        let mut sum = 0.0f64;
        let mut peak = 0.0f64;
        let mut map = want_map.then(|| Vec::with_capacity(n));
        let inv_n = 1.0 / (n as f64);
        for y in 0..self.h {
            for x in 0..self.w {
                let idx = (y * self.w + x) as usize;
                let e = self.pixel_err(x, y, self.ref_rgb[idx], cand[idx]);
                sum += e;
                if e > peak {
                    peak = e;
                }
                if let Some(m) = map.as_mut() {
                    let cell = match self.mode {
                        MockMode::AdditiveSharePsychophysicalLp4 => (e * inv_n) as f32,
                        _ => e as f32,
                    };
                    m.push(cell);
                }
            }
        }
        MockOutput {
            mode: self.mode,
            energy: sum * inv_n,
            peak: peak.sqrt(),
            map: map.map(|v| (v, self.w, self.h)),
        }
    }
}

impl Metric for MockMetric {
    type Output = MockOutput;
    fn id(&self) -> MetricId {
        MetricId::new("mock.psy", implementation!(1))
    }
    fn primary_map_key(&self) -> Option<&str> {
        Some("mock.map")
    }
    fn evaluate(
        &mut self,
        reference: &FrameView<'_>,
        candidate: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        self.warm_reference(reference, opts)?
            .evaluate(candidate, opts)
    }
}

impl PrepareReference for MockMetric {
    type Prepared = MockPrepared;
    fn warm_reference(
        &self,
        reference: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Prepared> {
        opts.checkpoint()?;
        let (w, h, ref_rgb) = extract_rgb_f32(reference)?;
        Ok(MockPrepared {
            mode: self.mode,
            w,
            h,
            ref_rgb,
            patch_probes: Arc::clone(&self.patch_probes),
            patch_commits: Arc::clone(&self.patch_commits),
            patch_sessions_created: Arc::clone(&self.patch_sessions_created),
            patch_resets: Arc::clone(&self.patch_resets),
        })
    }
}

impl WarmReference for MockPrepared {
    type Output = MockOutput;
    fn is_deterministic(&self) -> bool {
        true
    }
    fn evaluate(
        &mut self,
        candidate: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<MockOutput> {
        opts.checkpoint()?;
        let (w, h, cand) = extract_rgb_f32(candidate)?;
        if (w, h) != (self.w, self.h) {
            return fail(MetricError::new(ErrorKind::DimensionMismatch));
        }
        Ok(self.eval_rgb(&cand, opts.diagnostics()))
    }
}

struct MockPatchSession<'a> {
    parent: &'a MockPrepared,
    cand_rgb: Vec<[f32; 3]>,
    sum_err: f64,
}

impl<'a> MockPatchSession<'a> {
    fn current_output(&self) -> MockOutput {
        let n = (self.parent.w * self.parent.h) as f64;
        MockOutput {
            mode: self.parent.mode,
            energy: self.sum_err / n,
            peak: 0.0,
            map: None,
        }
    }

    fn delta_for_patch(&self, region: PixelRect, patch_rgb: &[[f32; 3]]) -> f64 {
        let mut delta = 0.0f64;
        for dy in 0..region.height {
            let py = region.y + dy;
            for dx in 0..region.width {
                let px = region.x + dx;
                let fidx = (py * self.parent.w + px) as usize;
                let pidx = (dy * region.width + dx) as usize;
                let old_e =
                    self.parent
                        .pixel_err(px, py, self.parent.ref_rgb[fidx], self.cand_rgb[fidx]);
                let new_e =
                    self.parent
                        .pixel_err(px, py, self.parent.ref_rgb[fidx], patch_rgb[pidx]);
                delta += new_e - old_e;
            }
        }
        delta
    }
}

impl PreparePatchSession for MockPrepared {
    type Session<'a> = MockPatchSession<'a>;

    fn warm_patch_session<'a>(
        &'a self,
        baseline: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Session<'a>> {
        opts.checkpoint()?;
        let (w, h, cand_rgb) = extract_rgb_f32(baseline)?;
        if (w, h) != (self.w, self.h) {
            return fail(MetricError::new(ErrorKind::DimensionMismatch));
        }
        self.patch_sessions_created.fetch_add(1, Ordering::Relaxed);
        let mut sum_err = 0.0f64;
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                sum_err += self.pixel_err(x, y, self.ref_rgb[idx], cand_rgb[idx]);
            }
        }
        Ok(MockPatchSession {
            parent: self,
            cand_rgb,
            sum_err,
        })
    }
}

impl PatchSession for MockPatchSession<'_> {
    type Output = MockOutput;

    fn is_deterministic(&self) -> bool {
        true
    }

    fn with_current(
        &self,
        consumer: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
    ) -> MetricResult<()> {
        let out = self.current_output();
        consumer(&EvaluationRef::new(&out))
    }

    fn reset_candidate(
        &mut self,
        baseline: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        opts.checkpoint()?;
        let (w, h, cand_rgb) = extract_rgb_f32(baseline)?;
        if (w, h) != (self.parent.w, self.parent.h) {
            return fail(MetricError::new(ErrorKind::DimensionMismatch));
        }
        self.parent.patch_resets.fetch_add(1, Ordering::Relaxed);
        self.cand_rgb = cand_rgb;
        self.sum_err = 0.0;
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                self.sum_err +=
                    self.parent
                        .pixel_err(x, y, self.parent.ref_rgb[idx], self.cand_rgb[idx]);
            }
        }
        Ok(self.current_output())
    }

    fn probe_patch(
        &mut self,
        region: PixelRect,
        patch: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        opts.checkpoint()?;
        self.parent.patch_probes.fetch_add(1, Ordering::Relaxed);
        let (_, _, patch_rgb) = extract_rgb_f32(patch)?;
        let delta = self.delta_for_patch(region, &patch_rgb);
        let n = (self.parent.w * self.parent.h) as f64;
        Ok(MockOutput {
            mode: self.parent.mode,
            energy: (self.sum_err + delta).max(0.0) / n,
            peak: 0.0,
            map: None,
        })
    }

    fn apply_patch(
        &mut self,
        region: PixelRect,
        patch: &FrameView<'_>,
        opts: EvalOpts<'_>,
    ) -> MetricResult<Self::Output> {
        opts.checkpoint()?;
        self.parent.patch_commits.fetch_add(1, Ordering::Relaxed);
        let (_, _, patch_rgb) = extract_rgb_f32(patch)?;
        let delta = self.delta_for_patch(region, &patch_rgb);
        self.sum_err = (self.sum_err + delta).max(0.0);
        for dy in 0..region.height {
            let py = region.y + dy;
            for dx in 0..region.width {
                let px = region.x + dx;
                let fidx = (py * self.parent.w + px) as usize;
                let pidx = (dy * region.width + dx) as usize;
                self.cand_rgb[fidx] = patch_rgb[pidx];
            }
        }
        Ok(self.current_output())
    }
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn refusals_parity_lossless_bad_config_and_cancel() {
    let (y, u, v) = make_asymmetric_yuv420_u8(64, 64);
    let view = view_yuv420_u8(&y, &u, &v, 64, 64);
    let metric = MockMetric::new(MockMode::DensityLinearMean);
    let cfg = PsyRdoConfig::new().with_iterations(2);

    // 1. SvtParity must refuse all zenpsy entry points.
    let parity_enc = AvifEncoder::new()
        .with_quality(55.0)
        .with_speed(NativePreset::new(8).unwrap())
        .with_policy(EncodingPolicy::SvtParity(SvtReference::Mainline431));
    assert!(matches!(
        parity_enc.encode_planar_with_psy(&view, &metric, &cfg).unwrap_err().error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("SvtParity")
    ));
    let cues = PrecomputedCues::new(64, 64);
    assert!(matches!(
        parity_enc.encode_planar_with_cues(&view, &cues, &cfg).unwrap_err().error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("SvtParity")
    ));
    assert!(matches!(
        parity_enc.encode_planar_with_patch_rdo(&view, &metric, &cfg).unwrap_err().error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("SvtParity")
    ));

    // 2. Lossless (QP 0) refused.
    let lossless_enc = AvifEncoder::new()
        .with_lossless(true)
        .with_speed(NativePreset::new(8).unwrap());
    assert!(matches!(
        lossless_enc.encode_planar_with_psy(&view, &metric, &cfg).unwrap_err().error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("lossy")
    ));

    // 3. Invalid PsyRdoConfig refused.
    let ok_enc = AvifEncoder::new()
        .with_quality(55.0)
        .with_speed(NativePreset::new(8).unwrap());
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy(&view, &metric, &PsyRdoConfig::new().with_iterations(0))
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy(&view, &metric, &PsyRdoConfig::new().with_delta_q_res(3))
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));

    // 4. Pre-cancelled Stop returns EncodeError::Cancelled.
    struct AlwaysCancelled;
    impl zenav1_svt::enough::Stop for AlwaysCancelled {
        fn check(&self) -> Result<(), zenav1_svt::enough::StopReason> {
            Err(zenav1_svt::enough::StopReason::Cancelled)
        }
    }
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy_request(
                &view,
                PsyRdoRequest::new(&cfg)
                    .with_primary(&metric)
                    .with_stop(&AlwaysCancelled),
            )
            .unwrap_err()
            .error(),
        EncodeError::Cancelled(_)
    ));

    // 5. Empty PsyRdoRequest (no cues, primary, or patch metric) is refused.
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy_request(&view, PsyRdoRequest::new(&cfg))
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));

    // 6. Veto without Tier 2 outer loop (cues-only or patch-only, even with default iterations == 3) is refused.
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy_request(
                &view,
                PsyRdoRequest::new(&cfg).with_cues(&cues).with_veto(&metric),
            )
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));
    assert!(matches!(
        ok_enc
            .encode_planar_with_psy_request(
                &view,
                PsyRdoRequest::new(&cfg)
                    .with_patch_metric(&metric)
                    .with_veto(&metric),
            )
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));
}

#[test]
fn tier1_precomputed_cues_and_regions_steer_single_pass_and_decode() {
    let (w, h) = (128, 128);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    // 16x16 saliency map: right half 1.0, left half 0.05, plus a face box on right.
    let mut sal = vec![0.05f32; 16 * 16];
    for r in 0..16 {
        for c in 8..16 {
            sal[r * 16 + c] = 1.0;
        }
    }
    let grid = MapGrid::new(w, h).unwrap().with_cells(0, 0, 8, 8).unwrap();
    let spec = CueSpec::new(zenav1_svt::zenpsy_api::cues::CueKind::Saliency)
        .with_scale(CueScale::UnitInterval);
    let face = SemanticRegion::from_unit(RegionKind::Face, [0.55, 0.20, 0.90, 0.80], 0.95)
        .with_core_unit([0.65, 0.35, 0.80, 0.65]);
    let cues = PrecomputedCues::new(w, h)
        .with_cue_f32(spec, 16, 16, grid, sal)
        .unwrap()
        .with_regions(vec![face]);

    let enc = AvifEncoder::new()
        .with_quality(50.0)
        .with_speed(NativePreset::new(8).unwrap());
    let plain = enc.encode_planar(&view).unwrap();
    let steered = enc
        .encode_planar_with_cues(
            &view,
            &cues,
            &PsyRdoConfig::new()
                .with_cue_weight(0.85)
                .with_sb_q_strength(1.0),
        )
        .unwrap();

    assert_ne!(
        plain.data(),
        steered.data(),
        "Tier 1 saliency + face cue must change encoded AV1 bitstream"
    );
    let (dw, dh, dbd) = decode_av1_with_rav1d(steered.data());
    assert_eq!((dw, dh, dbd), (w as usize, h as usize, 8));
}

#[test]
fn tier2_iterative_density_additive_max_probe_preset_and_early_stop() {
    let (w, h) = (128, 128);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    let enc = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(8).unwrap())
        .with_tune(SvtTune::Iq);

    // 1. Density + LinearEnergy + Mean (LinearRgbF32Packed)
    let m_density = MockMetric::new(MockMode::DensityLinearMean);
    let cfg_density = PsyRdoConfig::new()
        .with_iterations(3)
        .with_recon_format(PsyReconFormat::LinearRgbF32Packed);
    let out_density = enc
        .encode_planar_with_psy(&view, &m_density, &cfg_density)
        .unwrap();
    assert!(out_density.stats().iterations_run() >= 2);
    assert!(
        out_density.stats().sb_qindex_min() < out_density.stats().sb_qindex_max(),
        "asymmetric image should spread per-SB qindexes: {:?}",
        out_density.stats()
    );
    assert!(out_density.stats().final_loss() <= out_density.stats().baseline_loss() + 1e-12);
    assert_eq!(decode_av1_with_rav1d(out_density.data()), (128, 128, 8));

    // 2. AdditiveShare + Psychophysical + Lp(4) (LinearRgbF32Planar)
    let m_add = MockMetric::new(MockMode::AdditiveSharePsychophysicalLp4);
    let cfg_add = PsyRdoConfig::new()
        .with_iterations(3)
        .with_recon_format(PsyReconFormat::LinearRgbF32Planar);
    let out_add = enc.encode_planar_with_psy(&view, &m_add, &cfg_add).unwrap();
    assert!(out_add.stats().sb_qindex_min() < out_add.stats().sb_qindex_max());
    assert_eq!(decode_av1_with_rav1d(out_add.data()), (128, 128, 8));

    // 3. Max pooling (Butteraugli policy, SrgbU8Packed)
    let m_max = MockMetric::new(MockMode::DensityMax);
    let cfg_max = PsyRdoConfig::new()
        .with_iterations(2)
        .with_policy(PsySteeringPolicy::Butteraugli)
        .with_recon_format(PsyReconFormat::SrgbU8Packed);
    let out_max = enc.encode_planar_with_psy(&view, &m_max, &cfg_max).unwrap();
    assert_eq!(decode_av1_with_rav1d(out_max.data()), (128, 128, 8));

    // 4. Fast probe_preset (M9 probes -> M7 final encode)
    let enc_m7 = AvifEncoder::new()
        .with_quality(50.0)
        .with_speed(NativePreset::new(7).unwrap());
    let cfg_fast_probe = PsyRdoConfig::new()
        .with_iterations(2)
        .with_probe_preset(Some(NativePreset::new(9).unwrap()));
    let out_fp = enc_m7
        .encode_planar_with_psy(&view, &m_density, &cfg_fast_probe)
        .unwrap();
    assert!(out_fp.stats().final_loss().is_finite());
    assert_eq!(decode_av1_with_rav1d(out_fp.data()), (128, 128, 8));

    // 5. Fixed-point early stop on uniform input (zero spatial spread -> stops at iter 1)
    let uy = vec![128u8; 64 * 64];
    let uu = vec![128u8; 32 * 32];
    let uv = vec![128u8; 32 * 32];
    let uview = view_yuv420_u8(&uy, &uu, &uv, 64, 64);
    let out_early = enc
        .encode_planar_with_psy(&uview, &m_density, &PsyRdoConfig::new().with_iterations(6))
        .unwrap();
    assert!(out_early.stats().early_stopped());
    assert_eq!(out_early.stats().iterations_run(), 1);
    assert_eq!(decode_av1_with_rav1d(out_early.data()), (64, 64, 8));
}

#[test]
fn tier2_heterogeneous_veto_and_cues_composition() {
    let (w, h) = (128, 128);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    let enc = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(8).unwrap());
    let primary = MockMetric::new(MockMode::DensityLinearMean);
    let veto = MockMetric::new(MockMode::LeftHalfBiasedVeto);
    let cfg = PsyRdoConfig::new()
        .with_iterations(4)
        .with_sb_q_strength(1.2)
        .with_veto_tolerance(0.0);

    let out = enc
        .encode_planar_with_psy_request(
            &view,
            PsyRdoRequest::new(&cfg)
                .with_primary(&primary)
                .with_veto(&veto),
        )
        .unwrap();
    let st = out.stats();
    assert!(st.veto_baseline_loss().is_some());
    assert!(st.veto_final_loss().is_some());
    assert!(
        st.veto_final_loss().unwrap() <= st.veto_baseline_loss().unwrap() + 1e-12,
        "veto must prevent final regression: {st:?}"
    );
    assert_eq!(decode_av1_with_rav1d(out.data()), (128, 128, 8));

    // Tier 1 + Tier 2 combined (encode_planar_with_psy_cues)
    let sal = vec![0.5f32; 8 * 8];
    let grid = MapGrid::new(w, h)
        .unwrap()
        .with_cells(0, 0, 16, 16)
        .unwrap();
    let spec = CueSpec::new(zenav1_svt::zenpsy_api::cues::CueKind::Saliency);
    let cues = PrecomputedCues::new(w, h)
        .with_cue_f32(spec, 8, 8, grid, sal)
        .unwrap();
    let out_cues_cfg = PsyRdoConfig::new().with_iterations(2);
    let out_cues = enc
        .encode_planar_with_psy_request(
            &view,
            PsyRdoRequest::new(&out_cues_cfg)
                .with_primary(&primary)
                .with_cues(&cues),
        )
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(out_cues.data()), (128, 128, 8));
}

#[test]
fn tier2_formats_mono_444_10bit_and_12bit_decode_cleanly() {
    let (w, h) = (64, 64);
    let metric = MockMetric::new(MockMode::DensityLinearMean);
    let cfg_native = PsyRdoConfig::new()
        .with_iterations(2)
        .with_recon_format(PsyReconFormat::NativePlanar);
    let cfg_rgb = PsyRdoConfig::new()
        .with_iterations(2)
        .with_recon_format(PsyReconFormat::LinearRgbF32Packed);

    // 1. 8-bit monochrome
    let (y8, _, _) = make_asymmetric_yuv420_u8(w, h);
    let mono_view = view_mono_u8(&y8, w, h);
    let mono_enc = AvifEncoder::new()
        .with_quality(55.0)
        .with_speed(NativePreset::new(8).unwrap());
    let mono_out = mono_enc
        .encode_planar_with_psy(&mono_view, &metric, &cfg_native)
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(mono_out.data()), (64, 64, 8));

    // 2. 8-bit 4:4:4 (Ratchet)
    let (y444, u444, v444) = make_asymmetric_yuv444_u8(w, h);
    let v444_view = view_yuv444_u8(&y444, &u444, &v444, w, h);
    let enc_444 = AvifEncoder::new()
        .with_quality(55.0)
        .with_speed(NativePreset::new(8).unwrap())
        .with_reference(SvtReference::Ratchet)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444);
    let out_444 = enc_444
        .encode_planar_with_psy(&v444_view, &metric, &cfg_rgb)
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(out_444.data()), (64, 64, 8));

    // 3. 10-bit 4:2:0
    let (y10, u10, v10) = make_asymmetric_yuv420_hbd(w, h, 10);
    let v10 = view_yuv420_hbd(&y10, &u10, &v10, w, h, 10);
    let enc_10 = AvifEncoder::new()
        .with_quality(55.0)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(8).unwrap());
    let out_10 = enc_10
        .encode_planar_with_psy(&v10, &metric, &cfg_rgb)
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(out_10.data()), (64, 64, 10));

    // 4. 12-bit 4:2:0 (EncodingPolicy::Zen)
    let (y12, u12, v12) = make_asymmetric_yuv420_hbd(w, h, 12);
    let v12 = view_yuv420_hbd(&y12, &u12, &v12, w, h, 12);
    let enc_12 = AvifEncoder::new()
        .with_quality(55.0)
        .with_bit_depth(12)
        .with_policy(EncodingPolicy::Zen)
        .with_speed(NativePreset::new(8).unwrap());
    let out_12 = enc_12
        .encode_planar_with_psy(&v12, &metric, &cfg_native)
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(out_12.data()), (64, 64, 12));
}

#[test]
fn tier3_patch_session_refines_cdef_and_restoration_and_decodes() {
    let (w, h) = (128, 128);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    // Preset 6 activates both CDEF search (cdef_bits > 0) and Wiener LR search!
    let enc_m6 = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(6).unwrap());
    let metric = MockMetric::new(MockMode::DensityLinearMean);
    let cfg = PsyRdoConfig::new()
        .with_iterations(1)
        .with_patch_cdef_rdo(true)
        .with_patch_lr_rdo(true);

    let out_m6 = enc_m6
        .encode_planar_with_patch_rdo(&view, &metric, &cfg)
        .unwrap();
    assert!(
        metric.patch_probes.load(Ordering::Relaxed) > 0,
        "Tier 3 must probe patches via PatchSession"
    );
    assert!(
        out_m6.stats().final_loss() <= out_m6.stats().baseline_loss() + 1e-9,
        "Tier 3 must not regress baseline loss: {:?}",
        out_m6.stats()
    );
    assert_eq!(decode_av1_with_rav1d(out_m6.data()), (128, 128, 8));

    // Also verify preset 8 (cdef_bits == 0 single-strength upgrade path) decodes cleanly.
    let enc_m8 = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(8).unwrap());
    let metric_m8 = MockMetric::new(MockMode::DensityLinearMean);
    let out_m8 = enc_m8
        .encode_planar_with_patch_rdo(&view, &metric_m8, &cfg)
        .unwrap();
    assert!(metric_m8.patch_probes.load(Ordering::Relaxed) > 0);
    assert_eq!(decode_av1_with_rav1d(out_m8.data()), (128, 128, 8));
}

#[test]
fn tier3_non_vacuity_changes_filter_blocks_and_odd_dims_decode_cleanly() {
    // Odd non-multiple-of-8 dimensions across Tiers 1, 2, and 3!
    let (w, h) = (133, 97);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    // Tier 1 odd dims
    let sal = vec![0.8f32; 4 * 4];
    let grid = MapGrid::new(w, h)
        .unwrap()
        .with_cells(0, 0, 34, 25)
        .unwrap();
    let spec = CueSpec::new(zenav1_svt::zenpsy_api::cues::CueKind::Saliency);
    let cues = PrecomputedCues::new(w, h)
        .with_cue_f32(spec, 4, 4, grid, sal)
        .unwrap();
    let enc = AvifEncoder::new()
        .with_quality(45.0)
        .with_speed(NativePreset::new(6).unwrap());
    let t1 = enc
        .encode_planar_with_cues(&view, &cues, &PsyRdoConfig::new())
        .unwrap();
    assert_eq!(
        decode_av1_with_rav1d(t1.data()),
        (w as usize, h as usize, 8)
    );

    // Tier 2 odd dims
    let metric = MockMetric::new(MockMode::DensityLinearMean);
    let t2 = enc
        .encode_planar_with_psy(&view, &metric, &PsyRdoConfig::new().with_iterations(2))
        .unwrap();
    assert_eq!(
        decode_av1_with_rav1d(t2.data()),
        (w as usize, h as usize, 8)
    );

    // Tier 3 odd dims + verify PatchSession non-vacuity with a contrast-seeking metric
    // (rewards local gradient preservation so turning off over-smoothing filters strictly wins).
    struct ContrastSeekingMetric {
        commits: Arc<AtomicUsize>,
    }
    struct ContrastPrepared {
        w: u32,
        h: u32,
        commits: Arc<AtomicUsize>,
    }
    struct ContrastOut(f64);
    static CONTRAST_SPEC: ScoreSpec = ScoreSpec::new("contrast.loss", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::LinearEnergy);
    impl Evaluation for ContrastOut {
        fn scores(&self) -> impl Iterator<Item = Score<'_>> {
            core::iter::once(Score::new(&CONTRAST_SPEC, self.0))
        }
    }
    impl Metric for ContrastSeekingMetric {
        type Output = ContrastOut;
        fn id(&self) -> MetricId {
            MetricId::new("mock.contrast", implementation!(1))
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<Self::Output> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for ContrastSeekingMetric {
        type Prepared = ContrastPrepared;
        fn warm_reference(
            &self,
            reference: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<Self::Prepared> {
            opts.checkpoint()?;
            let (w, h, _) = extract_rgb_f32(reference)?;
            Ok(ContrastPrepared {
                w,
                h,
                commits: Arc::clone(&self.commits),
            })
        }
    }
    fn contrast_loss(w: u32, h: u32, rgb: &[[f32; 3]]) -> f64 {
        let mut grad = 0.0f64;
        for y in 0..h as usize {
            for x in 1..w as usize {
                let a = rgb[y * (w as usize) + x][0];
                let b = rgb[y * (w as usize) + x - 1][0];
                grad += f64::from((a - b).abs());
            }
        }
        let mean_grad = grad / f64::from(w * h);
        (1.0 - mean_grad).max(0.0)
    }
    impl WarmReference for ContrastPrepared {
        type Output = ContrastOut;
        fn evaluate(&mut self, c: &FrameView<'_>, o: EvalOpts<'_>) -> MetricResult<ContrastOut> {
            o.checkpoint()?;
            let (w, h, rgb) = extract_rgb_f32(c)?;
            Ok(ContrastOut(contrast_loss(w, h, &rgb)))
        }
    }
    struct ContrastSession<'a> {
        parent: &'a ContrastPrepared,
        rgb: Vec<[f32; 3]>,
    }
    impl PreparePatchSession for ContrastPrepared {
        type Session<'a> = ContrastSession<'a>;
        fn warm_patch_session<'a>(
            &'a self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<Self::Session<'a>> {
            opts.checkpoint()?;
            let (_, _, rgb) = extract_rgb_f32(baseline)?;
            Ok(ContrastSession { parent: self, rgb })
        }
    }
    impl PatchSession for ContrastSession<'_> {
        type Output = ContrastOut;
        fn with_current(
            &self,
            consumer: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
        ) -> MetricResult<()> {
            let out = ContrastOut(contrast_loss(self.parent.w, self.parent.h, &self.rgb));
            consumer(&EvaluationRef::new(&out))
        }
        fn reset_candidate(
            &mut self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<ContrastOut> {
            opts.checkpoint()?;
            let (_, _, rgb) = extract_rgb_f32(baseline)?;
            self.rgb = rgb;
            Ok(ContrastOut(contrast_loss(
                self.parent.w,
                self.parent.h,
                &self.rgb,
            )))
        }
        fn probe_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<ContrastOut> {
            opts.checkpoint()?;
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            let mut tmp = self.rgb.clone();
            for dy in 0..region.height {
                for dx in 0..region.width {
                    tmp[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            Ok(ContrastOut(contrast_loss(
                self.parent.w,
                self.parent.h,
                &tmp,
            )))
        }
        fn apply_patch(
            &mut self,
            region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<ContrastOut> {
            opts.checkpoint()?;
            self.parent.commits.fetch_add(1, Ordering::Relaxed);
            let (_, _, prgb) = extract_rgb_f32(patch)?;
            for dy in 0..region.height {
                for dx in 0..region.width {
                    self.rgb[((region.y + dy) * self.parent.w + (region.x + dx)) as usize] =
                        prgb[(dy * region.width + dx) as usize];
                }
            }
            Ok(ContrastOut(contrast_loss(
                self.parent.w,
                self.parent.h,
                &self.rgb,
            )))
        }
    }

    let c_metric = ContrastSeekingMetric {
        commits: Arc::new(AtomicUsize::new(0)),
    };
    // ContrastSeekingMetric is a reference-free anti-MSE contrast maximizer, so
    // run in pure distortion mode (`rate_weight = 0.0`) to exercise unconstrained
    // PatchSession commit non-vacuity.
    let t3 = enc
        .encode_planar_with_patch_rdo(
            &view,
            &c_metric,
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_rate_weight(0.0)
                .with_patch_cdef_rdo(true)
                .with_patch_lr_rdo(true),
        )
        .unwrap();
    let changed = t3.stats().cdef_blocks_changed() + t3.stats().lr_units_changed();
    assert!(
        changed > 0 && c_metric.commits.load(Ordering::Relaxed) > 0,
        "contrast-seeking Tier 3 should actually flip at least one CDEF/LR block: {:?}",
        t3.stats()
    );
    assert!(t3.stats().final_loss() < t3.stats().baseline_loss());
    assert_eq!(
        decode_av1_with_rav1d(t3.data()),
        (w as usize, h as usize, 8)
    );
}

#[test]
fn preflight_validation_rgb_identity_hbd_tier3_native_metadata_and_error_preservation() {
    use zenav1_svt::zenpixels::{Cicp, MatrixCoefficients};

    // 1. Pre-flight validation refuses wrong sample type / invalid probe_preset BEFORE prepare_reference.
    let (y10, u10, v10) = make_asymmetric_yuv420_hbd(64, 64, 10);
    let view10 = view_yuv420_hbd(&y10, &u10, &v10, 64, 64, 10);
    let enc8 = AvifEncoder::new()
        .with_quality(50.0)
        .with_speed(NativePreset::new(8).unwrap());
    let metric = MockMetric::new(MockMode::DensityLinearMean);
    assert!(
        enc8.encode_planar_with_psy(&view10, &metric, &PsyRdoConfig::new().with_iterations(2))
            .is_err(),
        "8-bit encoder must refuse 10-bit PlanarView before touching recon_buf"
    );

    let (y8, u8_p, v8_p) = make_asymmetric_yuv420_u8(64, 64);
    let view8 = view_yuv420_u8(&y8, &u8_p, &v8_p, 64, 64);
    let bad_probe_cfg = PsyRdoConfig::new()
        .with_iterations(2)
        .with_probe_preset(Some(NativePreset::new(-2).unwrap()));
    assert!(
        enc8.encode_planar_with_psy(&view8, &metric, &bad_probe_cfg)
            .is_err(),
        "Mainline431 must refuse probe_preset -2 in pre-flight validation"
    );

    // 2. RGB-identity [R, G, B] input (4:4:4 full-range matrix 0) exercises GBR <-> RGB permutation.
    let (r_p, g_p, b_p) = make_asymmetric_yuv444_u8(64, 64);
    let pr = PlaneView::from_bytes(&r_p, 64, 64, PlaneFormat::new(PlaneRole::R, SampleType::U8))
        .unwrap();
    let pg = PlaneView::from_bytes(&g_p, 64, 64, PlaneFormat::new(PlaneRole::G, SampleType::U8))
        .unwrap();
    let pb = PlaneView::from_bytes(&b_p, 64, 64, PlaneFormat::new(PlaneRole::B, SampleType::U8))
        .unwrap();
    let rgb_view = PlanarView::new(64, 64, &[pr, pg, pb])
        .unwrap()
        .with_matrix_coefficients(MatrixCoefficients::from_code(0))
        .with_range_override(SignalRange::Full);
    let rgb_enc = AvifEncoder::new()
        .with_quality(55.0)
        .with_speed(NativePreset::new(8).unwrap())
        .with_reference(SvtReference::Ratchet)
        .with_chroma_subsampling(ChromaSubsampling::Yuv444)
        .with_cicp(Cicp::new(1, 13, 0, true));
    let rgb_out = rgb_enc
        .encode_planar_with_psy(
            &rgb_view,
            &metric,
            &PsyRdoConfig::new()
                .with_iterations(2)
                .with_recon_format(PsyReconFormat::LinearRgbF32Packed),
        )
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(rgb_out.data()), (64, 64, 8));

    // 3. Tier 3 on 10-bit and 12-bit at preset 6 (exercises apply_cdef_single_fb_hbd & apply_restoration_frame_bd::<u16>).
    let (y10_big, u10_big, v10_big) = make_asymmetric_yuv420_hbd(128, 128, 10);
    let v10_big = view_yuv420_hbd(&y10_big, &u10_big, &v10_big, 128, 128, 10);
    let enc10_m6 = AvifEncoder::new()
        .with_quality(48.0)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(6).unwrap());
    let m10 = MockMetric::new(MockMode::DensityLinearMean);
    let out10_t3 = enc10_m6
        .encode_planar_with_patch_rdo(
            &v10_big,
            &m10,
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_patch_cdef_rdo(true)
                .with_patch_lr_rdo(true),
        )
        .unwrap();
    assert!(m10.patch_probes.load(Ordering::Relaxed) > 0);
    assert_eq!(decode_av1_with_rav1d(out10_t3.data()), (128, 128, 10));

    let (y12_big, u12_big, v12_big) = make_asymmetric_yuv420_hbd(128, 128, 12);
    let v12_big = view_yuv420_hbd(&y12_big, &u12_big, &v12_big, 128, 128, 12);
    let enc12_m6 = AvifEncoder::new()
        .with_quality(48.0)
        .with_bit_depth(12)
        .with_policy(EncodingPolicy::Zen)
        .with_speed(NativePreset::new(6).unwrap());
    let m12 = MockMetric::new(MockMode::DensityLinearMean);
    let out12_t3 = enc12_m6
        .encode_planar_with_patch_rdo(
            &v12_big,
            &m12,
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_patch_cdef_rdo(true)
                .with_patch_lr_rdo(true),
        )
        .unwrap();
    assert!(m12.patch_probes.load(Ordering::Relaxed) > 0);
    assert_eq!(decode_av1_with_rav1d(out12_t3.data()), (128, 128, 12));

    // 4. NativePlanar preserves ColorSpace, MatrixCoefficients, ChromaSiting, and SignalRange
    //    on odd-dim 4:2:0 (133x97) under Tier 3!
    struct MetadataCheckingMetric;
    struct MetaPrepared {
        w: u32,
        h: u32,
        ref_y: Vec<u8>,
    }
    struct MetaOut(f64);
    static META_SPEC: ScoreSpec = ScoreSpec::new("meta.mse", Direction::Lower)
        .with_perfect(0.0)
        .with_scale(ScoreScale::LinearEnergy);
    impl Evaluation for MetaOut {
        fn scores(&self) -> impl Iterator<Item = Score<'_>> {
            core::iter::once(Score::new(&META_SPEC, self.0))
        }
    }
    fn assert_native_meta(f: &FrameView<'_>) -> MetricResult<()> {
        let FrameView::Planar(pv) = f else {
            return fail(MetricError::new(ErrorKind::UnsupportedInput));
        };
        if pv.color().is_none()
            || pv.matrix_coefficients().is_none()
            || pv.chroma_siting() != ChromaSiting::Left
            || pv.effective_range() != Some(SignalRange::Narrow)
        {
            return fail(
                MetricError::new(ErrorKind::UnsupportedInput)
                    .with_message("NativePlanar missing color/matrix/siting/range metadata"),
            );
        }
        Ok(())
    }
    impl Metric for MetadataCheckingMetric {
        type Output = MetaOut;
        fn id(&self) -> MetricId {
            MetricId::new("meta.check", implementation!(1))
        }
        fn evaluate(
            &mut self,
            r: &FrameView<'_>,
            c: &FrameView<'_>,
            o: EvalOpts<'_>,
        ) -> MetricResult<MetaOut> {
            self.warm_reference(r, o)?.evaluate(c, o)
        }
    }
    impl PrepareReference for MetadataCheckingMetric {
        type Prepared = MetaPrepared;
        fn warm_reference(
            &self,
            reference: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MetaPrepared> {
            opts.checkpoint()?;
            assert_native_meta(reference)?;
            let FrameView::Planar(pv) = reference else {
                unreachable!()
            };
            let py = pv.plane_by_role(PlaneRole::Y).unwrap();
            let (w, h) = (pv.width(), pv.height());
            let mut ref_y = Vec::with_capacity((w * h) as usize);
            for y in 0..h {
                ref_y.extend_from_slice(&py.row(y)[..w as usize]);
            }
            Ok(MetaPrepared { w, h, ref_y })
        }
    }
    impl WarmReference for MetaPrepared {
        type Output = MetaOut;
        fn evaluate(&mut self, c: &FrameView<'_>, o: EvalOpts<'_>) -> MetricResult<MetaOut> {
            o.checkpoint()?;
            assert_native_meta(c)?;
            let FrameView::Planar(pv) = c else {
                unreachable!()
            };
            let py = pv.plane_by_role(PlaneRole::Y).unwrap();
            let mut sum = 0.0f64;
            for y in 0..self.h {
                let row = py.row(y);
                for x in 0..self.w as usize {
                    let d = f64::from(row[x])
                        - f64::from(self.ref_y[(y as usize) * (self.w as usize) + x]);
                    sum += d * d;
                }
            }
            Ok(MetaOut(sum / f64::from(self.w * self.h)))
        }
    }
    struct MetaSession<'a>(&'a MetaPrepared);
    impl PreparePatchSession for MetaPrepared {
        type Session<'a> = MetaSession<'a>;
        fn warm_patch_session<'a>(
            &'a self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<Self::Session<'a>> {
            opts.checkpoint()?;
            assert_native_meta(baseline)?;
            Ok(MetaSession(self))
        }
    }
    impl PatchSession for MetaSession<'_> {
        type Output = MetaOut;
        fn with_current(
            &self,
            consumer: &mut dyn FnMut(&EvaluationRef<'_>) -> MetricResult<()>,
        ) -> MetricResult<()> {
            let out = MetaOut(1.0);
            consumer(&EvaluationRef::new(&out))
        }
        fn reset_candidate(
            &mut self,
            baseline: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MetaOut> {
            opts.checkpoint()?;
            assert_native_meta(baseline)?;
            Ok(MetaOut(1.0))
        }
        fn probe_patch(
            &mut self,
            _region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MetaOut> {
            opts.checkpoint()?;
            assert_native_meta(patch)?;
            let _ = self.0;
            Ok(MetaOut(1.0))
        }
        fn apply_patch(
            &mut self,
            _region: PixelRect,
            patch: &FrameView<'_>,
            opts: EvalOpts<'_>,
        ) -> MetricResult<MetaOut> {
            opts.checkpoint()?;
            assert_native_meta(patch)?;
            Ok(MetaOut(1.0))
        }
    }

    let (yo, uo, vo) = make_asymmetric_yuv420_u8(133, 97);
    let view_odd = view_yuv420_u8(&yo, &uo, &vo, 133, 97);
    let enc_odd = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(6).unwrap())
        .with_srgb();
    let out_meta = enc_odd
        .encode_planar_with_patch_rdo(
            &view_odd,
            &MetadataCheckingMetric,
            &PsyRdoConfig::new()
                .with_iterations(1)
                .with_recon_format(PsyReconFormat::NativePlanar),
        )
        .unwrap();
    assert_eq!(decode_av1_with_rav1d(out_meta.data()), (133, 97, 8));

    // 5. Tier 3 preserves zenpsy_api::MetricError (ErrorKind::Resource) instead of flattening to UnsupportedConfig!
    struct FailingPatchMetric;
    struct FailingPrepared;
    impl Metric for FailingPatchMetric {
        type Output = MetaOut;
        fn id(&self) -> MetricId {
            MetricId::new("fail.patch", implementation!(1))
        }
        fn evaluate(
            &mut self,
            _: &FrameView<'_>,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<MetaOut> {
            fail(MetricError::new(ErrorKind::Resource))
        }
    }
    impl PrepareReference for FailingPatchMetric {
        type Prepared = FailingPrepared;
        fn warm_reference(
            &self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<FailingPrepared> {
            Ok(FailingPrepared)
        }
    }
    impl WarmReference for FailingPrepared {
        type Output = MetaOut;
        fn evaluate(&mut self, _: &FrameView<'_>, _: EvalOpts<'_>) -> MetricResult<MetaOut> {
            Ok(MetaOut(0.0))
        }
    }
    impl PreparePatchSession for FailingPrepared {
        type Session<'a> = MetaSession<'a>;
        fn warm_patch_session<'a>(
            &'a self,
            _: &FrameView<'_>,
            _: EvalOpts<'_>,
        ) -> MetricResult<Self::Session<'a>> {
            fail(MetricError::new(ErrorKind::Resource).with_message("out of metric budget"))
        }
    }
    let err = enc_odd
        .encode_planar_with_patch_rdo(
            &view_odd,
            &FailingPatchMetric,
            &PsyRdoConfig::new().with_iterations(1),
        )
        .unwrap_err();
    assert!(
        matches!(err.error(), EncodeError::Metric(me) if me.kind() == ErrorKind::Resource),
        "Tier 3 must preserve MetricError::Resource, got: {:?}",
        err.error()
    );
}

#[test]
fn composable_request_heterogeneous_tier2_plus_tier3_pulse_and_non_srgb_transfer() {
    let (w, h) = (256, 256);
    let (y, u, v) = make_asymmetric_yuv420_u8(w, h);
    let view = view_yuv420_u8(&y, &u, &v, w, h);

    // 1. Heterogeneous Tier 2 (DensityLinearMean primary) + Tier 3 (LeftHalfBiasedVeto patch)
    //    + how_far::Pulse in a single PsyRdoRequest call!
    let enc = AvifEncoder::new()
        .with_quality(42.0)
        .with_speed(NativePreset::new(6).unwrap())
        .with_tune(SvtTune::Iq);
    let primary = MockMetric::new(MockMode::DensityLinearMean);
    let patch_metric = MockMetric::new(MockMode::LeftHalfBiasedVeto);
    let cfg = PsyRdoConfig::new()
        .with_iterations(3)
        .with_probe_preset(Some(NativePreset::new(8).unwrap()))
        .with_recon_format(PsyReconFormat::LinearRgbF32Planar);
    let pulse = zenav1_svt::how_far::StopOnly::borrowed(&zenav1_svt::enough::Unstoppable);

    let out = enc
        .encode_planar_with_psy_request(
            &view,
            PsyRdoRequest::new(&cfg)
                .with_primary(&primary)
                .with_patch_metric(&patch_metric)
                .with_pulse(&pulse),
        )
        .unwrap();
    assert!(out.stats().iterations_run() >= 2);
    assert!(
        patch_metric.patch_probes.load(Ordering::Relaxed) > 0,
        "heterogeneous Tier 2+3 must probe Tier 3 post-filter candidates"
    );
    assert_eq!(
        patch_metric.patch_sessions_created.load(Ordering::Relaxed),
        1,
        "Tier 3 refiner must build only ONE PatchSession and reuse it across CDEF and LR"
    );
    assert!(
        patch_metric.patch_resets.load(Ordering::Relaxed) >= 1,
        "Tier 3 refiner must reuse its PatchSession via reset_candidate for LR"
    );
    assert!(out.stats().final_loss().is_finite());
    assert_eq!(decode_av1_with_rav1d(out.data()), (256, 256, 8));

    // 2. Cancelled how_far::Pulse immediately aborts with EncodeError::Cancelled.
    struct CancelledStop;
    impl zenav1_svt::enough::Stop for CancelledStop {
        fn check(&self) -> Result<(), zenav1_svt::enough::StopReason> {
            Err(zenav1_svt::enough::StopReason::Cancelled)
        }
    }
    let stopped_pulse = zenav1_svt::how_far::StopOnly::borrowed(&CancelledStop);
    assert!(matches!(
        enc.encode_planar_with_psy_request(
            &view,
            PsyRdoRequest::new(&cfg)
                .with_primary(&primary)
                .with_pulse(&stopped_pulse),
        )
        .unwrap_err()
        .error(),
        EncodeError::Cancelled(_)
    ));

    // 3. SrgbU8Packed with non-sRGB SDR transfer (BT.709, Linear, Gamma 2.2)
    //    exercises the SIMD linear-srgb EOTF + linear_to_srgb_u8_slice path cleanly,
    //    while PQ/BT.2020 decodes cleanly via LinearRgbF32Planar and refuses SrgbU8Packed.
    for cicp in [
        zenav1_svt::zenpixels::Cicp::new(1, 1, 1, false), // BT.709
        zenav1_svt::zenpixels::Cicp::new(1, 8, 1, true),  // Linear
        zenav1_svt::zenpixels::Cicp::new(1, 4, 1, false), // Gamma 2.2
    ] {
        let enc_tf = AvifEncoder::new()
            .with_quality(50.0)
            .with_speed(NativePreset::new(8).unwrap())
            .with_cicp(cicp);
        let cfg_srgb = PsyRdoConfig::new()
            .with_iterations(2)
            .with_recon_format(PsyReconFormat::SrgbU8Packed);
        let out_tf = enc_tf
            .encode_planar_with_psy(&view, &primary, &cfg_srgb)
            .unwrap();
        assert_eq!(
            decode_av1_with_rav1d(out_tf.data()),
            (w as usize, h as usize, 8)
        );
    }
    let enc_pq = AvifEncoder::new()
        .with_quality(50.0)
        .with_speed(NativePreset::new(8).unwrap())
        .with_cicp(zenav1_svt::zenpixels::Cicp::new(9, 16, 9, false));
    assert!(matches!(
        enc_pq
            .encode_planar_with_psy(
                &view,
                &primary,
                &PsyRdoConfig::new()
                    .with_iterations(2)
                    .with_recon_format(PsyReconFormat::SrgbU8Packed),
            )
            .unwrap_err()
            .error(),
        EncodeError::UnsupportedConfig(msg) if msg.contains("PQ")
    ));
    let out_pq = enc_pq
        .encode_planar_with_psy(
            &view,
            &primary,
            &PsyRdoConfig::new()
                .with_iterations(2)
                .with_recon_format(PsyReconFormat::LinearRgbF32Planar),
        )
        .unwrap();
    assert_eq!(
        decode_av1_with_rav1d(out_pq.data()),
        (w as usize, h as usize, 8)
    );

    // 4. High-order L_p pooling (p = 8 and p = 16) on small ~1e-5 linear-energy
    //    densities must NOT underflow to 0.0 and must steer per-SB qindexes
    //    (distortion-only `rate_weight = 0.0` because flat QP is convex-optimal
    //    for pure MSE at matched bitrate).
    let enc_lp = AvifEncoder::new()
        .with_quality(58.0)
        .with_speed(NativePreset::new(8).unwrap());
    for p_norm in [8.0f64, 16.0f64] {
        let cfg_lp = PsyRdoConfig::new()
            .with_iterations(2)
            .with_rate_weight(0.0)
            .with_sb_q_strength(1.0)
            .with_policy(PsySteeringPolicy::PowerLaw {
                scale: 1.0,
                exponent: 0.5,
                block_p_norm: p_norm,
            });
        let out_lp = enc_lp
            .encode_planar_with_psy(&view, &primary, &cfg_lp)
            .unwrap();
        assert!(
            out_lp.stats().sb_qindex_min() < out_lp.stats().sb_qindex_max(),
            "L_{p_norm} pooling on small MSE densities must not underflow to zero spread: {:?}",
            out_lp.stats()
        );
        assert_eq!(
            decode_av1_with_rav1d(out_lp.data()),
            (w as usize, h as usize, 8)
        );
    }
}

#[test]
fn tier2_iso_bitrate_recentering_and_tier3_non_16_aligned_wiener_hbd_decode_cleanly() {
    // 1. Sparse screen-like 256x256 frame (75% flat background, 25% sharp UI
    //    edges) steered by a spatially asymmetric perceptual mock metric must
    //    stay closely byte-anchored without bitrate blowup.
    let (sw, sh) = (256u32, 256u32);
    let (scw, sch) = ((sw / 2) as usize, (sh / 2) as usize);
    let mut sy = vec![235u8; (sw * sh) as usize];
    let su = vec![128u8; scw * sch];
    let sv = vec![128u8; scw * sch];
    for r in 32..160usize {
        for c in 32..160usize {
            let v = if ((c % 7) == 0) || ((r % 9) == 0) {
                24
            } else if ((c / 5) ^ (r / 5)) & 1 == 0 {
                210
            } else {
                60
            };
            sy[r * (sw as usize) + c] = v;
        }
    }
    let sview = view_yuv420_u8(&sy, &su, &sv, sw, sh);
    let enc_p6 = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(6).unwrap());
    let stock = enc_p6.encode_planar(&sview).unwrap();
    let psy_metric = MockMetric::new(MockMode::LeftHalfBiasedVeto);
    let steered = enc_p6
        .encode_planar_with_psy(&sview, &psy_metric, &PsyRdoConfig::new().with_iterations(3))
        .unwrap();
    let ratio = (steered.data().len() as f64) / (stock.data().len().max(1) as f64);
    assert!(
        (0.80..=1.15).contains(&ratio),
        "sparse screen frame must stay near iso-bitrate (got ratio {ratio:.3}, stock={}, steered={})",
        stock.data().len(),
        steered.data().len()
    );
    assert_eq!(
        decode_av1_with_rav1d(steered.data()),
        (sw as usize, sh as usize, 8)
    );

    // 2. Non-16-aligned width (140x100 -> 4:2:0 chroma width 70, NOT multiple
    //    of 16) at preset 6 with Tier 3 CDEF+LR (including damped Wiener trial)
    //    must stay strictly in bounds and decode cleanly in BOTH 8-bit and 10-bit.
    let (nw, nh) = (140u32, 100u32);
    let (ny8, nu8, nv8) = make_asymmetric_yuv420_u8(nw, nh);
    let nview8 = view_yuv420_u8(&ny8, &nu8, &nv8, nw, nh);
    let t3_cfg = PsyRdoConfig::new()
        .with_iterations(1)
        .with_patch_cdef_rdo(true)
        .with_patch_lr_rdo(true);
    let m8 = MockMetric::new(MockMode::DensityLinearMean);
    let out8 = enc_p6
        .encode_planar_with_patch_rdo(&nview8, &m8, &t3_cfg)
        .unwrap();
    assert_eq!(
        decode_av1_with_rav1d(out8.data()),
        (nw as usize, nh as usize, 8)
    );

    let (ny10, nu10, nv10) = make_asymmetric_yuv420_hbd(nw, nh, 10);
    let nview10 = view_yuv420_hbd(&ny10, &nu10, &nv10, nw, nh, 10);
    let enc_p6_10 = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(6).unwrap())
        .with_bit_depth(10);
    let m10 = MockMetric::new(MockMode::DensityLinearMean);
    let out10 = enc_p6_10
        .encode_planar_with_patch_rdo(&nview10, &m10, &t3_cfg)
        .unwrap();
    assert_eq!(
        decode_av1_with_rav1d(out10.data()),
        (nw as usize, nh as usize, 10)
    );

    // 3. Single-strength CDEF (preset 8, cdef_bits == 0) bit-cost guard:
    //    under MSE-matching MockMetric with default rate_weight = 1.0, Tier 3
    //    must not gratuitously bloat bitstream bytes for negligible gain.
    let enc_p8 = AvifEncoder::new()
        .with_quality(48.0)
        .with_speed(NativePreset::new(8).unwrap());
    let stock_p8 = enc_p8.encode_planar(&nview8).unwrap();
    let m_p8 = MockMetric::new(MockMode::DensityLinearMean);
    let t3_p8 = enc_p8
        .encode_planar_with_patch_rdo(&nview8, &m_p8, &t3_cfg)
        .unwrap();
    assert!(
        t3_p8.data().len() <= stock_p8.data().len() + 8,
        "cdef_bits 0 -> 1 bit-cost guard must prevent gratuitous bloat (stock={}, t3={})",
        stock_p8.data().len(),
        t3_p8.data().len()
    );
    assert_eq!(
        decode_av1_with_rav1d(t3_p8.data()),
        (nw as usize, nh as usize, 8)
    );
}

#[path = "psy_rdo/contract.rs"]
mod contract;
