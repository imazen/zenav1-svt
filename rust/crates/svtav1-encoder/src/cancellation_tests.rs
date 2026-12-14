//! Deterministic cancellation inside post-filter work, independent of wall time.
use crate::{EncodeError, EncodeResult, cdef, deblock, restoration};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

struct StopAfter(AtomicUsize, usize);
impl enough::Stop for StopAfter {
    fn check(&self) -> Result<(), enough::StopReason> {
        if self.0.fetch_add(1, Ordering::Relaxed) >= self.1 {
            Err(enough::StopReason::Cancelled)
        } else {
            Ok(())
        }
    }
    fn may_stop(&self) -> bool {
        true
    }
}

// Count a successful pass, then cancel at EVERY visited checkpoint. Requiring
// multiple checks rejects an implementation that only checks at function entry.
fn exercise<T>(minimum_checks: usize, mut run: impl FnMut(&dyn enough::Stop) -> EncodeResult<T>) {
    let count = StopAfter(AtomicUsize::new(0), usize::MAX);
    assert!(run(&count).is_ok());
    let checks = count.0.load(Ordering::Relaxed);
    assert!(
        checks >= minimum_checks,
        "only {checks} checkpoints, need {minimum_checks}"
    );
    for n in 0..checks {
        let stop = StopAfter(AtomicUsize::new(0), n);
        assert!(
            matches!(run(&stop), Err(e) if matches!(e.error(), EncodeError::Cancelled(enough::StopReason::Cancelled))),
            "checkpoint {n}/{checks} ignored"
        );
        assert_eq!(
            stop.0.load(Ordering::Relaxed),
            n + 1,
            "work continued polling after cancellation"
        );
    }
}

fn pixels(w: usize, h: usize) -> Vec<u8> {
    (0..w * h)
        .map(|i| (96 + (i * 7 + i / w * 3) % 32) as u8)
        .collect()
}

#[test]
fn screen_detection_cancels_within_each_grid_pass() {
    use crate::sc_detect::{ScArm, derive_sc_with_stop};

    let (w, h) = (64, 128);
    let y = pixels(w, h);
    // The detector scans eight 16x16 rows and sixteen 8x8 rows.
    exercise(24, |stop| {
        derive_sc_with_stop(ScArm::Allintra, 6, &y, w, w, h, stop)
    });
}

#[test]
fn cdef_apply_and_search_cancel_within_frame_at_both_depths() {
    let (w, h) = (64, 128);
    let mut geom = deblock::DeblockGeom::new(w, h, w, h);
    for y in (0..h).step_by(8) {
        for x in (0..w).step_by(8) {
            geom.record_block(x, y, 8, 8, false, false);
        }
    }
    let src = pixels(w, h);
    let src10: Vec<u16> = src.iter().map(|&v| u16::from(v) * 4).collect();
    let pick = cdef::CdefPick::single(cdef::CdefFrameParams {
        damping: 4,
        y_strength: 20,
        uv_strength: 0,
    });
    let cfg = cdef::CdefSearchCfg {
        fs: vec![0, 20],
        first_pass_num: 2,
        chroma_search: vec![true, true],
        subsampling: 1,
        zero_fs_cost_bias: 0,
    };
    exercise(3, |stop| {
        cdef::apply_cdef_frame_with_stop(
            &mut src.clone(),
            &mut [],
            &mut [],
            w,
            h,
            false,
            &geom,
            &pick,
            stop,
        )
    });
    exercise(3, |stop| {
        cdef::apply_cdef_frame_hbd_with_stop(
            &mut src10.clone(),
            &mut [],
            &mut [],
            w,
            h,
            false,
            &geom,
            &pick,
            10,
            stop,
        )
    });
    exercise(3, |stop| {
        cdef::cdef_search_still_with_stop(
            &cfg,
            &src,
            &[],
            &[],
            &src,
            &[],
            &[],
            w,
            h,
            false,
            &geom,
            160,
            stop,
        )
    });
    exercise(3, |stop| {
        cdef::cdef_search_still_hbd_with_stop(
            &cfg,
            &src10,
            &[],
            &[],
            &src10,
            &[],
            &[],
            w,
            h,
            false,
            &geom,
            160,
            10,
            stop,
        )
    });
}

