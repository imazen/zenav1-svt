//! Exercise how-far as a library author would at the public raw-encoder seam.
//! Counts are actual completed frames; the encoder itself is not instrumented.
//! A borrowed pulse checks between frames. A shared pulse also supplies the
//! encoder's owned cancellation token.

use how_far::{Complete, NoPulse, PhaseSpec, ProgressExt, Pulse, RunError, Total, TryStages};
use how_far_along::{Observer, Outcome, Phase, PulseTree, Status};
#[cfg(not(feature = "__expert"))]
use svtav1_encoder::{
    pipeline::EncodePipeline,
    rate_control::{RcConfig, RcMode},
};
#[cfg(feature = "__expert")]
use zenav1_svt::pipeline::{EncodePipeline, RcConfig, RcMode};
use zenav1_svt::{
    avif::{AvifEncoder, EncodeError},
    zenpixels::{PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleType},
};

#[derive(Debug)]
enum ProbeError {
    Stopped(how_far::StopReason),
    Encode(whereat::At<svtav1_types::EncodeError>),
}

impl core::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Stopped(reason) => write!(f, "stopped: {reason}"),
            Self::Encode(error) => error.fmt(f),
        }
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Frames,
    Flush,
}

impl Stage {
    const fn label(self) -> &'static str {
        match self {
            Self::Frames => "encode frames",
            Self::Flush => "flush",
        }
    }
}

fn encode_two_frames(
    pulse: &dyn Pulse,
    invalid_second_frame: bool,
) -> Result<Vec<u8>, RunError<ProbeError>> {
    let rc = RcConfig {
        mode: RcMode::Cqp,
        qp: 40,
        ..RcConfig::default()
    };
    let mut encoder = EncodePipeline::new(64, 64, 8, rc, 0, 64).with_chroma_420(true);
    let mut stages = TryStages::new(
        pulse,
        &[
            PhaseSpec::new(Stage::Frames.label(), 9, Total::Exact(2)).units("frames"),
            PhaseSpec::new(Stage::Flush.label(), 1, Total::Exact(1)),
        ],
    )?;
    let y = vec![128_u8; 64 * 64];
    let uv = vec![128_u8; 32 * 32];
    let mut output = stages.run_classified(
        |error| matches!(error, ProbeError::Stopped(_)),
        |stage| {
            let mut bytes = Vec::new();
            for index in 0..2 {
                stage.check().map_err(ProbeError::Stopped)?;
                let u = if invalid_second_frame && index == 1 {
                    &[][..]
                } else {
                    uv.as_slice()
                };
                bytes.extend(
                    encoder
                        .try_encode_frame_420(&y, u, &uv, 64)
                        .map_err(ProbeError::Encode)?,
                );
                stage.step(1).map_err(ProbeError::Stopped)?;
            }
            Ok::<_, ProbeError>(bytes)
        },
    )?;
    output.extend(stages.run_classified(
        |error| matches!(error, ProbeError::Stopped(_)),
        |stage| {
            let tail = encoder.try_flush().map_err(ProbeError::Encode)?;
            stage.step(1).map_err(ProbeError::Stopped)?;
            Ok::<_, ProbeError>(tail)
        },
    )?);
    stages.finish()?;
    Ok(output)
}

fn run_reported(
    pulse: PulseTree,
    invalid_second_frame: bool,
) -> Result<Vec<u8>, RunError<ProbeError>> {
    let result = encode_two_frames(&pulse, invalid_second_frame);
    pulse.complete_classified(result, |error| {
        matches!(error, RunError::Work(ProbeError::Stopped(_)))
    })
}

#[test]
fn typed_stage_labels_and_real_frame_counts_need_no_tracker_in_library_code() {
    let pulse = PulseTree::new(
        Phase::new("video", Total::Unknown),
        how_far_along::Unstoppable,
    );
    let observer = pulse.observer();
    let with_progress = run_reported(pulse, false).unwrap();
    let without_progress = encode_two_frames(&NoPulse, false).unwrap();
    assert_eq!(with_progress, without_progress);
    assert!(!with_progress.is_empty());
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.status, Status::Finished(Outcome::Succeeded));
    assert_eq!(snapshot.children[0].name, "encode frames");
    assert_eq!(snapshot.children[0].completed, 2);
    assert_eq!(snapshot.children[0].units, "frames");
    assert_eq!(snapshot.children[1].name, "flush");
    assert_eq!(snapshot.children[1].completed, 1);
}

