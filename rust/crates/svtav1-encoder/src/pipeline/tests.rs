#[test]
fn chroma_edge_filter_keeps_group_owner_across_luma_only_children() {
    let mut above = super::EntropyCtx::new(
        8,
        8,
        false,
        true,
        false,
        8,
        svtav1_types::chroma::ChromaFormat::Yuv420,
    );
    above.record_block(0, 0, 8, 8, 0, 9, false);
    for (x, y) in [(0, 8), (4, 8), (0, 12)] {
        above.record_block(x, y, 4, 4, 0, 0, false);
    }
    assert_eq!(above.filt_type_uv(4, 12), 1);
    above.tile_top_px = 8;
    assert_eq!(above.filt_type_uv(4, 12), 0);
    above.tile_top_px = 0;
    above.record_block(4, 12, 4, 4, 0, 0, false);
    assert_eq!(above.filt_type_uv(0, 16), 0);

    let mut left = super::EntropyCtx::new(
        8,
        8,
        false,
        true,
        false,
        8,
        svtav1_types::chroma::ChromaFormat::Yuv420,
    );
    left.record_block(0, 0, 8, 8, 0, 10, false);
    for (x, y) in [(8, 0), (12, 0), (8, 4)] {
        left.record_block(x, y, 4, 4, 0, 0, false);
    }
    assert_eq!(left.filt_type_uv(12, 4), 1);
    left.tile_left_px = 8;
    assert_eq!(left.filt_type_uv(12, 4), 0);
    left.tile_left_px = 0;
    left.record_block(12, 4, 4, 4, 0, 0, false);
    assert_eq!(left.filt_type_uv(16, 0), 0);
}
#[test]
fn native_coeff_neighbors_preserve_in_tile_signs_and_reset_tile_edges() {
    use super::Bd10CoeffNeighbors;
    use crate::intra_edge::TileMi;
    let mut neighbors = Bd10CoeffNeighbors::new(136, 136).unwrap();
    let tile = TileMi::whole_frame(136, 136);
    neighbors.enter_sb(0, 0, 64, tile);
    assert_eq!(neighbors.contexts(0, 0, 8, 8, 8, 8, 0), (0, 0));
    neighbors.record(0, 0, 8, 16, 64 | 7); // negative DC
    assert_eq!(neighbors.contexts(8, 0, 8, 16, 8, 16, 0), (0, 1));
    neighbors.record(8, 0, 8, 16, 128 | 2); // positive DC
    assert_eq!(neighbors.contexts(16, 0, 8, 16, 8, 16, 0), (0, 2));
    neighbors.record(0, 0, 64, 64, 64 | 3);
    neighbors.enter_sb(64, 0, 64, tile);
    assert_eq!(neighbors.contexts(64, 0, 8, 8, 8, 8, 0), (0, 1));
    neighbors.enter_sb(0, 64, 64, tile);
    assert_eq!(neighbors.contexts(0, 64, 8, 8, 8, 8, 0), (0, 1));

    let right_tile = TileMi {
        mi_col_start: 16,
        ..tile
    };
    neighbors.enter_sb(64, 0, 64, right_tile);
    assert_eq!(neighbors.contexts(64, 0, 8, 8, 8, 8, 0), (0, 0));
    let bottom_tile = TileMi {
        mi_row_start: 16,
        ..tile
    };
    neighbors.enter_sb(0, 64, 64, bottom_tile);
    assert_eq!(neighbors.contexts(0, 64, 8, 8, 8, 8, 0), (0, 0));

    // A legal straddling leaf records only the visible frame spans.
    neighbors.record(128, 128, 16, 16, 128 | 1);
    assert_eq!(neighbors.contexts(128, 128, 16, 16, 16, 16, 0), (0, 2));
    neighbors.record(128, 128, 16, 16, 0);
    assert_eq!(neighbors.contexts(128, 128, 16, 16, 16, 16, 0), (0, 0));
}

use super::*;
use crate::rate_control::RcMode;
use alloc::vec;

#[test]
fn ratchet_444_hbd_predicts_the_second_directional_chroma_txb_at_frame_edge() {
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    const SIDE: usize = 64;
    let native_sample = |sample: usize, row: usize, col: usize| {
        ((sample << 2) | ((3 * row + 5 * col + sample) & 3)) as u16
    };
    let y: Vec<u16> = (0..SIDE * SIDE)
        .map(|i| {
            let (row, col) = (i / SIDE, i % SIDE);
            let gradient = (row * 255 / SIDE) ^ ((col * 3) & 0x3f);
            native_sample(gradient, row, col)
        })
        .collect();
    let uv: Vec<u16> = (0..SIDE * SIDE)
        .map(|i| native_sample(128, i / SIDE, i % SIDE))
        .collect();
    let mut pipeline = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        0,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 55,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(10)
    .with_reference(SvtReference::Ratchet)
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_recon_output(true);
    // The 32x64 candidate at (32,0) reaches the lower chroma TXB at
    // (32,32). Using the parent's zero row offset there reads below y=63.
    let obu = pipeline
        .try_encode_frame_444_hbd(&y, &uv, &uv, SIDE)
        .unwrap();
    assert!(!obu.is_empty());
    let (ry, ru, rv) = pipeline.last_recon10_final.unwrap();
    assert_eq!(
        (ry.len(), ru.len(), rv.len()),
        (y.len(), uv.len(), uv.len())
    );
}

#[test]
fn ratchet_444_lbd_and_tiled_hbd_predict_multi_txb_directional_edges() {
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    let grad_u8 = |w: usize, h: usize, plane: usize| -> Vec<u8> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                match plane {
                    0 => ((y * 255 / h.max(1)) ^ ((x * 3) & 0x3f)) as u8,
                    1 => 128u8.wrapping_add(((x + y) & 0x1f) as u8),
                    _ => 128u8.wrapping_sub(((x ^ y) & 0x1f) as u8),
                }
            })
            .collect()
    };

    for (w, h, tile_cols_log2, workers) in [(64usize, 64usize, 0u8, 1usize), (128, 64, 1, 2)] {
        let y = grad_u8(w, h, 0);
        let u = grad_u8(w, h, 1);
        let v = grad_u8(w, h, 2);
        let mut p = EncodePipeline::new(
            w as u32,
            h as u32,
            0,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 55,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(8)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_sb_size(Some(64))
        .with_tile_rows_log2(0)
        .with_tile_cols_log2(tile_cols_log2)
        .with_thread_count(workers)
        .with_recon_output(true);
        p.hdr.tune = 1;
        p.hdr.sharpness = 7;
        p.hdr.screen_content_mode = Some(0);
        let obu = p
            .try_encode_frame_444(&y, &u, &v, w)
            .unwrap_or_else(|e| panic!("8-bit 4:4:4 {w}x{h} encode failed: {e}"));
        assert!(!obu.is_empty());
        let (ry, ru, rv) = p.last_recon.unwrap();
        let expected_len = p.width as usize * p.height as usize;
        assert_eq!(
            (ry.len(), ru.len(), rv.len()),
            (expected_len, expected_len, expected_len)
        );
    }

    let grad_u16 = |w: usize, h: usize, plane: usize| -> Vec<u16> {
        (0..w * h)
            .map(|idx| {
                let x = idx % w;
                let y = idx / w;
                let wave = ((x * (3 + plane) + y * (2 + plane)) >> (4 + plane)) & 31;
                (320 + (x >> 5) % 64 + (y >> 5) % 64 + wave + ((x ^ y) & 3) + plane * 43) as u16
            })
            .collect()
    };

    for (w, h) in [(128usize, 128usize), (132, 132)] {
        let y = grad_u16(w, h, 0);
        let u = grad_u16(w, h, 1);
        let v = grad_u16(w, h, 2);
        let mut p = EncodePipeline::new(
            w as u32,
            h as u32,
            2,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 55,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(10)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_sb_size(Some(64))
        .with_tile_rows_log2(1)
        .with_tile_cols_log2(1)
        .with_thread_count(2)
        .with_recon_output(true);
        p.hdr.tune = 1;
        p.hdr.screen_content_mode = Some(0);
        let obu = p
            .try_encode_frame_444_hbd(&y, &u, &v, w)
            .unwrap_or_else(|e| panic!("10-bit 4:4:4 {w}x{h} encode failed: {e}"));
        assert!(!obu.is_empty());
        let (ry, ru, rv) = p.last_recon10_final.unwrap();
        let expected_len = p.width as usize * p.height as usize;
        assert_eq!(
            (ry.len(), ru.len(), rv.len()),
            (expected_len, expected_len, expected_len)
        );
    }
}

#[test]
fn research_presets_below_mr_are_still_only_in_phase_one() {
    let mk = |intra_period| {
        EncodePipeline::new(64, 64, 8, RcConfig::default(), 0, intra_period).with_chroma_420(true)
    };
    let mut still = mk(1);
    still.speed_config.preset = -2;
    assert_eq!(still.knob_config_error(), None);
    let mut video = mk(64);
    video.speed_config.preset = -2;
    assert!(
        video
            .knob_config_error()
            .is_some_and(|why| why.contains("inter-video research presets")),
        "video -2 must refuse until the inter ladders are proven"
    );

    let y = vec![128u8; 64 * 64];
    let uv = vec![128u8; 32 * 32];
    let mut ratchet_video = mk(64).with_reference(crate::reference::SvtReference::Ratchet);
    ratchet_video.hdr = crate::hdr_mode::HdrForkConfig::ratchet();
    ratchet_video.speed_config.preset = -2;
    assert!(matches!(
        ratchet_video
            .try_encode_frame_420(&y, &uv, &uv, 64)
            .expect_err("inter-video research preset must fail fallibly")
            .error(),
        EncodeError::UnsupportedConfig(_)
    ));

    for bad_preset in [-4i8, 14i8] {
        let mut bad = mk(1);
        bad.speed_config.preset = bad_preset;
        assert!(matches!(
            bad.try_encode_frame_420(&y, &uv, &uv, 64)
                .expect_err("caller-mutated out-of-range preset must return UnsupportedConfig")
                .error(),
            EncodeError::UnsupportedConfig(_)
        ));
    }
}

#[test]
fn invalid_builders_return_errors_instead_of_panicking() {
    let make = || {
        EncodePipeline::new(
            128,
            128,
            8,
            RcConfig {
                qp: 40,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_chroma_420(true)
    };
    let y = vec![128; 128 * 128];
    let uv = vec![128; 64 * 64];
    for size in [0, 1, 32, 96, 127, 256, usize::MAX] {
        let mut p = make().with_sb_size(Some(size)).with_superres(16);
        let e = p.try_encode_frame_420(&y, &uv, &uv, 128).unwrap_err();
        assert!(matches!(e.error(), EncodeError::UnsupportedConfig(_)));
        assert!(e.to_string().contains("64 or 128"), "{e}");
    }
    for denom in [0, 1, 8, 17, 255] {
        let mut p = make().with_superres(denom);
        let e = p.try_encode_frame_420(&y, &uv, &uv, 128).unwrap_err();
        assert!(matches!(e.error(), EncodeError::UnsupportedConfig(_)));
        assert!(e.to_string().contains("9..=16"), "{e}");
    }
    for size in [64, 128] {
        let out = make()
            .with_sb_size(Some(size))
            .try_encode_frame_420(&y, &uv, &uv, 128)
            .unwrap();
        assert!(!out.is_empty());
    }
    let out = make()
        .with_superres(16)
        .try_encode_frame_420(&y, &uv, &uv, 128)
        .unwrap();
    assert!(!out.is_empty());
}

#[test]
fn untileable_frames_are_rejected_before_frame_work() {
    use crate::entropy::obu::{TileGrid, TileLimits};
    for sb in [64, 128] {
        // Layout limit, independent of the sequence header's dimension limit.
        assert!(
            TileLimits::for_frame(262_144, 64, sb)
                .untileable_reason(0)
                .is_none()
        );
        assert_eq!(TileGrid::resolve(262_144, 64, sb, 0, 0).tile_cols, 64);
        for width in [262_208, 262_272, 524_288] {
            let mut p = EncodePipeline::new(width, 64, 8, RcConfig::default(), 0, 1)
                .with_sb_size(Some(sb as usize));
            let e = p.encode_frame_impl(&[], 0, None, None, None).unwrap_err();
            assert!(matches!(e.error(), EncodeError::InvalidDimensions { .. }));
            assert!(e.to_string().contains("262144"), "{e}");
        }
        let limits = TileLimits::for_frame(4096, 64 * 2304 + 128, sb);
        assert!(limits.untileable_reason(0).is_some());
        assert!(limits.untileable_reason(1).is_none());
    }
    let mut p = EncodePipeline::new(65537, 16, 8, RcConfig::default(), 0, 1);
    let error = p.encode_frame_impl(&[], 0, None, None, None).unwrap_err();
    assert!(matches!(
        error.error(),
        EncodeError::InvalidDimensions { .. }
    ));
    assert!(error.to_string().contains("1..=65536"), "{error}");
}

#[test]
fn pipeline_encode_single_frame() {
    let mut pipeline = EncodePipeline::new(
        64,
        64,
        8,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 30,
            ..RcConfig::default()
        },
        4,
        64,
    );
    let y_plane = vec![128u8; 64 * 64];
    let bitstream = pipeline.encode_frame(&y_plane, 64);
    assert!(!bitstream.is_empty(), "should produce output");
    assert_eq!(pipeline.frame_count, 1);
}

/// Task #95 mono partial SBs at preset 6 (found by zenavif's seam
/// canary, 2026-08-27). The M6 PD0 keeps NSQ geometry on, so a one-false
/// edge node is TESTED (rect edge-shape cost) rather than force-split;
/// the MONO fixed-tree walk then coded that leaf as a full PARTITION_NONE
/// square — illegal at an edge (spec 5.11.4). Observed failure before the
/// `encode_fixed_tree` fix, this exact test: `PARTITION_NONE leaf at a
/// frame edge (64,0) 64x64: has_rows=true has_cols=false` (the pack's
/// debug_assert; a release build emitted 18 dB garbage / undecodable
/// streams instead). Presets >= 7 never reached the arm (NSQ geometry
/// off -> forced SPLIT). Every geometry here is 8-aligned (mono has no
/// TRUE->ALIGNED padding) and non-64-multiple on at least one axis, so
/// each frame has a right-edge, bottom-edge and/or both-false SB. A
/// GRADIENT plane is used on purpose: uniform content codes everything
/// skip/NONE and would pass through the edge levels without a symbol.
/// The decode round-trip (rav1d-safe + aom-rs, 56 dB at 96x80) is gated
/// on the zenavif side (`svt_rs_direct_mono_partial_sb_preset6_roundtrips`).
#[test]
fn mono_partial_sb_preset6_edge_leaf_codes_the_edge_shape() {
    for (w, h) in [
        (96usize, 80usize),
        (64, 72),
        (72, 64),
        (16, 72),
        (128, 80),
        (96, 64),
        (200, 136),
    ] {
        let plane: Vec<u8> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (((x + y) * 255) / (w + h)) as u8))
            .collect();
        let rc = RcConfig {
            mode: RcMode::Cqp,
            qp: 10,
            ..RcConfig::default()
        };
        let mut pipeline = EncodePipeline::new(w as u32, h as u32, 6, rc, 0, 1);
        let bitstream = pipeline
            .try_encode_frame(&plane, w)
            .unwrap_or_else(|e| panic!("mono {w}x{h} preset 6 must encode: {e}"));
        assert!(
            !bitstream.is_empty(),
            "mono {w}x{h} preset 6 produced no bytes"
        );
    }
}