#[test]
fn deblock_apply_and_level_search_cancel_within_frame_at_both_depths() {
    let (w, h) = (64, 64);
    let mut geom = deblock::DeblockGeom::new(w, h, w, h);
    for y in (0..h).step_by(8) {
        for x in (0..w).step_by(8) {
            geom.record_block(x, y, 8, 8, false, false);
        }
    }
    let y = pixels(w, h);
    let uv = pixels(w / 2, h / 2);
    let y10: Vec<u16> = y.iter().map(|&v| u16::from(v) * 4).collect();
    let uv10: Vec<u16> = uv.iter().map(|&v| u16::from(v) * 4).collect();
    let levels = deblock::LfLevels {
        levels: [8, 8, 8, 8],
    };
    exercise(4, |stop| {
        deblock::apply_deblock_frame_with_stop(
            &mut y.clone(),
            &mut uv.clone(),
            &mut uv.clone(),
            w,
            h,
            true,
            &geom,
            &levels,
            0,
            stop,
        )
    });
    exercise(4, |stop| {
        deblock::apply_deblock_frame_hbd_with_stop(
            &mut y10.clone(),
            &mut uv10.clone(),
            &mut uv10.clone(),
            w,
            h,
            true,
            &geom,
            &levels,
            0,
            10,
            stop,
        )
    });
    let input = deblock::DlfSearchInput {
        y_src: &y,
        u_src: &uv,
        v_src: &uv,
        y_recon: &y,
        u_recon: &uv,
        v_recon: &uv,
        width: w,
        height: h,
        chroma_420: true,
        geom: &geom,
        early_exit_convergence: 0,
        sharpness: 0,
        bit_depth: 8,
    };
    let input10 = deblock::DlfSearchInput {
        y_src: &y10,
        u_src: &uv10,
        v_src: &uv10,
        y_recon: &y10,
        u_recon: &uv10,
        v_recon: &uv10,
        width: w,
        height: h,
        chroma_420: true,
        geom: &geom,
        early_exit_convergence: 0,
        sharpness: 0,
        bit_depth: 10,
    };
    exercise(3, |stop| {
        deblock::pick_filter_levels_full_image_with_stop(
            &input,
            &deblock::key_frame_pick_inputs(0, 8),
            stop,
        )
    });
    exercise(3, |stop| {
        deblock::pick_filter_levels_full_image_with_stop(
            &input10,
            &deblock::key_frame_pick_inputs(0, 10),
            stop,
        )
    });
}

fn restoration_checks<P: restoration::LrPixel>(src: &[P], bd: u8) {
    let (w, h) = (384, 64);
    let wn = restoration::wn_filter_ctrls_allintra(6);
    let sg = crate::port_lr_level::SgFilterCtrls::default();
    exercise(8, |stop| {
        restoration::search_restoration_still_bd_with_stop(
            &wn,
            &sg,
            src,
            &[],
            &[],
            src,
            &[],
            &[],
            w,
            h,
            false,
            1000,
            bd,
            stop,
            crate::reference::SvtReference::Mainline431,
        )
    });
    let mut info = restoration::search_restoration_still_bd(
        &wn,
        &sg,
        src,
        &[],
        &[],
        src,
        &[],
        &[],
        w,
        h,
        false,
        1000,
        bd,
    )
    .unwrap();
    // Force a real apply walk: identical source/recon can legitimately choose NONE.
    info.planes[0].frame_rtype = svtav1_dsp::restoration::RESTORE_WIENER;
    for unit in &mut info.planes[0].units {
        unit.rtype = svtav1_dsp::restoration::RESTORE_WIENER;
    }
    let boundaries =
        restoration::save_lr_boundaries_bd(src, &[], &[], src, &[], &[], w, h, w, w / 2, false);
    exercise(6, |stop| {
        restoration::apply_restoration_frame_bd_with_stop(
            &mut src.to_vec(),
            &mut [],
            &mut [],
            w,
            h,
            w,
            w / 2,
            false,
            &info,
            &boundaries,
            bd,
            stop,
        )
    });
}

#[test]
fn restoration_search_and_apply_cancel_between_units_at_both_depths() {
    let src = pixels(384, 64);
    restoration_checks(&src, 8);
    let src10: Vec<u16> = src.iter().map(|&v| u16::from(v) * 4).collect();
    restoration_checks(&src10, 10);
}

// --- MD-walk cancellation (the FunnelCtx::stop_hit latch) ------------------