struct CancelAfterFirstFrame(Observer);

impl how_far::Stop for CancelAfterFirstFrame {
    fn check(&self) -> Result<(), how_far::StopReason> {
        if self
            .0
            .snapshot()
            .children
            .first()
            .is_some_and(|phase| phase.completed >= 1)
        {
            Err(how_far::StopReason::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[test]
fn a_stop_between_frames_preserves_count_and_leaves_flush_not_run() {
    let phase = Phase::new("video", Total::Unknown);
    let observer = phase.observer();
    let stop = CancelAfterFirstFrame(observer.clone());
    let pulse = PulseTree::new(phase, stop);
    assert!(matches!(
        run_reported(pulse, false),
        Err(RunError::Work(ProbeError::Stopped(
            how_far::StopReason::Cancelled
        )))
    ));
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.status, Status::Finished(Outcome::Cancelled));
    assert_eq!(snapshot.children[0].completed, 1);
    assert_eq!(
        snapshot.children[1].status,
        Status::Finished(Outcome::NotRun)
    );
}

#[test]
fn a_bad_second_frame_is_failure_after_one_completed_frame() {
    let pulse = PulseTree::new(
        Phase::new("video", Total::Unknown),
        how_far_along::Unstoppable,
    );
    let observer = pulse.observer();
    assert!(matches!(
        run_reported(pulse, true),
        Err(RunError::Work(ProbeError::Encode(_)))
    ));
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.status, Status::Finished(Outcome::Failed));
    assert_eq!(snapshot.children[0].completed, 1);
    assert_eq!(
        snapshot.children[1].status,
        Status::Finished(Outcome::NotRun)
    );
}

#[test]
fn a_shared_pulse_cancels_inside_the_encoder() {
    let stop = almost_enough::WithTimeout::new(how_far::Unstoppable, core::time::Duration::ZERO);
    let pulse = PulseTree::new(Phase::new("video", Total::Unknown), stop);
    let mut encoder = EncodePipeline::new(64, 64, 8, RcConfig::default(), 0, 1)
        .with_chroma_420(true)
        .with_stop(pulse.share().unwrap());
    let error = encoder
        .try_encode_frame_420(&[128; 64 * 64], &[128; 32 * 32], &[128; 32 * 32], 64)
        .unwrap_err();
    assert!(matches!(
        error.error(),
        svtav1_types::EncodeError::Cancelled(how_far::StopReason::TimedOut)
    ));
    pulse.finish(Outcome::Cancelled).unwrap();
}

fn mono_view(samples: &[u8], side: u32) -> PlanarView<'_> {
    let plane = PlaneView::new(
        samples,
        side,
        side,
        side as usize,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    PlanarView::new(side, side, &[plane]).unwrap()
}

#[test]
fn planar_pulse_reports_one_still_with_identical_output() {
    let y = [128; 64 * 64];
    let view = mono_view(&y, 64);
    let pulse = PulseTree::new(Phase::new("still", Total::Exact(1)), how_far::Unstoppable);
    let observer = pulse.observer();
    let encoder = AvifEncoder::new();
    let reported = encoder.encode_planar_with_pulse(&view, &pulse).unwrap();
    assert_eq!(
        reported.data(),
        encoder.encode_planar(&view).unwrap().data()
    );
    assert_eq!(observer.snapshot().completed, 1);
    assert_eq!(observer.snapshot().status, Status::Running);
    pulse.finish(Outcome::Succeeded).unwrap();
}

#[test]
fn planar_pulse_propagates_a_stop_from_inside_encoding() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StopAfterPolls(AtomicUsize);
    impl how_far::Stop for StopAfterPolls {
        fn check(&self) -> Result<(), how_far::StopReason> {
            if self.0.fetch_add(1, Ordering::Relaxed) < 32 {
                Ok(())
            } else {
                Err(how_far::StopReason::TimedOut)
            }
        }
    }

    let pulse = PulseTree::new(
        Phase::new("still", Total::Exact(1)),
        StopAfterPolls(AtomicUsize::new(0)),
    );
    let observer = pulse.observer();
    let y: Vec<u8> = (0..256 * 256)
        .map(|i| ((i / 256) ^ (i % 256)) as u8)
        .collect();
    let view = mono_view(&y, 256);
    let error = AvifEncoder::new()
        .with_speed(2)
        .encode_planar_with_pulse(&view, &pulse)
        .unwrap_err();
    assert!(matches!(
        error.error(),
        EncodeError::Cancelled(how_far::StopReason::TimedOut)
    ));
    assert_eq!(observer.snapshot().completed, 0);
    pulse.finish(Outcome::Cancelled).unwrap();
}

#[cfg(feature = "avif-container")]
#[test]
fn packed_pulse_preserves_alpha_and_the_owned_stop() {
    use zenav1_svt::zenpixels::{PixelView, formats::RGBA8_SRGB};

    let rgba = [128; 64 * 64 * 4];
    let view = PixelView::from_bytes(&rgba, 64, 64, &RGBA8_SRGB).unwrap();
    let pulse = PulseTree::new(Phase::new("AVIF", Total::Exact(1)), how_far::Unstoppable);
    let observer = pulse.observer();
    let encoder = AvifEncoder::new();
    assert_eq!(
        encoder.encode_pixels_with_pulse(&view, &pulse).unwrap(),
        encoder.encode_pixels(&view).unwrap(),
    );
    assert_eq!(observer.snapshot().completed, 1);
    pulse.finish(Outcome::Succeeded).unwrap();

    let error = encoder
        .with_timeout(core::time::Duration::ZERO)
        .encode_pixels_with_pulse(&view, &NoPulse)
        .unwrap_err();
    assert!(matches!(
        error.error(),
        EncodeError::Cancelled(how_far::StopReason::TimedOut)
    ));
}

#[cfg(feature = "__expert")]
#[test]
fn random_access_tpl_screen_detection_cancels_cleanly() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use zenav1_svt::encoder::port_picstruct::PredStructure;
    use zenav1_svt::types::EncodeError as PipelineEncodeError;