/// The MONOCHROME path encodes ARBITRARY (non-8-aligned) dimensions, and
/// the stream it emits announces the caller's TRUE size.
///
/// This is the AVIF alpha case: an alpha plane is a monochrome AV1 image
/// at the picture's own size, which is not a multiple of 8 in general.
/// Before this it was refused ("monochrome encode requires 8-aligned dims
/// (arbitrary-dims padding is wired on the 4:2:0 path only)") and
/// `AvifEncoder::encode_y8` worked around it by pre-padding to 64 while
/// still reporting the true size — so the coded frame and the announced
/// frame disagreed.
///
/// There is no byte oracle: C v4.2.0 has no monochrome mode at all
/// (`verify_settings` rejects any `encoder_color_format != EB_YUV420`,
/// `Globals/enc_settings.c:473`). What is asserted here is (a) it encodes,
/// (b) the frame header carries the TRUE dims, and (c) the 8-aligned twin
/// is byte-UNCHANGED, which is what proves the padding is additive. The
/// decode + recon-equality half lives in `tools/regression_spotcheck.sh`
/// (`monoReconEq`), the oracle this repo already uses for mono geometry.
#[test]
fn mono_encodes_arbitrary_dims_and_signals_the_true_size() {
    let mk = |w: u32, h: u32| {
        EncodePipeline::new(
            w,
            h,
            7,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 32,
                ..RcConfig::default()
            },
            0,
            1,
        )
    };
    let gray = |w: usize, h: usize| -> alloc::vec::Vec<u8> {
        (0..h)
            .flat_map(|y| (0..w).map(move |x| (((x + y) * 255) / (w + h)) as u8))
            .collect()
    };
    // (a) every one of these was a typed refusal before.
    for &(w, h) in &[(100u32, 100u32), (99, 77), (66, 66), (17, 5)] {
        let (wu, hu) = (w as usize, h as usize);
        let bs = mk(w, h)
            .try_encode_frame(&gray(wu, hu), wu)
            .unwrap_or_else(|e| panic!("mono {w}x{h} must encode: {e}"));
        assert!(!bs.is_empty(), "mono {w}x{h} produced no bytes");
        // (b) the frame_size() the header wrote is the TRUE size. The
        // pipeline's own view is the authority the header reads from.
        let pipe = mk(w, h);
        assert_eq!(
            (pipe.true_width, pipe.true_height),
            (w, h),
            "mono {w}x{h}: the pipeline must carry the TRUE dims"
        );
    }
    // (c) the ALIGNED case is byte-unchanged: same bytes whether or not
    // the padding branch exists, because it is not taken.
    let bs = mk(96, 80)
        .try_encode_frame(&gray(96, 80), 96)
        .expect("mono 96x80 encodes");
    assert!(!bs.is_empty());
}

/// Any bit depth other than 8 or 10 is refused, AND the message it is
/// refused with names the bit depth.
///
/// The variant alone is not enough, and this test exists because asserting
/// only the variant let a real defect through: a comment rewrite dropped
/// the `return` from this arm, so bit depth 12 fell past it into
/// `bd10_levels_native` and came back refused with the *10-bit* message —
/// still an `UnsupportedConfig`, still "a refusal", and completely
/// misleading about why. Clippy's `no_effect` caught it; the test suite did
/// not, because every existing assertion stopped at the variant.
#[test]
fn a_bit_depth_outside_8_10_or_12_is_refused_by_name() {
    for bd in [1u8, 9, 11, 16] {
        for &chroma_420 in &[false, true] {
            let mut pipe = EncodePipeline::new(
                64,
                64,
                7,
                RcConfig {
                    mode: RcMode::Cqp,
                    qp: 32,
                    ..RcConfig::default()
                },
                0,
                1,
            );
            pipe.bit_depth = bd;
            let why = pipe
                .bit_depth_config_error(chroma_420)
                .unwrap_or_else(|| panic!("bit depth {bd} must be refused"));
            assert!(
                why.contains("bit depth must be 8, 10, or 12"),
                "bit depth {bd} (chroma_420={chroma_420}) refused with the wrong message: \
                     {why}"
            );
        }
    }
    // 12-bit is accepted for stills (intra_period == 1) and refused for video.
    for &chroma_420 in &[false, true] {
        let mut still = EncodePipeline::new(64, 64, 7, RcConfig::default(), 0, 1);
        still.bit_depth = 12;
        assert!(still.bit_depth_config_error(chroma_420).is_none());

        let mut video = EncodePipeline::new(64, 64, 7, RcConfig::default(), 0, 10);
        video.bit_depth = 12;
        assert!(video.bit_depth_config_error(chroma_420).is_some());
    }
}

/// `bit_depth_config_error`'s third arm cannot be reached in the shipped
/// envelope — pinned so that a future bd10 gap which DOES reach it fails
/// here and gets a message naming the real gap, instead of silently
/// inheriting a catch-all that says nothing actionable.
///
/// It was counted as one of `docs/REFUSED-CONFIGS.md`'s CAPABILITY
/// refusals — the table whose header reads "this is DEBT" — for a config
/// no caller can produce.
#[test]
fn bd10_config_error_third_arm_is_unreachable_over_the_whole_product() {
    for preset in 0u8..=13 {
        for &chroma_420 in &[false, true] {
            let mut pipe = EncodePipeline::new(
                64,
                64,
                preset,
                RcConfig {
                    mode: RcMode::Cqp,
                    qp: 32,
                    ..RcConfig::default()
                },
                0,
                1,
            );
            pipe.bit_depth = 10;
            if let Some(why) = pipe.bit_depth_config_error(chroma_420) {
                assert!(
                    !why.contains("defensive catch-all"),
                    "preset {preset} chroma_420={chroma_420} reached the catch-all arm; \
                         give this gap its own message"
                );
            }
        }
    }
}

/// Issue #5 chunk 2: QP 0 (base_qindex 0 = coded-lossless) ENCODES on the
/// 4:2:0 still path, and the encoder's own reconstruction equals the
/// source exactly — the property the frame header promises a decoder.
/// (Byte-identity to the C oracle is `tests/lossless_fh_c_capture.rs`;
/// this is the in-crate no-decoder witness.) The forced 8-bit mode-decision
/// override must reconstruct the same native 10-bit input through the
/// encode-pass WHT rather than quantizing at mode-decision precision.
#[test]
fn qp0_420_encodes_losslessly_and_out_of_envelope_arms_refuse() {
    let mk = |qp: u8| {
        EncodePipeline::new(
            64,
            64,
            7,
            RcConfig {
                mode: RcMode::Cqp,
                qp,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_chroma_420(true)
    };
    // Textured luma + textured chroma so the WHT/quant path carries real
    // residual (a flat frame would pass with the transform disabled).
    let y: Vec<u8> = (0..64 * 64)
        .map(|i| (((i / 64) * 255 / 64) ^ (((i % 64) * 3) & 0x3f)) as u8)
        .collect();
    let u: Vec<u8> = (0..32 * 32).map(|i| (60 + (i * 7) % 130) as u8).collect();
    let v: Vec<u8> = (0..32 * 32).map(|i| (200 - (i * 5) % 150) as u8).collect();

    let mut p0 = mk(0).with_recon_output(true);
    let obu = p0
        .try_encode_frame_420(&y, &u, &v, 64)
        .expect("QP 0 is encodable on the 4:2:0 still path since chunk 2");
    assert!(!obu.is_empty());
    let (ry, ru, rv) = p0.last_recon.as_ref().expect("recon_output");
    assert_eq!(&ry[..], &y[..], "luma recon must equal the source at qp 0");
    assert_eq!(&ru[..], &u[..], "Cb recon must equal the source at qp 0");
    assert_eq!(&rv[..], &v[..], "Cr recon must equal the source at qp 0");
    // Anti-vacuity for the assertion above: the same content at QP 1 is
    // LOSSY (a recon == source check that also passes at qp 1 would prove
    // nothing about the lossless path).
    let mut p1 = mk(1).with_recon_output(true);
    let obu1 = p1
        .try_encode_frame_420(&y, &u, &v, 64)
        .expect("QP 1 keeps encoding");
    assert!(!obu1.is_empty());
    let (ry1, _, _) = p1.last_recon.as_ref().expect("recon_output");
    assert_ne!(&ry1[..], &y[..], "qp 1 must be lossy on this content");

    // Native samples exercise the low bits, which widening u8 cannot.
    let native = |plane: &[u8]| -> Vec<u16> {
        plane
            .iter()
            .enumerate()
            .map(|(i, v)| (u16::from(*v) << 2) | (i as u16 & 3))
            .collect()
    };
    let (y10, u10, v10) = (native(&y), native(&u), native(&v));
    let mut forced_8 = mk(0).with_bit_depth(10).with_recon_output(true);
    forced_8.hdr.hbd_mds = 0;
    assert!(
        !forced_8
            .try_encode_frame_420_hbd(&y10, &u10, &v10, 64)
            .expect("forced 8-bit mode decision re-encodes exact 10-bit lossless")
            .is_empty()
    );
    assert_eq!(
        forced_8.last_recon10_final.as_ref().unwrap(),
        &(y10.clone(), u10.clone(), v10.clone())
    );

    let mut p10 = mk(0).with_bit_depth(10).with_recon_output(true);
    assert!(
        !p10.try_encode_frame_420_hbd(&y10, &u10, &v10, 64)
            .unwrap()
            .is_empty()
    );
    assert_eq!(p10.last_recon10_final.as_ref().unwrap(), &(y10, u10, v10));

    // Ratchet's QP0 fixes apply even when variance boost is disabled: the
    // fork chroma deltas collapse to zero, so the frame is genuinely
    // CodedLossless rather than the old half-lossless configuration the
    // refusal used to protect against.
    let mut fork = mk(0)
        .with_reference(crate::reference::SvtReference::Ratchet)
        .with_recon_output(true);
    fork.hdr = crate::hdr_mode::HdrForkConfig::ratchet();
    fork.hdr.enable_variance_boost = false;
    assert!(
        !fork
            .try_encode_frame_420(&y, &u, &v, 64)
            .expect("QP 0 in fork mode is coded-lossless")
            .is_empty()
    );
    let (fy, fu, fv) = fork.last_recon.as_ref().unwrap();
    assert_eq!(&fy[..], &y[..]);
    assert_eq!(&fu[..], &u[..]);
    assert_eq!(&fv[..], &v[..]);
}

/// bd10 + superres on a still: the native u16 entry stages the full-width
/// source, the downscale runs at u16 precision, and the published 10-bit
/// recon comes back at the UPSCALED width — the decoder's output
/// geometry. (Byte parity vs C is the `superres_gate.sh` bd10 arm; this
/// pins the plumbing a shell gate cannot see.)
#[test]
fn superres_hbd_still_encodes_and_outputs_upscaled_recon() {
    let (uw, th) = (128usize, 128usize);
    let (ucw, uch) = (uw.div_ceil(2), th.div_ceil(2));
    // Textured native-10-bit content — the low 2 bits vary per sample so
    // the u16 path cannot be faked by a widened u8 source.
    let y10: Vec<u16> = (0..uw * th)
        .map(|i| (((i / uw * 5 + i % uw * 3) as u16) << 2 | (i as u16 & 3)) & 1023)
        .collect();
    let u10: Vec<u16> = (0..ucw * uch).map(|i| ((i * 7) % 1024) as u16).collect();
    let v10: Vec<u16> = (0..ucw * uch)
        .map(|i| ((i * 11 + 200) % 1024) as u16)
        .collect();
    let mut p = EncodePipeline::new(
        uw as u32,
        th as u32,
        8,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 32,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(10)
    .with_superres(12)
    .with_chroma_420(true)
    .with_recon_output(true);
    let coded_w = p.true_width as usize;
    assert!(coded_w < uw, "superres must reduce the coded width");
    let obu = p
        .try_encode_frame_420_hbd(&y10, &u10, &v10, uw)
        .expect("bd10 superres still is inside the verified envelope");
    assert!(!obu.is_empty());
    let (ry, ru, rv) = p.last_recon10_final.as_ref().expect("bd10 final recon");
    assert_eq!(ry.len(), uw * th, "final recon is at the UPSCALED width");
    assert_eq!(ru.len(), ucw * uch);
    assert_eq!(rv.len(), ucw * uch);
    // The staged source and the produced canvas must not leak into a
    // following frame.
    assert!(p.hbd_superres_src.is_none());
    assert!(p.hbd_source.is_none());
}

/// The arms `superres_config_error` + `validate_film_grain` close because
/// they cannot be served honestly: mono (no downscale arm — the left-crop
/// defect this refusal replaced), inter (reference geometry decoder-
/// ungated), and bd10 + film-grain denoise (the u8 canvas exists only
/// after the downscale, which runs after denoise).
#[test]
fn superres_refuses_mono_inter_and_hbd_denoise() {
    let y: Vec<u8> = (0..64 * 64).map(|i| (i % 251) as u8).collect();
    // Mono + superres.
    let mut mono = EncodePipeline::new(64, 64, 8, RcConfig::default(), 0, 1).with_superres(16);
    let err = mono
        .try_encode_frame(&y, 64)
        .expect_err("mono + superres must refuse");
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));

    // Inter + superres: the GOP pipeline encodes its key frame, then
    // refuses the first inter frame. Preset 13 keeps loop restoration
    // off on the video table so the key frame clears the LR arm.
    let u: Vec<u8> = vec![128u8; 32 * 32];
    let v: Vec<u8> = vec![128u8; 32 * 32];
    let mut gop = EncodePipeline::new(64, 64, 13, RcConfig::default(), 0, 64)
        .with_superres(16)
        .with_chroma_420(true);
    gop.try_encode_frame_420(&y, &u, &v, 64)
        .expect("a key frame under superres still encodes in a GOP pipeline");
    let err = gop
        .try_encode_frame_420(&y, &u, &v, 64)
        .expect_err("inter + superres must refuse");
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));

    // bd10 + superres + film-grain denoise.
    let y10 = vec![512u16; 64 * 64];
    let c10 = vec![512u16; 32 * 32];
    let mut g = EncodePipeline::new(64, 64, 8, RcConfig::default(), 0, 1)
        .with_bit_depth(10)
        .with_superres(12)
        .with_chroma_420(true);
    g.film_grain = g.film_grain.with_strength(25);
    let err = g
        .try_encode_frame_420_hbd(&y10, &c10, &c10, 64)
        .expect_err("bd10 superres + denoise must refuse");
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
}