/// Cloneable probe token so the test can read the poll count after the
/// pipeline owns one handle.
#[derive(Clone)]
struct ArcStopAfter(alloc::sync::Arc<AtomicUsize>, usize);
impl enough::Stop for ArcStopAfter {
    fn check(&self) -> Result<(), enough::StopReason> {
        if self.0.fetch_add(1, Ordering::Relaxed) >= self.1 {
            Err(enough::StopReason::Cancelled)
        } else {
            Ok(())
        }
    }
    fn may_stop(&self) -> bool {
        true
    }
}

/// The funnel carries its own checkpoints: `FunnelCtx::stop_hit` inside
/// `DepthWalk::pick`'s shape loop and `encode_fixed_tree`'s node loop. A
/// token armed past the per-SB head check must still abort the encode —
/// and the latched `cancelled` flag must stop the walk from polling on
/// (the count stays at exactly n+1 once propagation runs `?` past the
/// remaining per-SB guards).
#[test]
fn md_walk_cancels_inside_a_superblock() {
    use crate::pipeline::EncodePipeline;
    use crate::rate_control::RcConfig;

    let (w, h) = (64usize, 64usize);
    let y = pixels(w, h);
    let uv = pixels(w / 2, h / 2);
    // preset 8 -> the still arm's `encode_fixed_tree`; preset 0 -> the
    // PD1 `DepthWalk`. Both funnel their leaf evals through `stop_hit`.
    for preset in [8u8, 0] {
        // Find where the pre-walk checkpoints end: arm past each one in
        // turn. If a value of n lands inside the walk, the encode still
        // returns Cancelled — that IS the test.
        let probe = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), usize::MAX);
        let total = {
            let mut p = EncodePipeline::new(
                w as u32,
                h as u32,
                preset,
                RcConfig {
                    qp: 40,
                    ..RcConfig::default()
                },
                0,
                1,
            )
            .with_chroma_420(true)
            .with_stop(probe.clone());
            p.try_encode_frame_420(&y, &uv, &uv, w)
                .expect("unstoppable run");
            probe.0.load(Ordering::Relaxed)
        };
        assert!(total > 8, "preset {preset}: only {total} checkpoints");
        for n in [2usize, 6, 10, 24, 48, total / 2, total - 2] {
            if n >= total {
                continue;
            }
            let stop = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), n);
            let count = stop.clone();
            let mut p = EncodePipeline::new(
                w as u32,
                h as u32,
                preset,
                RcConfig {
                    qp: 40,
                    ..RcConfig::default()
                },
                0,
                1,
            )
            .with_chroma_420(true)
            .with_stop(stop);
            let r = p.try_encode_frame_420(&y, &uv, &uv, w);
            assert!(
                matches!(r, Err(e) if matches!(e.error(), EncodeError::Cancelled(enough::StopReason::Cancelled))),
                "preset {preset} checkpoint {n}/{total} ignored"
            );
            assert_eq!(
                count.0.load(Ordering::Relaxed),
                n + 1,
                "preset {preset} n={n}: work polled the token after it fired"
            );
        }
    }
}

/// A token that is armed (`may_stop() == true`, so every funnel/pipeline
/// guard actually runs `check()`) but never fires must produce byte-identical
/// output to no token at all — the polling path is byte-inert by
/// construction, and this test is what makes that an empirical contract a
/// refactor cannot silently break. The probe's poll count is also asserted
/// nonzero, so the test cannot pass vacuously on a path nobody checks.
#[test]
fn armed_stop_token_is_byte_inert() {
    use crate::pipeline::EncodePipeline;
    use crate::rate_control::RcConfig;

    let (w, h) = (96usize, 96usize);
    let y = pixels(w, h);
    let uv = pixels(w / 2, h / 2);
    for preset in [8u8, 0] {
        let build = || {
            EncodePipeline::new(
                w as u32,
                h as u32,
                preset,
                RcConfig {
                    qp: 40,
                    ..RcConfig::default()
                },
                0,
                1,
            )
            .with_chroma_420(true)
        };
        let plain = build()
            .try_encode_frame_420(&y, &uv, &uv, w)
            .expect("plain encode");
        let stop = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), usize::MAX);
        let probes = stop.clone();
        let armed = build()
            .with_stop(stop)
            .try_encode_frame_420(&y, &uv, &uv, w)
            .expect("armed-never-fires encode");
        assert_eq!(
            plain, armed,
            "preset {preset}: a live stop token changed the bitstream"
        );
        assert!(
            probes.0.load(Ordering::Relaxed) > 0,
            "preset {preset}: no stop checks ran — the test proved nothing"
        );
    }
}