    struct StopAfter(AtomicUsize, usize);
    impl how_far::Stop for StopAfter {
        fn check(&self) -> Result<(), how_far::StopReason> {
            if self.0.fetch_add(1, Ordering::Relaxed) >= self.1 {
                Err(how_far::StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }
    struct ArcStop(std::sync::Arc<StopAfter>);
    impl how_far::Stop for ArcStop {
        fn check(&self) -> Result<(), how_far::StopReason> {
            self.0.check()
        }
    }

    let (w, h) = (64usize, 128usize);
    let make_y = |shift: usize| -> Vec<u8> {
        (0..w * h)
            .map(|i| (96 + ((i + shift * 13) * 7 + i / w * 3) % 32) as u8)
            .collect()
    };
    let uv = vec![128u8; (w / 2) * (h / 2)];
    let mk_rc = || RcConfig {
        mode: RcMode::Cqp,
        qp: 35,
        aq_mode: 2,
        ..RcConfig::default()
    };

    // Case A: cancel inside run_tpl_stage during try_flush() and retry to byte-exact parity.
    let y0 = make_y(0);
    let y1 = make_y(1);
    let mut ctrl_a = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    assert!(
        ctrl_a
            .try_encode_frame_420(&y0, &uv, &uv, w)
            .unwrap()
            .is_empty()
    );
    assert!(
        ctrl_a
            .try_encode_frame_420(&y1, &uv, &uv, w)
            .unwrap()
            .is_empty()
    );
    let ctrl_a_bytes = ctrl_a.try_flush().unwrap();
    assert!(!ctrl_a_bytes.is_empty());

    let mut pipe_a = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    assert!(
        pipe_a
            .try_encode_frame_420(&y0, &uv, &uv, w)
            .unwrap()
            .is_empty()
    );
    assert!(
        pipe_a
            .try_encode_frame_420(&y1, &uv, &uv, w)
            .unwrap()
            .is_empty()
    );
    let stop_a = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), 12));
    let mut pipe_a = pipe_a.with_stop(ArcStop(std::sync::Arc::clone(&stop_a)));
    let err_a = pipe_a
        .try_flush()
        .expect_err("RA TPL screen detection in try_flush must cancel at grid-row checkpoint");
    assert!(matches!(
        err_a.error(),
        PipelineEncodeError::Cancelled(how_far::StopReason::Cancelled)
    ));
    assert_eq!(stop_a.0.load(Ordering::Relaxed), 13);