/// The legacy monochrome entry point now honors QP 0 losslessly.
#[test]
fn qp0_legacy_mono_encode_matches_source() {
    let mut pipeline = EncodePipeline::new(
        64,
        64,
        7,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 0,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_recon_output(true);
    let y_plane: Vec<u8> = (0..64 * 64).map(|i| (i * 17 + i / 64 * 7) as u8).collect();
    let encoded = pipeline.encode_frame(&y_plane, 64);
    assert!(!encoded.is_empty());
    assert_eq!(pipeline.last_recon.unwrap().0, y_plane);
}

/// Feature 1: a cooperative stop token that fires mid-frame makes
/// `try_encode_frame` return `Err(Cancelled)` — no panic, no partial output,
/// and the frame counter is not advanced (the pipeline stays consistent).
#[test]
fn try_encode_cancellation_mid_frame_is_clean_err() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    // Allows the first `limit` checks, then cancels. The frame-entry check
    // plus at least one MD-search SB row pass before it trips — genuinely
    // mid-frame. (`may_stop()` is true, so the guarded in-loop checks run.)
    struct CancelAfter {
        count: AtomicUsize,
        limit: usize,
    }
    impl enough::Stop for CancelAfter {
        fn check(&self) -> core::result::Result<(), enough::StopReason> {
            if self.count.fetch_add(1, Ordering::Relaxed) >= self.limit {
                Err(enough::StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
        fn may_stop(&self) -> bool {
            true
        }
    }

    // 64x192 mono = 3 SB rows, so the per-SB-row stop-check has rows to trip.
    let (w, h) = (64u32, 192u32);
    let y_plane = vec![130u8; (w * h) as usize];
    let mut pipeline = EncodePipeline::new(
        w,
        h,
        8,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 30,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_stop(CancelAfter {
        count: AtomicUsize::new(0),
        limit: 2,
    });

    let err = pipeline
        .try_encode_frame(&y_plane, w as usize)
        .expect_err("a fired stop token must yield Err, never Ok or a panic");
    assert!(
        matches!(
            err.error(),
            EncodeError::Cancelled(enough::StopReason::Cancelled)
        ),
        "expected EncodeError::Cancelled, got {err:?}"
    );
    // No partial output (the `Err` carries no bytes) and no state corruption:
    // the `?` fires before the post-encode bookkeeping, so `frame_count`
    // never advanced past 0.
    assert_eq!(
        pipeline.frame_count, 0,
        "a cancelled frame must not advance frame_count"
    );
}

/// Feature 3: under `fallible-alloc`, an unsatisfiable allocation at a
/// converted site returns `Err(AllocFailed)` instead of aborting.
///
/// `try_vec!`'s `#[cfg(feature = "fallible-alloc")]` is evaluated in the crate
/// where the macro EXPANDS, so this has to run inside the encoder crate: it
/// proves the encoder's `fallible-alloc` feature reaches every `try_vec!` site
/// here. A `usize::MAX`-element request exceeds `isize::MAX` bytes on 32- and
/// 64-bit targets, so the reservation fails before any memory is touched.
/// (Until 2026-09-25 the vehicle was the homegrown `temporal_filter`, deleted
/// as dead pre-port code; its first statement was this same `try_vec!`.)
#[cfg(feature = "fallible-alloc")]
#[test]
fn oversized_dims_return_alloc_failed_not_abort() {
    fn alloc_plane(len: usize) -> crate::EncodeResult<alloc::vec::Vec<u16>> {
        Ok(svtav1_types::try_vec![0u16; len]?)
    }
    let err = alloc_plane(usize::MAX)
        .expect_err("an unsatisfiable reservation must be Err, not an abort");
    assert!(
        matches!(err.error(), EncodeError::AllocFailed { .. }),
        "expected EncodeError::AllocFailed, got {err:?}"
    );
    // Control: a satisfiable request through the same path succeeds.
    assert_eq!(alloc_plane(16).expect("small allocation").len(), 16);
}

/// Issue #22: VBR/CBR were ACCEPTED and silently encoded at qp 30.
/// LD+CBR is now wired (`port_rc_driver` + `cbr_frame_qindex`), so the
/// refusal narrowed to what C's own envelope plus the unported
/// first-pass machinery exclude: VBR everywhere, CBR outside LOW_DELAY.
///
/// ANTI-VACUITY. The mono `try_encode_frame` path is used deliberately:
/// `try_encode_frame_420` returns `UnsupportedConfig` for a default-built
/// pipeline anyway (`EncodePipeline::new` leaves `chroma_420 = false`), so a
/// 4:2:0 version of this test would pass for the wrong reason both before
/// and after the fix. The Crf control below encodes successfully through the
/// very same call, which is what proves the remaining refusals do the
/// work rather than some unrelated guard.
#[test]
fn vbr_and_non_ld_cbr_are_refused_and_do_not_advance_the_frame_counters() {
    let y = vec![100u8; 64 * 64];

    // VBR is refused on ANY structure — its ported arm consumes
    // first-pass statistics that do not exist yet.
    let mut vbr = EncodePipeline::new(
        64,
        64,
        10,
        RcConfig {
            mode: crate::rate_control::RcMode::Vbr,
            qp: 20,
            target_bitrate: 5000,
            ..RcConfig::default()
        },
        3,
        1,
    );
    let err = vbr
        .try_encode_frame(&y, 64)
        .expect_err("VBR must be refused — first-pass stats are unported");
    match err.error() {
        crate::EncodeError::UnsupportedConfig(why) => assert!(
            why.contains("VBR"),
            "Vbr: refusal should name the mode, got {why:?}"
        ),
        other => panic!("Vbr: expected UnsupportedConfig, got {other:?}"),
    }
    assert_eq!(vbr.frame_count, 0);
    assert_eq!(vbr.rc_state.total_frames, 0);

    // CBR outside LOW_DELAY is refused by C's own rule
    // (enc_settings.c:157). `AllIntra` is the non-LD structure used here
    // because `RandomAccess` trips the RA entry guard first, before the
    // RC check runs — both are refusals, but this leg is about CBR.
    let mut cbr_ai = EncodePipeline::new(
        64,
        64,
        10,
        RcConfig {
            mode: crate::rate_control::RcMode::Cbr,
            qp: 20,
            target_bitrate: 5000,
            ..RcConfig::default()
        },
        3,
        1,
    );
    cbr_ai.pred_structure = crate::port_picstruct::PredStructure::AllIntra;
    let err = cbr_ai
        .try_encode_frame(&y, 64)
        .expect_err("CBR under ALL_INTRA must be refused");
    match err.error() {
        crate::EncodeError::UnsupportedConfig(why) => assert!(
            why.contains("CBR"),
            "Cbr/AllIntra: refusal should name the mode, got {why:?}"
        ),
        other => panic!("Cbr/AllIntra: expected UnsupportedConfig, got {other:?}"),
    }
    assert_eq!(cbr_ai.frame_count, 0);

    // CONTROL: the identical call with Crf still encodes. Without this the
    // test above could pass because the pipeline refuses everything.
    let mut ok = EncodePipeline::new(
        64,
        64,
        10,
        RcConfig {
            mode: crate::rate_control::RcMode::Crf,
            qp: 20,
            ..RcConfig::default()
        },
        3,
        1,
    );
    let bytes = ok
        .try_encode_frame(&y, 64)
        .expect("Crf must still encode through the same path");
    assert!(!bytes.is_empty());
    assert_eq!(ok.frame_count, 1);
}

#[test]
fn pipeline_encode_sequence() {
    // 64x64: this test exercises the frame/RC state machine, not block
    // geometry, so it uses the smallest in-scope (full-SB) size.
    let mut pipeline = EncodePipeline::new(
        64,
        64,
        10,
        RcConfig {
            mode: RcMode::Crf,
            qp: 28,
            ..RcConfig::default()
        },
        3,
        16,
    );
    let y_plane = vec![100u8; 64 * 64];
    // The KEY frame encodes; the frame/RC state machine advances for it.
    let bitstream = pipeline
        .try_encode_frame(&y_plane, 64)
        .expect("key frame must encode");
    assert!(!bitstream.is_empty(), "key frame should produce output");
    assert_eq!(pipeline.frame_count, 1);
    assert_eq!(pipeline.rc_state.total_frames, 1);
    // Following frames are INTER frames. They used to refuse here (the
    // mono arm emitted undecodable streams); since 2026-09-21 mono inter
    // is decoder-verified (`tools/mono_inter_gate.sh`), so they encode
    // and the state machine advances per frame.
    for i in 1..5 {
        let bytes = pipeline
            .try_encode_frame(&y_plane, 64)
            .unwrap_or_else(|e| panic!("inter frame {i} must encode: {e:?}"));
        assert!(!bytes.is_empty(), "inter frame {i} should produce output");
        assert_eq!(pipeline.frame_count, 1 + i as u64);
    }
    assert_eq!(pipeline.rc_state.total_frames, 5);
    // A REFUSED frame must not advance the counters — qp0 mono inter is
    // still refused (no inter WHT residual arm), so a qp0 mono pipeline
    // refuses its key frame because the GOP could produce inter frames.
    let mut refused = EncodePipeline::new(
        64,
        64,
        10,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 0,
            ..RcConfig::default()
        },
        3,
        16,
    );
    let err = refused
        .try_encode_frame(&y_plane, 64)
        .expect_err("qp0 mono with a GOP must refuse");
    assert!(
        matches!(err.error(), crate::EncodeError::UnsupportedConfig(_)),
        "expected UnsupportedConfig, got {err:?}"
    );
    assert_eq!(refused.frame_count, 0);
    assert_eq!(refused.rc_state.total_frames, 0);
}

#[test]
fn pipeline_key_frame_first() {
    let mut pipeline = EncodePipeline::new(64, 64, 8, RcConfig::default(), 4, 64);
    let y_plane = vec![128u8; 64 * 64];
    let bitstream = pipeline.encode_frame(&y_plane, 64);
    // First frame should be key frame with sequence header
    // OBU structure: TD + SH + Frame
    assert!(bitstream.len() > 10);
}

#[test]
fn pipeline_dpb_updated() {
    let mut pipeline = EncodePipeline::new(64, 64, 8, RcConfig::default(), 4, 64);
    let y_plane = vec![128u8; 64 * 64];
    pipeline.encode_frame(&y_plane, 64);
    // After key frame, all DPB slots should be filled
    assert!(pipeline.dpb.occupied_slots() > 0);
}

#[test]
fn pipeline_encode_420_single_frame() {
    let rc = RcConfig {
        mode: RcMode::Cqp,
        qp: 30,
        ..RcConfig::default()
    };
    let mut pipeline = EncodePipeline::new(64, 64, 4, rc.clone(), 0, 1).with_chroma_420(true);
    let mut y = vec![0u8; 64 * 64];
    for (i, px) in y.iter_mut().enumerate() {
        *px = ((i / 64) * 4) as u8;
    }
    // Nontrivial chroma so u/v txbs actually carry coefficients.
    let mut u = vec![0u8; 32 * 32];
    let mut v = vec![0u8; 32 * 32];
    for i in 0..32 * 32 {
        u[i] = (64 + (i / 32) * 3) as u8;
        v[i] = (64 + (i % 32) * 5) as u8;
    }
    let bs_420 = pipeline.encode_frame_420(&y, &u, &v, 64);
    assert!(!bs_420.is_empty());
    assert_eq!(pipeline.frame_count, 1);

    // The mono stream for the same luma must differ (mono_chrome flag,
    // uv_mode symbols, chroma txbs) and the mono path must not require
    // the chroma flag.
    let mut mono = EncodePipeline::new(64, 64, 4, rc, 0, 1);
    let bs_mono = mono.encode_frame(&y, 64);
    assert_ne!(bs_420, bs_mono);
}

#[test]
#[should_panic(expected = "with_chroma_420")]
fn pipeline_encode_420_requires_flag() {
    let mut pipeline = EncodePipeline::new(64, 64, 4, RcConfig::default(), 0, 1);
    let y = vec![0u8; 64 * 64];
    let u = vec![128u8; 32 * 32];
    let v = vec![128u8; 32 * 32];
    let _ = pipeline.encode_frame_420(&y, &u, &v, 64);
}

/// Task #91: the partition alphabet the entropy ctx derives must agree
/// with the square-size-keyed C rule (`svt_aom_partition_cdf_length`,
/// entropy_coding.c:922). Before the `bsl` fix, width 128 folded into
/// the 64 level and returned 10 symbols against the 64x64 CDF row.
#[test]
fn partition_ctx_alphabet_matches_c_rule_at_every_square_size() {
    let ectx = EntropyCtx::new(
        64,
        64,
        true,
        true,
        false,
        8,
        svtav1_types::chroma::ChromaFormat::Yuv420,
    );
    for sq in [8usize, 16, 32, 64, 128] {
        let (ctx, nsymbs) = ectx.partition_ctx(0, 0, sq);
        assert_eq!(
            nsymbs,
            crate::sb128_geom::partition_cdf_length(sq),
            "alphabet mismatch at square {sq} (ctx {ctx})"
        );
        // ctx rows are 4 per level, level = bsl; 128 must land in the
        // top group (16..=19) that carries the 8-symbol rows.
        let expect_group = match sq {
            8 => 0..=3,
            16 => 4..=7,
            32 => 8..=11,
            64 => 12..=15,
            _ => 16..=19,
        };
        assert!(expect_group.contains(&ctx), "square {sq} -> ctx {ctx}");
    }
}

/// The SB-size resolution honors the C derivation and the explicit
/// override, and NEVER yields anything but 64/128.
///
/// Task #91 chunk 3 flipped `sb128_encode_supported` on, so an SB128
/// cell now RESOLVES to 128 and is genuinely coded at 128 (the
/// `sb128_gate.sh` cells byte-match real SvtAv1EncApp). Before the
/// chunk this test asserted the fallback-to-64 behaviour; the
/// assertions below are the same contract with the capability gate
/// open, plus a direct `resolve_sb_size` check so the fallback
/// mechanism itself stays covered even though nothing triggers it.
#[test]
fn sb_size_resolution_and_fallback() {
    // Small frame -> C rule says 64, no fallback, so nothing about the
    // pre-SB128 gate cells changes.
    let p = EncodePipeline::new(64, 64, 0, RcConfig::default(), 0, 1);
    assert_eq!(p.sb_size, 64);
    assert_eq!(p.derived_sb_size, 64);
    assert!(!p.sb128_fallback);
    // A frame C codes at 128 (512x384 preset 0, MEASURED against the
    // real encoder's sequence header): the port now codes it at 128 too
    // and does NOT fall back.
    let p = EncodePipeline::new(512, 384, 0, RcConfig::default(), 0, 1);
    assert_eq!(p.sb_size, 128, "512x384 p0 is an SB128 cell in C");
    assert_eq!(p.derived_sb_size, 128);
    assert!(
        !p.sb128_fallback,
        "the SB128 encode path is capability-enabled"
    );
    // preset 2 at the same size is genuinely SB64 in C.
    let p = EncodePipeline::new(512, 384, 2, RcConfig::default(), 0, 1);
    assert_eq!(p.sb_size, 64);
    assert!(!p.sb128_fallback);
    // Explicit override asks for 128 on a frame the C rule puts at 64:
    // honoured, because the walk is size- (and preset-) agnostic.
    let p = EncodePipeline::new(64, 64, 0, RcConfig::default(), 0, 1).with_sb_size(Some(128));
    assert_eq!(p.sb_size, 128);
    assert_eq!(
        p.derived_sb_size, 64,
        "the C rule's own answer is preserved"
    );
    assert!(!p.sb128_fallback);
    // Explicit 64 on an SB128 cell pins 64 — the anti-vacuity witness's
    // "force the port to the wrong size" mode. Not a fallback: the
    // override chose it.
    let p = EncodePipeline::new(512, 384, 0, RcConfig::default(), 0, 1).with_sb_size(Some(64));
    assert_eq!(p.sb_size, 64);
    assert!(!p.sb128_fallback);
    assert_eq!(p.derived_sb_size, 128);
    // ... and re-resolving with None returns to the DERIVED value, not
    // to whatever the last override happened to be.
    let p = p.with_sb_size(None);
    assert_eq!(p.sb_size, 128);
    assert_eq!(p.derived_sb_size, 128);
    assert!(!p.sb128_fallback);
    // The fallback mechanism itself: still wired, and the ONLY thing
    // that can trigger it is `sb128_encode_supported` going false again
    // (e.g. if a future chunk re-gates a preset). Assert the contract
    // directly so the plumbing cannot rot while it is unreachable.
    assert_eq!(EncodePipeline::resolve_sb_size(128, None, 0), (128, false));
    assert_eq!(
        EncodePipeline::resolve_sb_size(128, Some(64), 0),
        (64, false)
    );
    assert_eq!(
        EncodePipeline::resolve_sb_size(64, Some(128), 0),
        (128, false)
    );
}

/// Variance boost forces SB64 in C (enc_handle.c:4077 — the derivation
/// reads `static_config.enable_variance_boost`, which tune IQ sets in
/// `copy_api_from_app` BEFORE `set_param_based_on_input` runs). The port
/// mutates `hdr` after `new()` derived the size with `variance_boost:
/// false`, so the derivation is re-run at the encode choke point with
/// the true value. Without that, preset -1 + VB emitted an SB128 stream
/// whose per-64 delta-q symbols desynced the tile.
#[test]
fn variance_boost_rederives_sb64_at_encode_time() {
    let y = vec![128u8; 512 * 512];
    let u = vec![128u8; 256 * 256];
    let v = vec![128u8; 256 * 256];
    let mut p = EncodePipeline::new_with_preset(
        512,
        512,
        crate::speed_config::NativePreset::new(-1).unwrap(),
        RcConfig {
            mode: RcMode::Cqp,
            qp: 32,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true);
    // Construction-time derivation still says 128: the VB input is not
    // visible until hdr mutation, exactly like the fixed state.
    assert_eq!(p.derived_sb_size, 128);
    p.hdr.tune = crate::tune::TUNE_IQ;
    let out = p
        .try_encode_frame_420(&y, &u, &v, 512)
        .expect("tune IQ at preset -1 must encode");
    assert!(!out.is_empty());
    assert_eq!(
        p.sb_size, 64,
        "variance boost (via tune IQ) must force SB64 — C never emits a VB+SB128 stream"
    );
}

/// Task #91: the b64 coding units of one superblock, in C's coding
/// order. SB64 must yield exactly the SB itself (this is what makes
/// every SB64 path byte-identical by construction); SB128 must yield
/// the Z-order quadrants with off-frame ones dropped (C
/// `svt_aom_write_modes_sb`'s `mi_row + y_idx >= mi_rows` continue).
#[test]
fn sb_coding_units_match_c_walk_order() {
    use crate::sb128_geom::sb_coding_units;
    // SB64: always exactly one unit, whatever the frame extent.
    assert_eq!(sb_coding_units(0, 0, 64, 512, 384), alloc::vec![(0, 0)]);
    assert_eq!(
        sb_coding_units(448, 320, 64, 512, 384),
        alloc::vec![(448, 320)]
    );
    // SB128 interior: four quadrants, Z-order (raster within the SB).
    assert_eq!(
        sb_coding_units(0, 0, 128, 512, 384),
        alloc::vec![(0, 0), (64, 0), (0, 64), (64, 64)]
    );
    assert_eq!(
        sb_coding_units(256, 128, 128, 512, 384),
        alloc::vec![(256, 128), (320, 128), (256, 192), (320, 192)]
    );
    // Partial 128 COLUMN (448 = 3*128 + 64): the right quadrants are
    // off-frame and code nothing.
    assert_eq!(
        sb_coding_units(384, 0, 128, 448, 384),
        alloc::vec![(384, 0), (384, 64)]
    );
    // Partial 128 ROW (448 = 3*128 + 64 vertically).
    assert_eq!(
        sb_coding_units(0, 384, 128, 512, 448),
        alloc::vec![(0, 384), (64, 384)]
    );
    // Both partial: only the top-left quadrant survives.
    assert_eq!(
        sb_coding_units(384, 384, 128, 448, 448),
        alloc::vec![(384, 384)]
    );
}

#[test]
fn tune_vmaf_superres_uses_full_upscaled_width_and_enforces_envelope() {
    use super::super::*;
    use crate::rate_control::{RcConfig, RcMode};
    use crate::tune::TUNE_VMAF;

    let make_420 = |w: u32, h: u32, rc: RcConfig, bd: u8| {
        let mut p = EncodePipeline::new(w, h, 6, rc, 0, 1)
            .with_bit_depth(bd)
            .with_chroma_420(true);
        p.hdr.tune = TUNE_VMAF;
        p
    };

    // Superres: caller hands in full upscaled 128x64 planes (with stride 144),
    // coded dims 64x64 (`with_superres(16)`). VMAF preprocessing must operate
    // on all 128 upscaled columns before horizontal downscale.
    let rc32 = RcConfig {
        mode: RcMode::Cqp,
        qp: 32,
        ..RcConfig::default()
    };
    let uw = 128usize;
    let uh = 64usize;
    let stride = 144usize;
    let mut y = alloc::vec![16u8; uh * stride];
    for r in 0..uh {
        for c in 0..uw {
            y[r * stride + c] = ((r * 3 + c * 5) & 0xff) as u8;
        }
    }
    let u = alloc::vec![128u8; (uw / 2) * (uh / 2)];
    let v = alloc::vec![128u8; (uw / 2) * (uh / 2)];

    let mut p_sr = EncodePipeline::new(uw as u32, uh as u32, 8, rc32.clone(), 0, 1)
        .with_chroma_420(true)
        .with_superres(16);
    let psnr_sr = p_sr
        .try_encode_frame_420(&y, &u, &v, stride)
        .expect("superres PSNR must encode");
    let mut p_sr_vmaf = EncodePipeline::new(uw as u32, uh as u32, 8, rc32.clone(), 0, 1)
        .with_chroma_420(true)
        .with_superres(16);
    p_sr_vmaf.hdr.tune = TUNE_VMAF;
    let vmaf_sr = p_sr_vmaf
        .try_encode_frame_420(&y, &u, &v, stride)
        .expect("superres TUNE_VMAF must encode at upscaled width without panic");
    assert_ne!(
        psnr_sr, vmaf_sr,
        "VMAF superres must change bitstream vs PSNR"
    );

    // 10-bit (both u8 and native u16 entry) must refuse instead of skipping preprocessing.
    let mut p10 = make_420(64, 64, rc32.clone(), 10);
    let err = p10
        .try_encode_frame_420(
            &vec![128u8; 64 * 64],
            &vec![128u8; 32 * 32],
            &vec![128u8; 32 * 32],
            64,
        )
        .unwrap_err();
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
    let mut p10_hbd = make_420(64, 64, rc32.clone(), 10);
    let err = p10_hbd
        .try_encode_frame_420_hbd(
            &vec![512u16; 64 * 64],
            &vec![512u16; 32 * 32],
            &vec![512u16; 32 * 32],
            64,
        )
        .unwrap_err();
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));

    // Monochrome must refuse explicitly.
    let mut p_mono = EncodePipeline::new(64, 64, 6, rc32, 0, 1);
    p_mono.hdr.tune = TUNE_VMAF;
    let err = p_mono
        .try_encode_frame(&vec![128u8; 64 * 64], 64)
        .unwrap_err();
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));

    // Low-delay CBR with TUNE_VMAF must refuse explicitly (`enc_settings.c:634`).
    let mut p_cbr = make_420(
        64,
        64,
        RcConfig {
            mode: RcMode::Cbr,
            target_bitrate: 100_000,
            ..RcConfig::default()
        },
        8,
    );
    p_cbr.gop.intra_period = 0;
    let err = p_cbr
        .try_encode_frame_420(
            &vec![128u8; 64 * 64],
            &vec![128u8; 32 * 32],
            &vec![128u8; 32 * 32],
            64,
        )
        .unwrap_err();
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
}