#[test]
fn strided_restoration_and_odd_decoder_recon_cancel_cleanly() {
    use crate::pipeline::EncodePipeline;
    use crate::rate_control::RcConfig;
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    // 1. Non-8-aligned 4:4:4 still (70x66, bd10): exercises strided tight_plane +
    // apply_restoration_frame_bd_with_stop + pack_phase publication guard.
    let (w444, h444) = (70usize, 66usize);
    let y10: Vec<u16> = (0..w444 * h444)
        .map(|i| (((i / w444) * 9 + (i % w444) * 5) & 0x3ff) as u16)
        .collect();
    let u10: Vec<u16> = (0..w444 * h444)
        .map(|i| (256 + (((i * 7) / w444) & 0x1ff)) as u16)
        .collect();
    let v10: Vec<u16> = (0..w444 * h444)
        .map(|i| (768usize.saturating_sub((i * 5) & 0x1ff)) as u16)
        .collect();

    let count = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), usize::MAX);
    let mut ref_p = EncodePipeline::new(
        w444 as u32,
        h444 as u32,
        2,
        RcConfig {
            qp: 35,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(10)
    .with_reference(SvtReference::Ratchet)
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_recon_output(true)
    .with_stop(count.clone());
    ref_p
        .try_encode_frame_444_hbd(&y10, &u10, &v10, w444)
        .expect("strided 70x66 444 bd10 control");
    assert!(
        ref_p.last_lr_unit_size.is_some(),
        "70x66 p2 must exercise restoration search"
    );
    let total = count.0.load(Ordering::Relaxed);
    // Cancel in restoration / publication tail (last 6 checkpoints include pub boundary total - 1).
    for n in [total - 6, total - 1] {
        let stop = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), n);
        let probe = stop.clone();
        let mut p = EncodePipeline::new(
            w444 as u32,
            h444 as u32,
            2,
            RcConfig {
                qp: 35,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(10)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_recon_output(true)
        .with_stop(stop);
        let err = p
            .try_encode_frame_444_hbd(&y10, &u10, &v10, w444)
            .expect_err("expected strided restoration/publication cancel");
        assert!(matches!(err.error(), EncodeError::Cancelled(_)));
        assert_eq!(probe.0.load(Ordering::Relaxed), n + 1);
        assert_eq!(p.frame_count, 0);
        assert!(p.last_recon.is_none());
        assert!(p.last_recon10_final.is_none());
    }

    // 2. Odd-dimension 4:2:0 still with recon_output=true: exercises decoder_chroma_recon_stage.
    let (w420, h420) = (65usize, 67usize);
    let y8 = pixels(w420, h420);
    let uv8 = pixels(w420.div_ceil(2), h420.div_ceil(2));
    let count420 = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), usize::MAX);
    let mut ref_odd = EncodePipeline::new(
        w420 as u32,
        h420 as u32,
        6,
        RcConfig {
            qp: 35,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true)
    .with_recon_output(true)
    .with_stop(count420.clone());
    ref_odd
        .try_encode_frame_420(&y8, &uv8, &uv8, w420)
        .expect("odd 65x67 420 control");
    let total420 = count420.0.load(Ordering::Relaxed);
    for n in [total420 - 3, total420 - 2, total420 - 1] {
        let stop = ArcStopAfter(alloc::sync::Arc::new(AtomicUsize::new(0)), n);
        let probe = stop.clone();
        let mut p = EncodePipeline::new(
            w420 as u32,
            h420 as u32,
            6,
            RcConfig {
                qp: 35,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_chroma_420(true)
        .with_recon_output(true)
        .with_stop(stop);
        let err = p
            .try_encode_frame_420(&y8, &uv8, &uv8, w420)
            .expect_err("expected odd decoder_chroma_recon_stage / publication cancel");
        assert!(matches!(err.error(), EncodeError::Cancelled(_)));
        assert_eq!(probe.0.load(Ordering::Relaxed), n + 1);
        assert_eq!(p.frame_count, 0);
        assert!(p.last_recon.is_none());
    }
}

#[cfg(feature = "std")]
#[test]
fn multi_wave_tile_cancel_joins_active_wave_and_suppresses_later_waves() {
    use crate::pipeline::EncodePipeline;
    use crate::rate_control::RcConfig;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use std::thread::ThreadId;

    struct WaveStop {
        count: AtomicUsize,
        limit: usize,
        main_tid: ThreadId,
        worker_tids: Mutex<HashSet<ThreadId>>,
    }
    #[derive(Clone)]
    struct ArcWaveStop(Arc<WaveStop>);
    impl enough::Stop for ArcWaveStop {
        fn may_stop(&self) -> bool {
            true
        }
        fn check(&self) -> Result<(), enough::StopReason> {
            let tid = std::thread::current().id();
            if tid != self.0.main_tid {
                self.0
                    .worker_tids
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(tid);
            }
            if self.0.count.fetch_add(1, Ordering::AcqRel) >= self.0.limit {
                Err(enough::StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }

    // 512x256 with 2x4 = 8 tiles and thread_count = 2 => 4 waves of 2 workers each.
    let (w, h) = (512usize, 256usize);
    let y = pixels(w, h);
    let uv = pixels(w / 2, h / 2);

    let full_stop = ArcWaveStop(Arc::new(WaveStop {
        count: AtomicUsize::new(0),
        limit: usize::MAX,
        main_tid: std::thread::current().id(),
        worker_tids: Mutex::new(HashSet::new()),
    }));
    let mut ctrl = EncodePipeline::new(
        w as u32,
        h as u32,
        8,
        RcConfig {
            qp: 40,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true)
    .with_tile_rows_log2(1)
    .with_tile_cols_log2(2)
    .with_thread_count(2)
    .with_stop(full_stop.clone());
    ctrl.try_encode_frame_420(&y, &uv, &uv, w)
        .expect("healthy 8-tile 4-wave encode");
    assert_eq!(
        full_stop
            .0
            .worker_tids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        8,
        "healthy 8-tile run with thread_count=2 must spawn 8 worker threads across 4 waves"
    );

    // Cancel after the first worker checks inside wave 0 (preamble + 2 entry checks + ~12 polls).
    let cancel_stop = ArcWaveStop(Arc::new(WaveStop {
        count: AtomicUsize::new(0),
        limit: 12,
        main_tid: std::thread::current().id(),
        worker_tids: Mutex::new(HashSet::new()),
    }));
    let mut pipe = EncodePipeline::new(
        w as u32,
        h as u32,
        8,
        RcConfig {
            qp: 40,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true)
    .with_tile_rows_log2(1)
    .with_tile_cols_log2(2)
    .with_thread_count(2)
    .with_recon_output(true)
    .with_stop(cancel_stop.clone());
    let err = pipe
        .try_encode_frame_420(&y, &uv, &uv, w)
        .expect_err("wave 0 cancel must abort before launching waves 1..3");
    assert!(matches!(err.error(), EncodeError::Cancelled(_)));
    let tids = cancel_stop
        .0
        .worker_tids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert!(
        (1..=2).contains(&tids),
        "wave 0 cancellation must spawn only 1..=2 wave-0 workers (got {tids})"
    );
    assert_eq!(pipe.frame_count, 0);
    assert!(pipe.last_recon.is_none());
}

#[cfg(feature = "std")]
#[test]
fn low_delay_cqp_reused_filter_stop_preserves_state_and_retry_matches_control() {
    use crate::pipeline::EncodePipeline;
    use crate::rate_control::{RcConfig, RcMode};
    use alloc::sync::Arc;

    let (w, h) = (128usize, 128usize);
    let mk_frame = |shift: usize| -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let y = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let sx = x.saturating_sub(shift);
                (((y * 255 / h) ^ ((sx * 3) & 0x3f)) + ((sx ^ y) & 15)) as u8
            })
            .collect();
        let uv: Vec<u8> = (0..(w / 2) * (h / 2))
            .map(|i| {
                let (x, y) = (i % (w / 2), i / (w / 2));
                let sx = x.saturating_sub(shift / 2);
                (96 + (((sx * 5 + y * 3) ^ shift) & 0x3f)) as u8
            })
            .collect();
        (y, uv.clone(), uv)
    };
    let (y0, u0, v0) = mk_frame(0);
    let (y1, u1, v1) = mk_frame(4);
    let (y2, u2, v2) = mk_frame(8);

    let count_f1 = ArcStopAfter(Arc::new(AtomicUsize::new(0)), usize::MAX);
    let mut ctrl = EncodePipeline::new(
        w as u32,
        h as u32,
        4,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 35,
            ..RcConfig::default()
        },
        0,
        16,
    )
    .with_chroma_420(true)
    .with_recon_output(true);
    let ctrl_obu0 = ctrl.try_encode_frame_420(&y0, &u0, &v0, w).unwrap();
    ctrl.stop = almost_enough::StopToken::new(count_f1.clone());
    let ctrl_obu1 = ctrl.try_encode_frame_420(&y1, &u1, &v1, w).unwrap();
    let total_f1 = count_f1.0.load(Ordering::Relaxed);
    assert!(
        ctrl.last_cdef_signaled.is_some() && ctrl.last_lr_unit_size.is_some(),
        "frame 1 must reach CDEF and LR downstream filters"
    );
    ctrl.stop = almost_enough::StopToken::new(enough::Unstoppable);
    let ctrl_obu2 = ctrl.try_encode_frame_420(&y2, &u2, &v2, w).unwrap();

    let mut pipe = EncodePipeline::new(
        w as u32,
        h as u32,
        4,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 35,
            ..RcConfig::default()
        },
        0,
        16,
    )
    .with_chroma_420(true)
    .with_recon_output(true);
    let obu0 = pipe.try_encode_frame_420(&y0, &u0, &v0, w).unwrap();
    assert_eq!(obu0, ctrl_obu0);

    // Snapshot every observable publication, diagnostic, queue, RC, and DPB field after frame 0.
    let snap_last_recon = pipe.last_recon.clone();
    let snap_last_recon10_final = pipe.last_recon10_final.clone();
    let snap_last_unfilt = pipe.last_recon_unfiltered.clone();
    let snap_last_pre_cdef = pipe.last_recon_pre_cdef.clone();
    let snap_display_order = pipe.last_recon_display_order;
    let snap_recon_frames = pipe.recon_frames.clone();
    let snap_cdef_signaled = pipe.last_cdef_signaled;
    let snap_cdef_stats = pipe.last_cdef_stats;
    let snap_lr_unit = pipe.last_lr_unit_size;
    let snap_lr_stats = pipe.last_lr_stats;
    let snap_frame_count = pipe.frame_count;
    let snap_rc_frames = pipe.rc_state.total_frames;
    let snap_rc_bits = pipe.rc_state.total_bits;
    let snap_dpb_count = pipe.dpb.occupied_slots();
    let snap_dpb: Vec<_> = (0..8)
        .map(|s| {
            pipe.dpb.get(s).map(|rf| {
                (
                    rf.display_order,
                    rf.order_hint,
                    rf.y_plane.clone(),
                    rf.u_plane.clone(),
                    rf.v_plane.clone(),
                )
            })
        })
        .collect();

    // Cancel frame 1 at downstream filter search (total_f1 - 6) and publication boundary (total_f1 - 1).
    for n in [total_f1 - 6, total_f1 - 1] {
        let stop = ArcStopAfter(Arc::new(AtomicUsize::new(0)), n);
        let probe = stop.clone();
        pipe.stop = almost_enough::StopToken::new(stop);
        let err = pipe
            .try_encode_frame_420(&y1, &u1, &v1, w)
            .expect_err("reused low-delay CQP frame 1 must cancel cleanly");
        assert!(matches!(err.error(), EncodeError::Cancelled(_)));
        assert_eq!(probe.0.load(Ordering::Relaxed), n + 1);
        assert_eq!(pipe.frame_count, snap_frame_count);
        assert_eq!(pipe.rc_state.total_frames, snap_rc_frames);
        assert_eq!(pipe.rc_state.total_bits, snap_rc_bits);
        assert_eq!(pipe.last_recon, snap_last_recon);
        assert_eq!(pipe.last_recon10_final, snap_last_recon10_final);
        assert_eq!(pipe.last_recon_unfiltered, snap_last_unfilt);
        assert_eq!(pipe.last_recon_pre_cdef, snap_last_pre_cdef);
        assert_eq!(pipe.last_recon_display_order, snap_display_order);
        assert_eq!(pipe.recon_frames, snap_recon_frames);
        assert_eq!(pipe.last_cdef_signaled, snap_cdef_signaled);
        assert_eq!(pipe.last_cdef_stats, snap_cdef_stats);
        assert_eq!(pipe.last_lr_unit_size, snap_lr_unit);
        assert_eq!(pipe.last_lr_stats, snap_lr_stats);
        assert_eq!(pipe.dpb.occupied_slots(), snap_dpb_count);
        let cur_dpb: Vec<_> = (0..8)
            .map(|s| {
                pipe.dpb.get(s).map(|rf| {
                    (
                        rf.display_order,
                        rf.order_hint,
                        rf.y_plane.clone(),
                        rf.u_plane.clone(),
                        rf.v_plane.clone(),
                    )
                })
            })
            .collect();
        assert_eq!(cur_dpb, snap_dpb);
    }

    // Disarm stop token and retry frame 1 + encode frame 2: must match uninterrupted control bit-for-bit.
    pipe.stop = almost_enough::StopToken::new(enough::Unstoppable);
    let retry_obu1 = pipe.try_encode_frame_420(&y1, &u1, &v1, w).unwrap();
    let retry_obu2 = pipe.try_encode_frame_420(&y2, &u2, &v2, w).unwrap();
    assert_eq!(retry_obu1, ctrl_obu1);
    assert_eq!(retry_obu2, ctrl_obu2);
    assert_eq!(pipe.last_recon, ctrl.last_recon);
    assert_eq!(pipe.recon_frames, ctrl.recon_frames);
}

#[test]
fn random_access_tpl_screen_detection_cancels_cleanly() {
    use crate::pipeline::EncodePipeline;
    use crate::port_picstruct::PredStructure;
    use crate::rate_control::{RcConfig, RcMode};
    use alloc::sync::Arc;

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

    let stop_a = ArcStopAfter(Arc::new(AtomicUsize::new(0)), 12);
    let probe_a = stop_a.clone();
    pipe_a.stop = almost_enough::StopToken::new(stop_a);
    let err_a = pipe_a
        .try_flush()
        .expect_err("RA TPL screen detection in try_flush must cancel at grid-row checkpoint");
    assert!(matches!(
        err_a.error(),
        EncodeError::Cancelled(enough::StopReason::Cancelled)
    ));
    assert_eq!(probe_a.0.load(Ordering::Relaxed), 13);
    assert_eq!(pipe_a.frame_count, 0);

    pipe_a.stop = almost_enough::StopToken::new(enough::Unstoppable);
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
    let stop_b = ArcStopAfter(Arc::new(AtomicUsize::new(0)), 12);
    let probe_b = stop_b.clone();
    pipe_b.stop = almost_enough::StopToken::new(stop_b);
    let err_b = pipe_b
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("RA TPL screen detection in ra_try_release must cancel cleanly");
    assert!(matches!(
        err_b.error(),
        EncodeError::Cancelled(enough::StopReason::Cancelled)
    ));
    assert_eq!(probe_b.0.load(Ordering::Relaxed), 13);
    assert_eq!(pipe_b.frame_count, 0);

    pipe_b.stop = almost_enough::StopToken::new(enough::Unstoppable);
    for fy in &frames_y[trigger_idx..] {
        recovered_b_bytes.extend_from_slice(&pipe_b.try_encode_frame_420(fy, &uv, &uv, w).unwrap());
    }
    recovered_b_bytes.extend_from_slice(&pipe_b.try_flush().unwrap());
    assert_eq!(recovered_b_bytes, ctrl_b_bytes);

    // Case C: multi-window try_flush cancel BOTH (i) in a later window's run_tpl_stage
    // and (ii) post-commit mid-window inside encode_frame_impl after >= 1 member of
    // that multi-frame window already emitted into ra_pending_out -> disarm -> try_flush
    // recovers byte-exact parity in both cases.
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
    let stop_total = ArcStopAfter(Arc::new(AtomicUsize::new(0)), usize::MAX);
    let probe_total = stop_total.clone();
    ctrl_c.stop = almost_enough::StopToken::new(stop_total);
    let ctrl_c_bytes = ctrl_c.try_flush().unwrap();
    let total_c_checks = probe_total.0.load(Ordering::Relaxed);
    assert!(!ctrl_c_bytes.is_empty());

    let mut saw_window2_post_commit_mid = false;
    let mut saw_window3_pre_commit = false;
    for cancel_at in (1..total_c_checks).rev() {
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
        let stop_c = ArcStopAfter(Arc::new(AtomicUsize::new(0)), cancel_at);
        let probe_c = stop_c.clone();
        pipe_c.stop = almost_enough::StopToken::new(stop_c);
        let err_c = pipe_c
            .try_flush()
            .expect_err("cancel_at < total_c_checks must cancel");
        assert!(matches!(
            err_c.error(),
            EncodeError::Cancelled(enough::StopReason::Cancelled)
        ));
        assert_eq!(probe_c.0.load(Ordering::Relaxed), cancel_at + 1);

        let is_window3_pre = !saw_window3_pre_commit
            && pipe_c.ra_in_flight.is_none()
            && !pipe_c.ra_pending_out.is_empty()
            && pipe_c.ra_input.len() == 1
            && pipe_c.frame_count == 3;
        let is_window2_post_mid = !saw_window2_post_commit_mid
            && pipe_c
                .ra_in_flight
                .as_ref()
                .is_some_and(|w| !w.emit_delayed_intra_first || w.emit_pos > 0)
            && !pipe_c.ra_pending_out.is_empty()
            && pipe_c.ra_input.len() == 1
            && pipe_c.frame_count >= 1
            && pipe_c.frame_count < 3;

        if is_window3_pre || is_window2_post_mid {
            pipe_c.stop = almost_enough::StopToken::new(enough::Unstoppable);
            let recovered_c_bytes = pipe_c.try_flush().unwrap();
            assert_eq!(recovered_c_bytes, ctrl_c_bytes);
            assert!(pipe_c.ra_pending_out.is_empty());
            assert!(pipe_c.ra_in_flight.is_none());
            if is_window3_pre {
                saw_window3_pre_commit = true;
            }
            if is_window2_post_mid {
                saw_window2_post_commit_mid = true;
            }
            if saw_window3_pre_commit && saw_window2_post_commit_mid {
                break;
            }
        }
    }
    assert!(
        saw_window3_pre_commit,
        "final window run_tpl_stage cancel must preserve earlier ra_pending_out bytes"
    );
    assert!(
        saw_window2_post_commit_mid,
        "mid-window encode_frame_impl cancel after partial emit must recover byte-exact output"
    );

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
    let stop_trigger = ArcStopAfter(Arc::new(AtomicUsize::new(0)), usize::MAX);
    let probe_trigger = stop_trigger.clone();
    ctrl_d.stop = almost_enough::StopToken::new(stop_trigger);
    let out_d = ctrl_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .unwrap();
    assert!(!out_d.is_empty());
    let trigger_checks = probe_trigger.0.load(Ordering::Relaxed);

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
    // Cancel near the end of trigger_idx's release (well past pre-commit rollback).
    let post_commit_at = trigger_checks - 2;
    assert!(post_commit_at > 25);
    let stop_d = ArcStopAfter(Arc::new(AtomicUsize::new(0)), post_commit_at);
    let probe_d = stop_d.clone();
    pipe_d.stop = almost_enough::StopToken::new(stop_d);
    let err_d = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("post-commit cancel inside encode_frame_impl must return Cancelled");
    assert!(matches!(
        err_d.error(),
        EncodeError::Cancelled(enough::StopReason::Cancelled)
    ));
    assert_eq!(probe_d.0.load(Ordering::Relaxed), post_commit_at + 1);
    assert!(pipe_d.ra_poisoned);
    assert!(pipe_d.ra_in_flight.is_none());
    assert!(pipe_d.ra_pending_out.is_empty());
    assert!(pipe_d.ra_input.is_empty());

    pipe_d.stop = almost_enough::StopToken::new(enough::Unstoppable);
    let retry_err = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("poisoned RA pipeline must reject subsequent submissions");
    assert!(matches!(
        retry_err.error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let flush_err = pipe_d
        .try_flush()
        .expect_err("poisoned RA pipeline must reject try_flush");
    assert!(matches!(
        flush_err.error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let mut pipe_d = pipe_d.with_pred_structure(PredStructure::LowDelay);
    let low_delay_err = pipe_d
        .try_encode_frame_420(&frames_y[trigger_idx], &uv, &uv, w)
        .expect_err("poisoned RA pipeline must remain rejected even after switching to LowDelay");
    assert!(matches!(
        low_delay_err.error(),
        EncodeError::UnsupportedConfig(_)
    ));
}