    let mut pipe_a = pipe_a.with_stop(how_far::Unstoppable);
    let recovered_a_bytes = pipe_a.try_flush().unwrap();
    assert_eq!(recovered_a_bytes, ctrl_a_bytes);

    // Case B: mid-stream cancel inside ra_try_release -> run_tpl_stage on try_encode_frame_420 and retry.
    let frames_y: Vec<Vec<u8>> = (0..12).map(make_y).collect();
    let mut ctrl_b = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    let mut ctrl_b_bytes = Vec::new();
    let mut trigger_idx = None;
    for (idx, fy) in frames_y.iter().enumerate() {
        let out = ctrl_b.try_encode_frame_420(fy, &uv, &uv, w).unwrap();
        if !out.is_empty() && trigger_idx.is_none() {
            trigger_idx = Some(idx);
        }
        ctrl_b_bytes.extend_from_slice(&out);
    }
    ctrl_b_bytes.extend_from_slice(&ctrl_b.try_flush().unwrap());
    let trigger_idx = trigger_idx.expect("12 frames at hier=1 must trigger a mid-stream release");

    let mut pipe_b = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    let mut recovered_b_bytes = Vec::new();
    for fy in &frames_y[..trigger_idx] {
        let out = pipe_b.try_encode_frame_420(fy, &uv, &uv, w).unwrap();
        assert!(out.is_empty());
    }
    let stop_b = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), 12));
    let mut pipe_b = pipe_b.with_stop(ArcStop(std::sync::Arc::clone(&stop_b)));
    let err_b = pipe_b
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("RA TPL screen detection in ra_try_release must cancel cleanly");
    assert!(matches!(
        err_b.error(),
        PipelineEncodeError::Cancelled(how_far::StopReason::Cancelled)
    ));
    assert_eq!(stop_b.0.load(Ordering::Relaxed), 13);

    let mut pipe_b = pipe_b.with_stop(how_far::Unstoppable);
    for fy in &frames_y[trigger_idx..] {
        recovered_b_bytes.extend_from_slice(&pipe_b.try_encode_frame_420(fy, &uv, &uv, w).unwrap());
    }
    recovered_b_bytes.extend_from_slice(&pipe_b.try_flush().unwrap());
    assert_eq!(recovered_b_bytes, ctrl_b_bytes);

    // Case C: multi-window try_flush cancel across both pre-commit run_tpl_stage
    // and post-commit mid-window encode_frame_impl recovers byte-exact parity.
    let mut ctrl_c = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    for fy in &frames_y[..4] {
        assert!(
            ctrl_c
                .try_encode_frame_420(fy, &uv, &uv, w)
                .unwrap()
                .is_empty()
        );
    }
    let stop_total = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), usize::MAX));
    let mut ctrl_c = ctrl_c.with_stop(ArcStop(std::sync::Arc::clone(&stop_total)));
    let ctrl_c_bytes = ctrl_c.try_flush().unwrap();
    let total_c_checks = stop_total.0.load(Ordering::Relaxed);
    assert!(
        total_c_checks > 72,
        "expected window 2 + window 3 checkpoints (got {total_c_checks})"
    );
    assert!(!ctrl_c_bytes.is_empty());

    // Sweep checkpoints covering window 2's encode_frame_impl (past 48 sc_detect checks),
    // window 3's run_tpl_stage, and window 3's encode_frame_impl: every point must recover
    // the uninterrupted bitstream byte-for-byte.
    for cancel_at in 49..total_c_checks {
        let mut pipe_c = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
            .with_chroma_420(true)
            .with_pred_structure(PredStructure::RandomAccess);
        for fy in &frames_y[..4] {
            assert!(
                pipe_c
                    .try_encode_frame_420(fy, &uv, &uv, w)
                    .unwrap()
                    .is_empty()
            );
        }
        let stop_c = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), cancel_at));
        let mut pipe_c = pipe_c.with_stop(ArcStop(std::sync::Arc::clone(&stop_c)));
        let err_c = pipe_c
            .try_flush()
            .expect_err("cancel_at < total_c_checks must cancel");
        assert!(matches!(
            err_c.error(),
            PipelineEncodeError::Cancelled(how_far::StopReason::Cancelled)
        ));
        assert_eq!(stop_c.0.load(Ordering::Relaxed), cancel_at + 1);

        let mut pipe_c = pipe_c.with_stop(how_far::Unstoppable);
        let recovered = pipe_c.try_flush().unwrap();
        assert_eq!(
            recovered, ctrl_c_bytes,
            "byte-exact recovery failed at cancel_at={cancel_at}/{total_c_checks}"
        );
    }

    // Case D: post-commit cancel inside ra_try_release -> encode_frame_impl during
    // try_encode_frame_420 marks the RA pipeline terminal so neither retry nor flush can
    // accept ambiguous state.
    let mut ctrl_d = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    for fy in &frames_y[..trigger_idx] {
        assert!(
            ctrl_d
                .try_encode_frame_420(fy, &uv, &uv, w)
                .unwrap()
                .is_empty()
        );
    }
    let stop_trigger = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), usize::MAX));
    let mut ctrl_d = ctrl_d.with_stop(ArcStop(std::sync::Arc::clone(&stop_trigger)));
    let out_d = ctrl_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .unwrap();
    assert!(!out_d.is_empty());
    let trigger_checks = stop_trigger.0.load(Ordering::Relaxed);
    let post_commit_at = trigger_checks - 2;
    assert!(post_commit_at > 25);

    let mut pipe_d = EncodePipeline::new(w as u32, h as u32, 6, mk_rc(), 1, 16)
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);
    for fy in &frames_y[..trigger_idx] {
        assert!(
            pipe_d
                .try_encode_frame_420(fy, &uv, &uv, w)
                .unwrap()
                .is_empty()
        );
    }
    let stop_d = std::sync::Arc::new(StopAfter(AtomicUsize::new(0), post_commit_at));
    let mut pipe_d = pipe_d.with_stop(ArcStop(std::sync::Arc::clone(&stop_d)));
    let err_d = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("post-commit cancel inside encode_frame_impl must return Cancelled");
    assert!(matches!(
        err_d.error(),
        PipelineEncodeError::Cancelled(how_far::StopReason::Cancelled)
    ));
    assert_eq!(stop_d.0.load(Ordering::Relaxed), post_commit_at + 1);

    let mut pipe_d = pipe_d.with_stop(how_far::Unstoppable);
    let retry_err = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("poisoned RA pipeline must reject subsequent submissions");
    assert!(matches!(
        retry_err.error(),
        PipelineEncodeError::UnsupportedConfig(_)
    ));
    let flush_err = pipe_d
        .try_flush()
        .expect_err("poisoned RA pipeline must reject try_flush");
    assert!(matches!(
        flush_err.error(),
        PipelineEncodeError::UnsupportedConfig(_)
    ));
    let mut pipe_d = pipe_d.with_pred_structure(PredStructure::LowDelay);
    let low_delay_err = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("poisoned RA pipeline must remain rejected even after switching to LowDelay");
    assert!(matches!(
        low_delay_err.error(),
        PipelineEncodeError::UnsupportedConfig(_)
    ));
}