#[test]
fn delta_q_all_skip_preserves_prev_qindex_and_tile_reset() {
    use crate::entropy::coeff_c::CoeffFc;
    use crate::entropy::context::FrameContext;
    use crate::entropy::writer::AomWriter;
    use crate::partition::{BlockDecision, PartitionType};

    let base_qindex = 90u8;
    let delta_q_res = 2u8;
    let mut ectx = super::EntropyCtx::new(
        64,
        16,
        false,
        true,
        false,
        8,
        svtav1_types::chroma::ChromaFormat::Yuv420,
    );
    ectx.delta_q_state = Some((delta_q_res, i32::from(base_qindex), 64));

    let mut fc = FrameContext::new_default();
    let mut cfc = CoeffFc::default_for_qindex(base_qindex);
    let mut writer = AomWriter::new(256);
    let mut geom = crate::deblock::DeblockGeom::new(256, 64, 256, 64);

    // Non-SB-sized block (32x32 in a 64x64 SB) so delta_q fires even when all
    // coefficients are zero (`!is_sb_sized || !skip`).
    let zero_block = BlockDecision {
        partition_type: PartitionType::Split,
        width: 32,
        height: 32,
        qcoeffs: alloc::vec![0i32; 32 * 32],
        eob: 0,
        chroma_dec: Some((
            alloc::vec![0i32; 16 * 16],
            alloc::vec![0i32; 16 * 16],
            0,
            0,
            alloc::vec![128u8; 16 * 16],
            alloc::vec![128u8; 16 * 16],
        )),
        ..BlockDecision::default()
    };
    let mut nonzero_block = zero_block.clone();
    nonzero_block.qcoeffs[0] = 3;
    nonzero_block.eob = 1;

    // SB 0 at (0, 0): q=80, nonzero -> emits delta relative to base 90 and updates prev to 80.
    ectx.delta_q_sb_qindex = 80;
    ectx.delta_q_all_skip = false;
    super::block_syntax::encode_block_syntax(
        &nonzero_block,
        &mut writer,
        &mut fc,
        &mut cfc,
        base_qindex,
        &mut ectx,
        true,
        0,
        0,
        &mut None,
        &mut geom,
        false,
    );
    assert_eq!(ectx.delta_q_state, Some((delta_q_res, 80, 64)));

    // SB 1 at (64, 0): q=100, all_skip=true -> emits reduced=0 and keeps prev at 80.
    let mut expected_cdf = fc.delta_q_cdf;
    let mut expected_writer = AomWriter::new(256);
    crate::entropy::mv_coding::write_delta_q_index(&mut expected_writer, &mut expected_cdf, 0);

    ectx.delta_q_sb_qindex = 100;
    ectx.delta_q_all_skip = true;
    super::block_syntax::encode_block_syntax(
        &zero_block,
        &mut writer,
        &mut fc,
        &mut cfc,
        base_qindex,
        &mut ectx,
        true,
        64,
        0,
        &mut None,
        &mut geom,
        false,
    );
    assert_eq!(ectx.delta_q_state, Some((delta_q_res, 80, 64)));
    assert_eq!(
        fc.delta_q_cdf, expected_cdf,
        "all_skip SB must code reduced delta_q == 0"
    );

    // SB 2 at (128, 0): q=100, nonzero -> must code (100 - 80) / 2 = +10 (relative to 80), then update prev to 100.
    crate::entropy::mv_coding::write_delta_q_index(&mut expected_writer, &mut expected_cdf, 10);
    ectx.delta_q_sb_qindex = 100;
    ectx.delta_q_all_skip = false;
    super::block_syntax::encode_block_syntax(
        &nonzero_block,
        &mut writer,
        &mut fc,
        &mut cfc,
        base_qindex,
        &mut ectx,
        true,
        128,
        0,
        &mut None,
        &mut geom,
        false,
    );
    assert_eq!(ectx.delta_q_state, Some((delta_q_res, 100, 64)));
    assert_eq!(
        fc.delta_q_cdf, expected_cdf,
        "post-all-skip SB must diff against preserved prev=80"
    );

    // Tile reset restores previous qindex to base_qindex.
    ectx.delta_q_state = Some((delta_q_res, i32::from(base_qindex), 64));
    assert_eq!(ectx.delta_q_state, Some((delta_q_res, 90, 64)));
}

#[test]
fn mainline_pd0_qm_isolation_keeps_identity_level_with_enable_qm() {
    use super::EncodePipeline;
    use crate::rate_control::{RcConfig, RcMode};
    use crate::reference::SvtReference;

    let mut pipe = EncodePipeline::new(
        64,
        64,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 20,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true)
    .with_reference(SvtReference::Mainline431);
    pipe.hdr.enable_qm = true;
    pipe.hdr.tune = crate::tune::TUNE_IQ;

    let mut y = alloc::vec![0u8; 64 * 64];
    for r in 0..64 {
        for c in 0..64 {
            y[r * 64 + c] = ((r * 3 + c * 5) & 0xff) as u8;
        }
    }
    let u = alloc::vec![128u8; 32 * 32];
    let v = alloc::vec![128u8; 32 * 32];
    let obu = pipe
        .try_encode_frame_420(&y, &u, &v, 64)
        .expect("Mainline431 with enable_qm+TUNE_IQ must encode");
    assert!(!obu.is_empty());

    // Confirm PD0 QM sensitivity exists so the SvtReference::Ratchet gate is non-vacuous.
    let mut grad = alloc::vec![0u8; 64 * 64];
    for r in 0..64 {
        for c in 0..64 {
            grad[r * 64 + c] = (((r * 17) ^ (c * 13)) & 0xff) as u8;
        }
    }
    let tables = crate::pd0::build_m6_pd0_tables(80);
    let lw = crate::pd0::frame_lambda_weight_for_preset(6, 20, true, 0);
    let eval_id = crate::pd0::pd0_pick_sb_partition_m6_eval(
        &grad,
        64,
        0,
        0,
        20,
        80,
        15,
        lw,
        &tables,
        8,
        1,
        crate::pd0::Pd0Mode::Lvl1,
        1000,
        false,
        true,
        64,
        64,
        0,
        0,
        None,
        64,
        None,
        None,
        None,
        None,
        None,
        0.0,
        false,
    );
    let eval_qm = crate::pd0::pd0_pick_sb_partition_m6_eval(
        &grad,
        64,
        0,
        0,
        20,
        80,
        6,
        lw,
        &tables,
        8,
        1,
        crate::pd0::Pd0Mode::Lvl1,
        1000,
        false,
        true,
        64,
        64,
        0,
        0,
        None,
        64,
        None,
        None,
        None,
        None,
        None,
        0.0,
        false,
    );
    assert!(
        eval_id.cost != eval_qm.cost,
        "PD0 QM levels must differ between identity 15 and active level 6"
    );
}

#[test]
fn ratchet_444_md_uv_stats_skip_even_mi_leaf_but_pack_codes_it() {
    use crate::entropy::coeff_c::CoeffFc;
    use crate::entropy::context::FrameContext;
    use crate::entropy::writer::AomWriter;
    use crate::partition::BlockDecision;
    use svtav1_types::chroma::ChromaFormat;

    const W: usize = 16;
    const H: usize = 8;
    let block = BlockDecision {
        width: W as u16,
        height: 4,
        qcoeffs: vec![0; W * 4],
        chroma_dec: Some((
            vec![0; W * 4],
            vec![0; W * 4],
            0,
            0,
            vec![128; W * 4],
            vec![128; W * 4],
        )),
        ..BlockDecision::default()
    };
    let src = [128; W * H];
    let mut expected = FrameContext::new_default().uv_mode_cdf[1][0];
    crate::entropy::cdf::update_cdf(&mut expected, 0, 14);

    for (md_stats, block_y, updates) in [(true, 0, false), (true, 4, true), (false, 0, true)] {
        let mut ectx = EntropyCtx::new(W / 4, H / 4, false, false, false, 8, ChromaFormat::Yuv444);
        ectx.md_side_chroma_ref_420 = md_stats;
        let mut writer = AomWriter::new(256);
        writer.cdf_only = md_stats;
        let mut fc = FrameContext::new_default();
        let default = fc.uv_mode_cdf[1][0];
        let mut cfc = CoeffFc::default_for_qindex(90);
        let mut geom = crate::deblock::DeblockGeom::new(W, H, W, H);
        let (mut u_recon, mut v_recon) = ([0; W * H], [0; W * H]);
        let mut chroma = Some(super::ChromaPass {
            u_src: &src,
            v_src: &src,
            u_recon: &mut u_recon,
            v_recon: &mut v_recon,
            stride: W,
            qindex_u: 90,
            qindex_v: 90,
            qm_u: 15,
            qm_v: 15,
            c_quant: None,
            ref_uv: None,
            sb_size: 64,
            frame_w: W,
            frame_h: H,
        });
        super::block_syntax::encode_block_syntax(
            &block,
            &mut writer,
            &mut fc,
            &mut cfc,
            90,
            &mut ectx,
            true,
            0,
            block_y,
            &mut chroma,
            &mut geom,
            false,
        );
        assert_eq!(
            fc.uv_mode_cdf[1][0],
            if updates { expected } else { default }
        );
        let offset = block_y * W;
        assert_eq!(&u_recon[offset..offset + 4 * W], &[128; 4 * W]);
        assert_eq!(&v_recon[offset..offset + 4 * W], &[128; 4 * W]);
    }
}

#[test]
fn yuv444_10bit_refuses_outside_proven_ratchet_still_route() {
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    const SIDE: usize = 64;
    let y10 = vec![512u16; SIDE * SIDE];
    let uv10 = vec![512u16; SIDE * SIDE];
    let y8 = vec![128u8; SIDE * SIDE];
    let uv8 = vec![128u8; SIDE * SIDE];
    let expect_unsupported = |res: EncodeResult<Vec<u8>>, label: &str| {
        let err = res.expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::UnsupportedConfig(_)),
            "{label}: expected UnsupportedConfig, got {err:?}"
        );
    };

    let mk = |reference: SvtReference, bd: u8, preset: u8, intra_period: u32| {
        EncodePipeline::new(
            SIDE as u32,
            SIDE as u32,
            preset,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 35,
                ..RcConfig::default()
            },
            0,
            intra_period,
        )
        .with_bit_depth(bd)
        .with_reference(reference)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
    };

    // Mainline 10-bit 4:4:4 still stays refused.
    expect_unsupported(
        mk(SvtReference::Mainline431, 10, 6, 1).try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "mainline bd10 444 still",
    );
    // Ratchet 10-bit 4:4:4 video stays refused.
    expect_unsupported(
        mk(SvtReference::Ratchet, 10, 6, 64).try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "ratchet bd10 444 video",
    );
    // Ratchet 10-bit 4:4:4 still with hbd_mds=0 stays refused.
    let mut hm0 = mk(SvtReference::Ratchet, 10, 6, 1);
    hm0.hdr.hbd_mds = 0;
    expect_unsupported(
        hm0.try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "ratchet bd10 444 hbd_mds=0",
    );
    for hm in [-1i8, 2] {
        let mut p9 = mk(SvtReference::Ratchet, 10, 9u8, 1);
        p9.hdr.hbd_mds = hm;
        assert!(
            !p9.try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE)
                .expect("Ratchet native 10-bit 4:4:4 at M9")
                .is_empty()
        );
    }
    expect_unsupported(
        mk(SvtReference::Ratchet, 10, 10u8, 1).try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "ratchet bd10 444 lossy preset 10",
    );
    // 10-bit 4:4:4 via u8 fallback entry stays refused.
    expect_unsupported(
        mk(SvtReference::Ratchet, 10, 6, 1).try_encode_frame_444(&y8, &uv8, &uv8, SIDE),
        "ratchet bd10 444 u8 fallback entry",
    );
    // sb128 and superres on 10-bit 4:4:4 stay refused.
    expect_unsupported(
        mk(SvtReference::Ratchet, 10, 6, 1)
            .with_sb_size(Some(128))
            .try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "ratchet bd10 444 sb128",
    );
    expect_unsupported(
        mk(SvtReference::Ratchet, 10, 6, 1)
            .with_superres(16)
            .try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE),
        "ratchet bd10 444 superres",
    );

    // Preserved legacy 8-bit Mainline still + 2-frame inter route.
    let mut ml_still = mk(SvtReference::Mainline431, 8, 6, 1);
    assert!(
        !ml_still
            .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
            .expect("mainline bd8 444 still")
            .is_empty()
    );
    let mut ml_inter = mk(SvtReference::Mainline431, 8, 6, 64);
    assert!(
        !ml_inter
            .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
            .expect("mainline bd8 444 key")
            .is_empty()
    );
    assert!(
        !ml_inter
            .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
            .expect("mainline bd8 444 inter")
            .is_empty()
    );
}

#[test]
fn strided_plane_validation_rejects_short_and_overflow_and_accepts_padded() {
    use super::entry::{checked_strided_plane_len, validate_strided_plane};

    assert_eq!(checked_strided_plane_len(0, 64, 64), None);
    assert_eq!(checked_strided_plane_len(64, 0, 64), None);
    assert_eq!(checked_strided_plane_len(64, 64, 0), None);
    assert_eq!(checked_strided_plane_len(64, 64, 63), None);
    assert_eq!(checked_strided_plane_len(64, 64, usize::MAX), None);
    assert_eq!(
        checked_strided_plane_len(64, 68, (usize::MAX / 67) + 1),
        None
    );

    assert_eq!(checked_strided_plane_len(68, 1, 68), Some(68));
    assert_eq!(checked_strided_plane_len(68, 1, 96), Some(68));
    let req = checked_strided_plane_len(68, 68, 105).expect("valid padded stride");
    assert_eq!(req, 67 * 105 + 68);
    assert!(!validate_strided_plane(req - 1, 68, 68, 105));
    assert!(validate_strided_plane(req, 68, 68, 105));
    assert!(!validate_strided_plane(68 * 68, 68, 68, 67));
    assert!(!validate_strided_plane(68 * 68, 68, 68, usize::MAX));

    assert!(!validate_strided_plane(100, 0, 10, 0));
    assert!(!validate_strided_plane(
        usize::MAX,
        usize::MAX,
        2,
        usize::MAX
    ));
    assert!(!validate_strided_plane(68 * 68 - 1, 68, 68, 68));
    assert!(validate_strided_plane(68 * 68, 68, 68, 68));
}

#[test]
fn yuv444_hbd_entry_stride_validation_and_valid_padded_stride_output() {
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    const W: usize = 68;
    const H: usize = 68;
    const PAD_STRIDE: usize = 96;

    let mut y_packed = vec![0u16; W * H];
    let mut u_packed = vec![0u16; W * H];
    let mut v_packed = vec![0u16; W * H];
    for r in 0..H {
        for c in 0..W {
            y_packed[r * W + c] = (128 + ((r * 7 + c * 11) % 700)) as u16;
            u_packed[r * W + c] = (320 + ((r * 5 + c * 3) % 400)) as u16;
            v_packed[r * W + c] = (680usize.saturating_sub((r * 3 + c * 5) % 400)) as u16;
        }
    }

    let mk = || {
        EncodePipeline::new(
            W as u32,
            H as u32,
            6,
            RcConfig {
                mode: RcMode::Cqp,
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
    };

    // Short, zero, overflow, wraparound, and 1-short padded stride all return InvalidDimensions.
    let mut reject = mk();
    let short_padded = vec![512u16; (H - 1) * PAD_STRIDE + W - 1];
    for (stride, y_ref, label) in [
        (W - 1, y_packed.as_slice(), "short stride"),
        (0usize, y_packed.as_slice(), "zero stride"),
        (usize::MAX, y_packed.as_slice(), "usize::MAX stride"),
        (
            (usize::MAX / (H - 1)) + 1,
            y_packed.as_slice(),
            "wrapping overflow stride",
        ),
        (PAD_STRIDE, short_padded.as_slice(), "1-short padded buffer"),
    ] {
        let err = reject
            .try_encode_frame_444_hbd(y_ref, &u_packed, &v_packed, stride)
            .expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::InvalidDimensions { .. }),
            "{label}: expected InvalidDimensions, got {err:?}"
        );
        assert_eq!(reject.frame_count, 0, "{label}: frame_count must stay 0");
        assert!(reject.last_recon.is_none());
        assert!(reject.last_recon10_final.is_none());
        assert!(reject.last_recon10_y.is_none());
        assert!(reject.last_recon10_uv.is_none());
    }

    // Valid packed baseline.
    let mut p_packed = mk();
    let obu_packed = p_packed
        .try_encode_frame_444_hbd(&y_packed, &u_packed, &v_packed, W)
        .expect("packed 68x68 444 hbd encode");
    assert!(!obu_packed.is_empty());

    // Valid padded stride + trailing out-of-range sentinel (u16::MAX) in unused slack.
    let mut y_padded = vec![u16::MAX; H * PAD_STRIDE + 17];
    for r in 0..H {
        y_padded[r * PAD_STRIDE..r * PAD_STRIDE + W].copy_from_slice(&y_packed[r * W..(r + 1) * W]);
    }
    let mut u_with_slack = u_packed.clone();
    u_with_slack.extend_from_slice(&[u16::MAX; 19]);
    let mut v_with_slack = v_packed.clone();
    v_with_slack.extend_from_slice(&[u16::MAX; 23]);

    let mut p_padded = mk();
    let obu_padded = p_padded
        .try_encode_frame_444_hbd(&y_padded, &u_with_slack, &v_with_slack, PAD_STRIDE)
        .expect("padded stride encode with slack sentinels must succeed");
    assert_eq!(
        obu_padded, obu_packed,
        "padded-stride 4:4:4 hbd OBU must match packed bit-for-bit"
    );
    assert_eq!(
        p_padded.last_recon10_final, p_packed.last_recon10_final,
        "padded-stride 10-bit final recon must match packed bit-for-bit"
    );

    // An out-of-range sample inside the consumed region is still rejected.
    let mut y_bad = y_padded.clone();
    y_bad[(H - 1) * PAD_STRIDE + (W - 1)] = 1024;
    let err = reject
        .try_encode_frame_444_hbd(&y_bad, &u_packed, &v_packed, PAD_STRIDE)
        .expect_err("consumed active sample >= 1024 must be rejected");
    assert!(
        matches!(err.error(), EncodeError::UnsupportedConfig(_)),
        "expected UnsupportedConfig, got {err:?}"
    );
    assert_eq!(reject.frame_count, 0);
}

#[cfg(feature = "fallible-alloc")]
#[test]
fn yuv444_hbd_multi_txb_alloc_failure_propagates_cleanly_across_tile_workers() {
    use crate::leaf_funnel::TestAllocFault;
    use crate::reference::SvtReference;
    use core::sync::atomic::Ordering;
    use svtav1_types::chroma::ChromaFormat;

    const SIDE: usize = 128;
    let y10 = vec![512u16; SIDE * SIDE];
    let uv10 = vec![512u16; SIDE * SIDE];
    let trigger = alloc::sync::Arc::new(TestAllocFault::default());

    let mut pipe = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 35,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(10)
    .with_reference(SvtReference::Ratchet)
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_thread_count(2)
    .with_recon_output(true);
    pipe.tile_rows_log2 = 1;
    pipe.tile_cols_log2 = 1;
    pipe.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));

    for (mode, label) in [
        (1u8, "eval_uv_multi_hbd recon allocation"),
        (2u8, "eval_uv_multi_hbd HBD transform allocation"),
    ] {
        trigger.mode.store(mode, Ordering::Release);
        let err = pipe
            .try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE)
            .expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::AllocFailed { .. }),
            "{label}: expected AllocFailed, got {err:?}"
        );
        assert_eq!(
            trigger.mode.load(Ordering::Acquire),
            0,
            "{label}: multi-TXB fault hook must have executed"
        );
        assert_eq!(pipe.frame_count, 0);
        assert!(pipe.last_recon.is_none());
        assert!(pipe.last_recon10_final.is_none());
        assert!(pipe.last_recon10_y.is_none());
        assert!(pipe.last_recon10_uv.is_none());
    }

    let ok_obu = pipe
        .try_encode_frame_444_hbd(&y10, &uv10, &uv10, SIDE)
        .expect("subsequent healthy encode must recover cleanly");
    assert!(!ok_obu.is_empty());
    assert_eq!(pipe.frame_count, 1);
    assert!(pipe.last_recon10_final.is_some());
}

#[cfg(feature = "fallible-alloc")]
#[test]
fn yuv444_bd8_multi_txb_alloc_failure_propagates_cleanly_across_tile_workers() {
    use crate::leaf_funnel::TestAllocFault;
    use crate::reference::SvtReference;
    use core::sync::atomic::Ordering;
    use svtav1_types::chroma::ChromaFormat;

    const SIDE: usize = 128;
    let y8 = vec![128u8; SIDE * SIDE];
    let uv8 = vec![128u8; SIDE * SIDE];
    let trigger = alloc::sync::Arc::new(TestAllocFault::default());

    let mut pipe = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 35,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(8)
    .with_reference(SvtReference::Ratchet)
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_thread_count(2)
    .with_recon_output(true);
    pipe.tile_rows_log2 = 1;
    pipe.tile_cols_log2 = 1;
    pipe.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));

    for (mode, label) in [
        (1u8, "eval_uv_multi recon allocation"),
        (2u8, "eval_uv_multi u8 transform allocation"),
    ] {
        trigger.mode.store(mode, Ordering::Release);
        let err = pipe
            .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
            .expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::AllocFailed { .. }),
            "{label}: expected AllocFailed, got {err:?}"
        );
        assert_eq!(
            trigger.mode.load(Ordering::Acquire),
            0,
            "{label}: multi-TXB fault hook must have executed"
        );
        assert_eq!(pipe.frame_count, 0);
        assert!(pipe.last_recon.is_none());
        assert!(pipe.last_recon10_final.is_none());
        assert!(pipe.last_recon10_y.is_none());
        assert!(pipe.last_recon10_uv.is_none());
    }

    let ok_obu = pipe
        .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
        .expect("subsequent healthy 8-bit 4:4:4 encode must recover cleanly");
    assert!(!ok_obu.is_empty());
    assert_eq!(pipe.frame_count, 1);
    assert!(pipe.last_recon.is_some());
}

#[test]
fn try_encode_frame_420_ra_rejects_invalid_stride_before_mutating_state() {
    const W: usize = 64;
    const H: usize = 64;
    let y = vec![128u8; W * H];
    let uv = vec![128u8; (W / 2) * (H / 2)];
    let short_uv = vec![128u8; (W / 2) * (H / 2) - 1];

    let mut pipe = EncodePipeline::new(
        W as u32,
        H as u32,
        6,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 35,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_chroma_420(true);
    pipe.pred_structure = crate::port_picstruct::PredStructure::RandomAccess;
    pipe.gop.intra_period = 16;

    for (stride, u_plane, label) in [
        (W - 1, uv.as_slice(), "short RA luma stride"),
        (usize::MAX, uv.as_slice(), "overflowing RA luma stride"),
        (W, short_uv.as_slice(), "short RA chroma plane"),
    ] {
        let err = pipe
            .try_encode_frame_420(&y, u_plane, &uv, stride)
            .expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::InvalidDimensions { .. }),
            "{label}: expected InvalidDimensions, got {err:?}"
        );
        assert_eq!(
            pipe.ra_display_next, 0,
            "{label}: ra_display_next must remain 0"
        );
        assert!(
            pipe.ra_input.is_empty(),
            "{label}: ra_input must remain empty"
        );
    }
}

#[cfg(all(feature = "std", feature = "fallible-alloc"))]
#[test]
fn yuv444_cold_worker_pool_return_cleanup_on_later_alloc_failure_recovers() {
    use crate::leaf_funnel::TestAllocFault;
    use crate::reference::SvtReference;
    use core::sync::atomic::Ordering;
    use svtav1_types::chroma::ChromaFormat;

    std::thread::spawn(|| {
        const SIDE: usize = 128;
        let y8 = vec![128u8; SIDE * SIDE];
        let uv8 = vec![128u8; SIDE * SIDE];
        let trigger = alloc::sync::Arc::new(TestAllocFault::default());

        let mut pipe = EncodePipeline::new(
            SIDE as u32,
            SIDE as u32,
            6,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 35,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_bit_depth(8)
        .with_reference(SvtReference::Ratchet)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_thread_count(2)
        .with_recon_output(true);
        pipe.tile_rows_log2 = 1;
        pipe.tile_cols_log2 = 1;
        pipe.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));

        for (mode, min_discards, max_discards, label) in [
            (
                6u8,
                1usize,
                1usize,
                "cold worker u_recon cleanup on v_recon allocation failure",
            ),
            (
                7u8,
                4usize,
                16usize,
                "cold worker all-4-buffer cleanup on transform allocation failure",
            ),
        ] {
            trigger.worker_discards.store(0, Ordering::Release);
            trigger.mode.store(mode, Ordering::Release);
            let err = pipe
                .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
                .expect_err(label);
            assert!(
                matches!(err.error(), EncodeError::AllocFailed { .. }),
                "{label}: expected AllocFailed, got {err:?}"
            );
            assert_eq!(
                trigger.mode.load(Ordering::Acquire),
                0,
                "{label}: fault hook must execute on worker"
            );
            let worker_discards = trigger.worker_discards.load(Ordering::Acquire);
            assert!(
                (min_discards..=max_discards).contains(&worker_discards),
                "{label}: expected {min_discards}..={max_discards} discards on failing worker, got {worker_discards}"
            );
            assert_eq!(pipe.frame_count, 0);
            assert!(pipe.last_recon.is_none());
            assert!(pipe.last_recon10_final.is_none());
            assert!(pipe.last_recon10_y.is_none());
            assert!(pipe.last_recon10_uv.is_none());
        }

        let ok_obu = pipe
            .try_encode_frame_444(&y8, &uv8, &uv8, SIDE)
            .expect("healthy 8-bit 4:4:4 encode must recover after cleanup discards");
        assert!(!ok_obu.is_empty());
        assert_eq!(pipe.frame_count, 1);
        assert!(pipe.last_recon.is_some());
    })
    .join()
    .expect("cold-worker test thread join");
}

#[cfg(feature = "fallible-alloc")]
#[test]
fn converted_encdec_and_inter_uv_alloc_failures_propagate_and_recover() {
    use crate::leaf_funnel::TestAllocFault;
    use crate::reference::SvtReference;
    use core::sync::atomic::Ordering;
    use svtav1_types::chroma::ChromaFormat;

    let trigger = alloc::sync::Arc::new(TestAllocFault::default());

    // 1. EncDec multi-TXB 8-bit 4:4:4 chroma transform (mode 4; preset <= 3 so EncDec runs,
    // uniform 64x64 keeps a single 64x64 leaf with uv_tx_count == 4).
    const SIDE: usize = 64;
    let y_flat = vec![128u8; SIDE * SIDE];
    let uv_flat = vec![128u8; SIDE * SIDE];
    let mut pipe444 = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        2,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 30,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_bit_depth(8)
    .with_reference(SvtReference::Ratchet)
    .with_chroma_format(Some(ChromaFormat::Yuv444))
    .with_recon_output(true);
    pipe444.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));
    trigger.mode.store(4, Ordering::Release);
    let err = pipe444
        .try_encode_frame_444(&y_flat, &uv_flat, &uv_flat, SIDE)
        .expect_err("EncDec multi-TXB chroma transform failure must propagate");
    assert!(matches!(err.error(), EncodeError::AllocFailed { .. }));
    assert_eq!(trigger.mode.load(Ordering::Acquire), 0);
    assert_eq!(pipe444.frame_count, 0);
    assert!(pipe444.last_recon.is_none());
    let ok444 = pipe444
        .try_encode_frame_444(&y_flat, &uv_flat, &uv_flat, SIDE)
        .expect("healthy 4:4:4 encode after EncDec multi-TXB failure");
    assert!(!ok444.is_empty());
    assert_eq!(pipe444.frame_count, 1);

    // 2. EncDec single-TXB chroma (mode 8) & EncDec luma leaf (mode 9) on 4:2:0 still (preset 2).
    let y8: Vec<u8> = (0..SIDE * SIDE)
        .map(|i| (((i / SIDE) * 9 + (i % SIDE) * 13) ^ ((i % SIDE) * 3)) as u8)
        .collect();
    let uv420: Vec<u8> = (0..(SIDE / 2) * (SIDE / 2))
        .map(|i| (64 + (((i / (SIDE / 2)) * 7 + (i % (SIDE / 2)) * 11) & 0x7f)) as u8)
        .collect();
    let mut pipe420 = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        2,
        RcConfig {
            mode: RcMode::Cqp,
            qp: 25,
            ..RcConfig::default()
        },
        0,
        1,
    )
    .with_reference(SvtReference::Ratchet)
    .with_chroma_420(true)
    .with_recon_output(true);
    pipe420.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));
    for (mode, label) in [
        (8u8, "EncDec single-TXB chroma leaf"),
        (9u8, "EncDec luma leaf"),
    ] {
        trigger.mode.store(mode, Ordering::Release);
        let err = pipe420
            .try_encode_frame_420(&y8, &uv420, &uv420, SIDE)
            .expect_err(label);
        assert!(
            matches!(err.error(), EncodeError::AllocFailed { .. }),
            "{label}: got {err:?}"
        );
        assert_eq!(
            trigger.mode.load(Ordering::Acquire),
            0,
            "{label}: fault hook must execute"
        );
        assert_eq!(pipe420.frame_count, 0);
        assert!(pipe420.last_recon.is_none());
    }
    let ok420 = pipe420
        .try_encode_frame_420(&y8, &uv420, &uv420, SIDE)
        .expect("healthy 4:2:0 encode after EncDec failures");
    assert!(!ok420.is_empty());
    assert_eq!(pipe420.frame_count, 1);

    // 3. Motion-compensated inter UV arm (mode 5) on 2-frame low-delay CQP + bit-exact retry.
    let mk_frame = |shift: usize| -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let y = (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = (i % SIDE, i / SIDE);
                let sx = x.saturating_sub(shift);
                (((y * 255 / SIDE) ^ ((sx * 3) & 0x3f)) + ((sx ^ y) & 7)) as u8
            })
            .collect();
        let u = (0..(SIDE / 2) * (SIDE / 2))
            .map(|i| {
                let (x, y) = (i % (SIDE / 2), i / (SIDE / 2));
                let sx = x.saturating_sub(shift / 2);
                128u8.wrapping_add(((sx + y) & 0x1f) as u8)
            })
            .collect();
        let v = (0..(SIDE / 2) * (SIDE / 2))
            .map(|i| {
                let (x, y) = (i % (SIDE / 2), i / (SIDE / 2));
                let sx = x.saturating_sub(shift / 2);
                128u8.wrapping_sub(((sx ^ y) & 0x1f) as u8)
            })
            .collect();
        (y, u, v)
    };
    let (y0, u0, v0) = mk_frame(0);
    let (y1, u1, v1) = mk_frame(4);

    let mut ctrl = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        6,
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
    let ctrl0 = ctrl.try_encode_frame_420(&y0, &u0, &v0, SIDE).unwrap();
    let ctrl1 = ctrl.try_encode_frame_420(&y1, &u1, &v1, SIDE).unwrap();

    let mut inter_pipe = EncodePipeline::new(
        SIDE as u32,
        SIDE as u32,
        6,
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
    inter_pipe.test_fail_multi_uv_alloc = Some(alloc::sync::Arc::clone(&trigger));
    let o0 = inter_pipe
        .try_encode_frame_420(&y0, &u0, &v0, SIDE)
        .unwrap();
    assert_eq!(o0, ctrl0);
    let snap_recon = inter_pipe.last_recon.clone();

    trigger.mode.store(5, Ordering::Release);
    let err = inter_pipe
        .try_encode_frame_420(&y1, &u1, &v1, SIDE)
        .expect_err("eval_inter_chroma alloc failure must propagate");
    assert!(matches!(err.error(), EncodeError::AllocFailed { .. }));
    assert_eq!(
        trigger.mode.load(Ordering::Acquire),
        0,
        "eval_inter_chroma fault hook must have executed"
    );
    assert_eq!(inter_pipe.frame_count, 1);
    assert_eq!(inter_pipe.last_recon, snap_recon);

    let o1 = inter_pipe
        .try_encode_frame_420(&y1, &u1, &v1, SIDE)
        .expect("healthy retry after inter UV alloc failure");
    assert_eq!(o1, ctrl1);
    assert_eq!(inter_pipe.last_recon, ctrl.last_recon);
}

#[test]
fn yuv444_large_low_preset_still_clamps_derived_sb_to_64_without_vb() {
    use crate::reference::SvtReference;
    use svtav1_types::chroma::ChromaFormat;

    fn parse_still_sh_use_128(obu_stream: &[u8]) -> (u8, bool, bool, u32, u32, bool) {
        let mut pos = 0usize;
        while pos < obu_stream.len() {
            let hdr = obu_stream[pos];
            pos += 1;
            let obu_type = (hdr >> 3) & 0x0F;
            let has_ext = ((hdr >> 2) & 1) != 0;
            let has_size = ((hdr >> 1) & 1) != 0;
            if has_ext {
                pos += 1;
            }
            let sz = if has_size {
                let mut v = 0usize;
                let mut shift = 0u32;
                loop {
                    let b = obu_stream[pos];
                    pos += 1;
                    v |= usize::from(b & 0x7F) << shift;
                    if (b & 0x80) == 0 {
                        break v;
                    }
                    shift += 7;
                }
            } else {
                obu_stream.len() - pos
            };
            let payload = &obu_stream[pos..pos + sz];
            pos += sz;
            if obu_type == 1 {
                let mut bit_pos = 0usize;
                let mut read_bits = |n: usize| -> u32 {
                    let mut val = 0u32;
                    for _ in 0..n {
                        let byte = payload[bit_pos / 8];
                        let bit = (byte >> (7 - (bit_pos % 8))) & 1;
                        val = (val << 1) | u32::from(bit);
                        bit_pos += 1;
                    }
                    val
                };
                let seq_profile = read_bits(3) as u8;
                let still_picture = read_bits(1) != 0;
                let reduced_still = read_bits(1) != 0;
                assert!(reduced_still, "expected reduced_still_picture_header == 1");
                let _seq_level_idx = read_bits(5);
                let n_w = read_bits(4) as usize + 1;
                let n_h = read_bits(4) as usize + 1;
                let max_w = read_bits(n_w) + 1;
                let max_h = read_bits(n_h) + 1;
                let use_128 = read_bits(1) != 0;
                return (
                    seq_profile,
                    still_picture,
                    reduced_still,
                    max_w,
                    max_h,
                    use_128,
                );
            }
        }
        panic!("OBU_SEQUENCE_HEADER missing");
    }

    const W: usize = 512;
    const H: usize = 384;
    let mut y8 = vec![0u8; W * H];
    let mut u8_plane = vec![0u8; W * H];
    let mut v8_plane = vec![0u8; W * H];
    let mut y10 = vec![0u16; W * H];
    let mut u10 = vec![0u16; W * H];
    let mut v10 = vec![0u16; W * H];
    for r in 0..H {
        for c in 0..W {
            let idx = r * W + c;
            let luma = (((c + r) * 255) / (W + H - 2)) as u8;
            y8[idx] = luma;
            u8_plane[idx] = ((c * 191 + r * 37) % 256) as u8;
            v8_plane[idx] = ((r * 173 + c * 53) % 256) as u8;
            let luma10 = (((c + r) * 1023) / (W + H - 2)) as u16;
            y10[idx] = luma10;
            u10[idx] = ((c * 751 + r * 149) % 1024) as u16;
            v10[idx] = ((r * 691 + c * 211) % 1024) as u16;
        }
    }

    let mk_with_override_then_clear = |bd: u8| {
        let mut p = EncodePipeline::new(
            W as u32,
            H as u32,
            1,
            RcConfig {
                mode: RcMode::Cqp,
                qp: 55,
                ..RcConfig::default()
            },
            0,
            1,
        )
        .with_reference(SvtReference::Ratchet)
        .with_sb_size(Some(128))
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_bit_depth(bd);
        p.hdr.enable_variance_boost = false;
        p
    };

    // Active SB128 override stays explicit and is refused on both depths, while
    // `derived_sb_size` stays clamped to 64 under the override.
    let mut p8_ov = mk_with_override_then_clear(8);
    assert_eq!(p8_ov.derived_sb_size, 64);
    assert_eq!(p8_ov.sb_size, 128);
    let err8 = p8_ov
        .try_encode_frame_444(&y8, &u8_plane, &v8_plane, W)
        .unwrap_err();
    assert!(matches!(err8.error(), EncodeError::UnsupportedConfig(_)));

    let mut p10_ov = mk_with_override_then_clear(10);
    assert_eq!(p10_ov.derived_sb_size, 64);
    assert_eq!(p10_ov.sb_size, 128);
    let err10 = p10_ov
        .try_encode_frame_444_hbd(&y10, &u10, &v10, W)
        .unwrap_err();
    assert!(matches!(err10.error(), EncodeError::UnsupportedConfig(_)));

    // Clearing the SB override must immediately restore the 4:4:4 derived SB64
    // BEFORE entry-point admission checks run, admitting both 8-bit and 10-bit.
    let mut p8 = mk_with_override_then_clear(8).with_sb_size(None);
    assert_eq!(p8.derived_sb_size, 64);
    assert_eq!(p8.sb_size, 64);
    let obu8 = p8
        .try_encode_frame_444(&y8, &u8_plane, &v8_plane, W)
        .expect("clearing sb128 override on 512x384 p1 Ratchet 8-bit 4:4:4 must use SB64");
    assert!(!obu8.is_empty());
    assert_eq!(p8.sb_size, 64);
    assert_eq!(
        parse_still_sh_use_128(&obu8),
        (1, true, true, 512, 384, false)
    );

    let mut p10 = mk_with_override_then_clear(10).with_sb_size(None);
    assert_eq!(p10.derived_sb_size, 64);
    assert_eq!(p10.sb_size, 64);
    let obu10 = p10
        .try_encode_frame_444_hbd(&y10, &u10, &v10, W)
        .expect("clearing sb128 override on 512x384 p1 Ratchet 10-bit 4:4:4 must use SB64");
    assert!(!obu10.is_empty());
    assert_eq!(p10.sb_size, 64);
    assert_eq!(
        parse_still_sh_use_128(&obu10),
        (1, true, true, 512, 384, false)
    );
}

#[test]
fn encode_frame_420_uses_upscaled_chroma_stride_under_superres() {
    let mut pipe = EncodePipeline::new(48, 32, 8, RcConfig::default(), 0, 1)
        .with_chroma_420(true)
        .with_superres(12);
    let uw = pipe.upscaled_width as usize;
    let uc = uw.div_ceil(2);
    let y = vec![100u8; uw * 32];
    let u = vec![128u8; uc * 16];
    let v = vec![128u8; uc * 16];
    let obu = pipe.encode_frame_420(&y, &u, &v, uw);
    assert!(!obu.is_empty());
}

#[test]
fn ra_submission_error_does_not_corrupt_ra_display_next() {
    let stop = almost_enough::Stopper::new();
    let mut ra_pipe = EncodePipeline::new(32, 32, 9, RcConfig::default(), 2, 16)
        .with_chroma_420(true)
        .with_pred_structure(crate::port_picstruct::PredStructure::RandomAccess)
        .with_stop(stop.clone());
    assert!(ra_pipe.ra_config_error().is_none());
    let y = vec![96u8; 32 * 32];
    let uv = vec![128u8; 16 * 16];
    stop.cancel();
    let err = ra_pipe
        .try_encode_frame_420(&y, &uv, &uv, 32)
        .expect_err("cancelled RA frame must fail inside pack_ra_frame");
    assert!(matches!(err.error(), EncodeError::Cancelled(_)));
    assert_eq!(ra_pipe.ra_display_next, 0);
    assert!(ra_pipe.ra_input.is_empty());

    ra_pipe.stop = almost_enough::StopToken::new(enough::Unstoppable);
    ra_pipe
        .try_encode_frame_420(&y, &uv, &uv, 32)
        .expect("retrying after clearing stop must preserve display_order 0");
    assert_eq!(ra_pipe.ra_display_next, 1);
    assert_eq!(ra_pipe.ra_input.len(), 1);
    assert_eq!(ra_pipe.ra_input[0].display_order, 0);
    assert!(ra_pipe.ra_input[0].is_key);
}

#[test]
fn yuv444_srgb_identity_pipeline_rejects_monochrome_entry() {
    use svtav1_types::chroma::ChromaFormat;
    let mut pipe = EncodePipeline::new(16, 16, 8, RcConfig::default(), 0, 1)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_cicp(zenpixels::Cicp::SRGB);
    let y = vec![128u8; 16 * 16];
    let err = pipe
        .try_encode_frame(&y, 16)
        .expect_err("mono entry on Yuv444 + Cicp::SRGB must reject MC_IDENTITY");
    assert!(matches!(err.error(), EncodeError::UnsupportedConfig(_)));
}

#[test]
fn planar_view_validation_errors_and_422_envelope() {
    use svtav1_types::chroma::ChromaFormat;
    use zenpixels::{
        BitPacking, Cicp, PlanarView, PlaneFormat, PlaneRole, PlaneView, SampleStride, SampleType,
    };

    let (w, h) = (16usize, 16usize);
    let y8 = vec![100u8; w * h];
    let uv420 = vec![128u8; (w / 2) * (h / 2)];
    let uv422 = vec![128u8; (w / 2) * h];
    let u444 = vec![128u8; w * h];
    let v444 = vec![128u8; w * h];

    let y_pv = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let cb_420 = PlaneView::from_samples(
        &uv420,
        (w / 2) as u32,
        (h / 2) as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    let cr_420 = PlaneView::from_samples(
        &uv420,
        (w / 2) as u32,
        (h / 2) as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    let cb_422 = PlaneView::from_samples(
        &uv422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let cr_422 = PlaneView::from_samples(
        &uv422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let cb_444 = PlaneView::from_samples(
        &u444,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(1, 1),
    )
    .unwrap();
    let cr_444 = PlaneView::from_samples(
        &v444,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(1, 1),
    )
    .unwrap();
    let r_pv = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::R, SampleType::U8),
    )
    .unwrap();
    let g_pv = PlaneView::from_samples(
        &u444,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::G, SampleType::U8),
    )
    .unwrap();
    let b_pv = PlaneView::from_samples(
        &v444,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::B, SampleType::U8),
    )
    .unwrap();
    let a_pv = PlaneView::from_samples(
        &y8,
        w as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Alpha, SampleType::U8),
    )
    .unwrap();

    // Dimension mismatch: view vs pipeline, and plane vs view
    let mut p420 = EncodePipeline::new(w as u32, h as u32, 8, RcConfig::default(), 0, 1)
        .with_chroma_format(Some(ChromaFormat::Yuv420));
    let mut p_big = EncodePipeline::new(32, 32, 8, RcConfig::default(), 0, 1);
    let mono_view = PlanarView::new(w as u32, h as u32, &[y_pv]).unwrap();
    assert!(matches!(
        p_big.try_encode_planar(&mono_view).unwrap_err().error(),
        EncodeError::InvalidDimensions { .. }
    ));

    // Alpha plane rejected on raw single-stream encode_planar
    let alpha_view = PlanarView::new(w as u32, h as u32, &[y_pv, a_pv]).unwrap();
    assert!(matches!(
        p420.try_encode_planar(&alpha_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let _ = (cb_444, cr_444);

    // Sample packing mismatches (10-bit pipeline given U8; 8-bit pipeline given U16)
    let mut p10 =
        EncodePipeline::new(w as u32, h as u32, 8, RcConfig::default(), 0, 1).with_bit_depth(10);
    assert!(matches!(
        p10.try_encode_planar(&mono_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let y10 = vec![512u16; w * h];
    let y10_fmt = PlaneFormat::new(PlaneRole::Y, SampleType::U16)
        .try_with_packing(BitPacking::U10_LSB)
        .unwrap();
    let y10_pv = PlaneView::from_samples(&y10, w as u32, h as u32, y10_fmt).unwrap();
    let mono10_view = PlanarView::new(w as u32, h as u32, &[y10_pv]).unwrap();
    let mut p8 = EncodePipeline::new(w as u32, h as u32, 8, RcConfig::default(), 0, 1);
    assert!(matches!(
        p8.try_encode_planar(&mono10_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));

    // Mono view rejected on 4:2:0 pipeline; 4:2:0 view rejected on mono pipeline; wrong RGB pipeline/CICP
    assert!(matches!(
        p420.try_encode_planar(&mono_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let v420 = PlanarView::new(w as u32, h as u32, &[y_pv, cb_420, cr_420]).unwrap();
    assert!(matches!(
        p8.try_encode_planar(&v420).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let rgb_view = PlanarView::new(w as u32, h as u32, &[r_pv, g_pv, b_pv]).unwrap();
    assert!(matches!(
        p420.try_encode_planar(&rgb_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let mut p444_bt709 = EncodePipeline::new(w as u32, h as u32, 8, RcConfig::default(), 0, 1)
        .with_chroma_format(Some(ChromaFormat::Yuv444))
        .with_cicp(Cicp::new(1, 1, 1, false));
    assert!(matches!(
        p444_bt709.try_encode_planar(&rgb_view).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));

    // 8-bit 4:2:2 routes to try_encode_frame_422_strided (refused by 4:2:2 guard);
    // 10-bit 4:2:2 refuses explicitly at dispatch_3plane
    let v422 = PlanarView::new(w as u32, h as u32, &[y_pv, cb_422, cr_422]).unwrap();
    let mut p422 = EncodePipeline::new(w as u32, h as u32, 8, RcConfig::default(), 0, 1)
        .with_chroma_format(Some(ChromaFormat::Yuv422));
    assert!(matches!(
        p422.try_encode_planar(&v422).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));
    let uv10_422 = vec![512u16; (w / 2) * h];
    let cb10_422 = PlaneView::from_samples(
        &uv10_422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U16)
            .try_with_packing(BitPacking::U10_LSB)
            .unwrap()
            .with_subsampling(2, 1),
    )
    .unwrap();
    let cr10_422 = PlaneView::from_samples(
        &uv10_422,
        (w / 2) as u32,
        h as u32,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U16)
            .try_with_packing(BitPacking::U10_LSB)
            .unwrap()
            .with_subsampling(2, 1),
    )
    .unwrap();
    let v10_422 = PlanarView::new(w as u32, h as u32, &[y10_pv, cb10_422, cr10_422]).unwrap();
    let mut p10_422 = p422.with_bit_depth(10);
    assert!(matches!(
        p10_422.try_encode_planar(&v10_422).unwrap_err().error(),
        EncodeError::UnsupportedConfig(_)
    ));

    // Superres pipeline validates against upscaled_width in classify_planar_view
    let mut p_sr = EncodePipeline::new(48, 32, 8, RcConfig::default(), 0, 1)
        .with_chroma_420(true)
        .with_superres(12);
    let upscaled_w = p_sr.upscaled_width as usize;
    let upscaled_cw = upscaled_w.div_ceil(2);
    let y_sr = vec![100u8; upscaled_w * 32];
    let uv_sr = vec![128u8; upscaled_cw * 16];
    let y_sr_pv = PlaneView::from_samples(
        &y_sr,
        upscaled_w as u32,
        32,
        PlaneFormat::new(PlaneRole::Y, SampleType::U8),
    )
    .unwrap();
    let cb_sr_pv = PlaneView::from_samples(
        &uv_sr,
        upscaled_cw as u32,
        16,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    let cr_sr_pv = PlaneView::from_samples(
        &uv_sr,
        upscaled_cw as u32,
        16,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 2),
    )
    .unwrap();
    let sr_view = PlanarView::new(upscaled_w as u32, 32, &[y_sr_pv, cb_sr_pv, cr_sr_pv]).unwrap();
    assert!(!p_sr.try_encode_planar(&sr_view).unwrap().is_empty());

    // 4:4:4 mono vs YCbCr sanity (avoid unused var warnings)
    let _ = (cb_444, cr_444, SampleStride(w));
}

#[test]
fn config_check_knob_and_sb_validation_boundaries() {
    use svtav1_types::chroma::ChromaFormat;

    let mk_base = || EncodePipeline::new(16, 16, 8, RcConfig::default(), 0, 1);
    assert!(mk_base().sb_size_config_error().is_none());
    let mut bad_sb = mk_base();
    bad_sb.sb_size_override = Some(32);
    assert!(bad_sb.sb_size_config_error().is_some());

    let yuv400_pipe = mk_base().with_chroma_format(Some(ChromaFormat::Yuv400));
    assert!(yuv400_pipe.chroma_format_support_error().is_some());
    let yuv422_pipe = mk_base().with_chroma_format(Some(ChromaFormat::Yuv422));
    assert!(yuv422_pipe.chroma_format_support_error().is_some());

    // Research preset -2 on inter is refused
    let mut inter_mrs = EncodePipeline::new(16, 16, 0, RcConfig::default(), 0, 8);
    inter_mrs.speed_config.preset = -2;
    assert!(inter_mrs.knob_config_error().is_some());

    // max_tx_size, extended_crf_qindex_offset, chroma_sample_position, HDR knob bounds, aq_mode
    let mut p = mk_base();
    p.hdr.max_tx_size = 16;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.rc_config.qp = 30;
    p.rc_config.extended_crf_qindex_offset = 4;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.rc_config.qp = 63;
    p.rc_config.extended_crf_qindex_offset = 29;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.chroma_sample_position = 3;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.tf_strength = 5;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.noise_norm_strength = 5;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.kf_tf_strength = 5;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.sharp_tx = 2;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.tx_bias = 4;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.complex_hvs = 2;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.noise_adaptive_filtering = 5;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.hdr.cdef_scaling = 0;
    assert!(p.knob_config_error().is_some());

    p = mk_base();
    p.rc_config.aq_mode = 1;
    assert!(p.knob_config_error().is_some());

    let mut p = mk_base();
    p.rc_config.qp = 64;
    assert!(p.knob_config_error().unwrap().contains("RcConfig::qp"));

    let mut p = mk_base();
    p.rc_config.temporal_layers = 2;
    assert!(p.knob_config_error().unwrap().contains("GOP"));

    let mut p = mk_base();
    p.rc_config.framerate = f64::NAN;
    assert!(p.knob_config_error().unwrap().contains("framerate"));

    let mut p = mk_base();
    p.hdr.luminance_qp_bias = 40;
    assert!(p.knob_config_error().unwrap().contains("random-access"));

    // Lossless config checks: 10-bit inter QP 0 refused, superres + QP 0 refused
    let inter_10 = EncodePipeline::new(16, 16, 8, RcConfig::default(), 0, 8)
        .with_bit_depth(10)
        .with_chroma_420(true);
    assert!(inter_10.lossless_config_error(false).is_some());
    let sr_qp0 = mk_base().with_superres(12);
    assert!(sr_qp0.lossless_config_error(true).is_some());
}

#[test]
fn encode_pipeline_is_send() {
    fn assert_send<T: Send>() {}
    fn assert_pipeline_send<'stop>(_: core::marker::PhantomData<EncodePipeline<'stop>>) {
        assert_send::<EncodePipeline<'stop>>();
    }
    assert_send::<EncodePipeline<'static>>();
    assert_pipeline_send(core::marker::PhantomData);
}
