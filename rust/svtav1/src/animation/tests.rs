use super::*;
use std::{fs, process::Command};

/// Where the public-domain video assets live, probing the same way
/// `tools/lib_corpus.sh` and `tests/tier_invariance.rs` do rather than
/// assuming one host. Returns the resolved path or panics with the list.
fn pd_video_asset(name: &str) -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(dir) = std::env::var("ZENAV1_VIDEO_ASSETS") {
        candidates.push(format!("{dir}/{name}"));
    }
    if let Ok(root) = std::env::var("ZENAV1_CORPUS_ROOT") {
        candidates.push(format!("{root}/video/pd-derf-720p/{name}"));
    }
    candidates.push(format!("{home}/work/zen/video/pd-derf-720p/{name}"));
    candidates.push(format!("/root/work/video/pd-derf-720p/{name}"));
    candidates
        .iter()
        .find(|c| std::path::Path::new(c).exists())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            panic!(
                "public-domain video asset {name} not found. Probed:\n  {}\n\
                     Fetch it with `tools/fetch_r2_assets.sh video/pd-derf-720p/ <dir>` \
                     and point ZENAV1_VIDEO_ASSETS at <dir>, or set \
                     ZENAV1_SKIP_CORPUS_TESTS=1 to skip DELIBERATELY. It is not \
                     skipped by default because every other animation test in \
                     this file synthesises its frames, so this is the only real \
                     motion the animation path ever sees.",
                candidates.join("\n  ")
            )
        })
}

/// Animated AVIF over REAL motion, not a procedural gradient.
///
/// Every other test in this module builds its frames from an arithmetic
/// expression over the pixel index. Those frames are smooth, noiseless and
/// move by a fixed offset, which is exactly the content an encoder finds
/// easiest — the same blind spot the inter gates had until
/// `tools/real_video_inter_gate.sh` (`docs/IDENTITY-STATUS.md`). This one
/// muxes three consecutive frames of a public-domain 720p clip.
///
/// The load-bearing assertion is the LAST one: the decoded frames must
/// differ from each other. A sequence that round-trips to three identical
/// images would satisfy the frame count, the timing and the dimensions
/// while proving nothing about the animation path, and that is not a
/// hypothetical — the source clips are 30 fps material published at 60, so
/// consecutive frames of the undecimated original ARE byte-identical and
/// both encoders code the second one to 24 bytes.
#[test]
fn three_frame_real_video_sequence_round_trips_with_motion_intact() {
    if std::env::var_os("ZENAV1_SKIP_CORPUS_TESTS").is_some() {
        eprintln!(
            "animation: SKIPPED by ZENAV1_SKIP_CORPUS_TESTS — the real-video \
                 animation round trip did NOT run in this invocation"
        );
        return;
    }
    let (w, h) = (128usize, 128usize);
    let (cw, ch) = (w / 2, h / 2);
    let frame_len = w * h + 2 * cw * ch;
    let path = pd_video_asset("vidyo3_128x128_8f.i420");
    let bytes = fs::read(&path).unwrap();
    assert!(
        bytes.len() >= 3 * frame_len,
        "{}: {} bytes, need at least 3 frames of {frame_len}",
        path.display(),
        bytes.len()
    );
    let plane = |f: usize, off: usize, len: usize| {
        bytes[f * frame_len + off..f * frame_len + off + len].to_vec()
    };
    let ys: Vec<Vec<u8>> = (0..3).map(|f| plane(f, 0, w * h)).collect();
    let us: Vec<Vec<u8>> = (0..3).map(|f| plane(f, w * h, cw * ch)).collect();
    let vs: Vec<Vec<u8>> = (0..3).map(|f| plane(f, w * h + cw * ch, cw * ch)).collect();
    for i in 1..3 {
        assert_ne!(
            ys[i - 1],
            ys[i],
            "source frames {} and {i} are identical — this asset cannot \
                 exercise the animation path (regenerate with \
                 tools/mk_video_assets.py, which decimates duplicated frames)",
            i - 1
        );
    }

    let out = std::env::temp_dir().join(format!("svt-animation-real-{}", std::process::id()));
    fs::create_dir_all(&out).unwrap();
    let enc = AvifEncoder::new().with_speed(7);
    let frames: Vec<_> = (0..3)
        .map(|f| AnimationFrame {
            y: &ys[f],
            u: &us[f],
            v: &vs[f],
            y_stride: w,
            alpha: None,
            duration: [100, 200, 300][f],
        })
        .collect();
    let avif = enc
        .encode_animation_yuv420(
            &frames,
            w as u32,
            h as u32,
            AnimationTiming { timescale: 1000 },
        )
        .unwrap();
    fs::write(out.join("real.avif"), &avif).unwrap();

    let result = Command::new("avifdec")
        .args(["-j", "1", "--index", "all"])
        .arg(out.join("real.avif"))
        .arg(out.join("frame.png"))
        .output()
        .expect("avifdec required for animated AVIF conformance");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let info = String::from_utf8_lossy(&result.stdout);
    assert!(info.contains("3 frames"), "{info}");
    for duration in [100, 200, 300] {
        assert!(info.contains(&format!("({duration} timescales)")), "{info}");
    }

    let mut decoded: Vec<Vec<u8>> = Vec::new();
    for i in 0..3 {
        let file = fs::File::open(out.join(format!("frame-{i:010}.png"))).unwrap();
        let mut reader = png::Decoder::new(std::io::BufReader::new(file))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let image = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((image.width, image.height), (w as u32, h as u32));
        pixels.truncate(image.buffer_size());
        decoded.push(pixels);
    }
    for i in 1..3 {
        assert_ne!(
            decoded[i - 1],
            decoded[i],
            "decoded frames {} and {i} are identical — the animation \
                 round-tripped real motion into a still",
            i - 1
        );
    }
}

#[test]
fn three_frame_alpha_sequence_decodes_with_exact_timing_and_alpha() {
    for (w, h, has_alpha, speed, lossless, screen) in [
        (64usize, 64usize, true, 7, false, false),
        (65, 67, true, 7, false, false),
        (64, 64, false, 7, false, false),
        (65, 67, false, 2, false, false),
        (64, 64, true, 7, true, false),
        (65, 67, true, 7, true, false),
        (65, 67, false, 7, true, false),
        // Lower-preset lossless screen content, including the fixed-tree
        // p4 IntraBC source path and an odd-sized animation with alpha.
        (64, 64, true, 2, true, true),
        (128, 128, true, 3, true, true),
        (65, 67, true, 2, true, true),
    ] {
        let out =
            std::env::temp_dir().join(format!("svt-animation-{}-{w}x{h}", std::process::id()));
        fs::create_dir_all(&out).unwrap();
        let enc = AvifEncoder::new().with_speed(speed).with_lossless(lossless);
        let colors: Vec<Vec<u8>> = (0..3)
            .map(|f| {
                (0..w * h)
                    .map(|i| {
                        if screen {
                            let (r, c) = (i / w, i % w);
                            let panel = ((r / 24) & 1) * 2 + ((c / 32 + f) & 1);
                            let text = (6..12).contains(&(r % 24)) && (c / 3 + r / 24 + f) % 5 != 0;
                            if text { 16 } else { [35, 110, 180, 235][panel] }
                        } else {
                            (32 + (i % w + f * 30) % 180) as u8
                        }
                    })
                    .collect()
            })
            .collect();
        let alphas: Vec<Vec<u8>> = (0..3)
            .map(|f| (0..w * h).map(|i| ((i + f * 13) % 256) as u8).collect())
            .collect();
        let uv: Vec<u8> = (0..w.div_ceil(2) * h.div_ceil(2))
            .map(|i| (100 + (i * 7) % 60) as u8)
            .collect();
        let frames: Vec<_> = (0..3)
            .map(|f| AnimationFrame {
                y: &colors[f],
                u: &uv,
                v: &uv,
                y_stride: w,
                alpha: has_alpha.then_some(alphas[f].as_slice()),
                duration: [100, 200, 300][f],
            })
            .collect();
        let avif = enc
            .encode_animation_yuv420(
                &frames,
                w as u32,
                h as u32,
                AnimationTiming { timescale: 1000 },
            )
            .unwrap_or_else(|e| {
                panic!("{w}x{h} speed {speed} lossless {lossless} screen {screen}: {e}")
            });
        fs::write(out.join("sequence.avif"), avif).unwrap();
        let result = Command::new("avifdec")
            .args(["-j", "1", "--index", "all"])
            .arg(out.join("sequence.avif"))
            .arg(out.join("frame.png"))
            .output()
            .expect("avifdec required for animated AVIF conformance");
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let info = String::from_utf8_lossy(&result.stdout);
        assert!(info.contains("3 frames"), "{info}");
        assert!(info.contains("600 timescales"), "{info}");
        for duration in [100, 200, 300] {
            assert!(info.contains(&format!("({duration} timescales)")), "{info}");
        }
        let mut alpha_settings = enc.clone();
        alpha_settings.full_range = true;
        for (i, alpha) in alphas.iter().enumerate() {
            if !has_alpha {
                continue;
            }
            let mut pipe = alpha_settings
                .build_pipeline(w as u32, h as u32)
                .with_recon_output(true);
            pipe.try_encode_frame(alpha, w).unwrap();
            let (reference, _, _) = pipe.last_recon.unwrap();
            let file = fs::File::open(out.join(format!("frame-{i:010}.png"))).unwrap();
            let mut reader = png::Decoder::new(std::io::BufReader::new(file))
                .read_info()
                .unwrap();
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            let image = reader.next_frame(&mut pixels).unwrap();
            assert_eq!(image.color_type, png::ColorType::Rgba);
            assert_eq!((image.width, image.height), (w as u32, h as u32));
            for y in 0..h {
                for x in 0..w {
                    if lossless {
                        assert_eq!(pixels[(y * w + x) * 4 + 3], alpha[y * w + x]);
                    }
                    assert_eq!(
                        pixels[(y * w + x) * 4 + 3],
                        reference[y * pipe.width as usize + x],
                        "frame {i} alpha ({x},{y})"
                    );
                }
            }
        }
        let result = Command::new("avifdec")
            .args(["-j", "1", "--index", "all"])
            .arg(out.join("sequence.avif"))
            .arg(out.join("frame.y4m"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        // ONE pipeline for all three frames, with the SAME GOP the
        // animation used. A fresh `build_pipeline` per frame would code
        // each as a standalone still, and a still is not what an
        // inter-coded sequence contains -- not even at frame 0, because
        // `intra_period > 1` selects C's video signal derivation rather
        // than its all-intra one.
        let mut pipe = enc
            .build_pipeline_gop(
                w as u32,
                h as u32,
                enc.animation_keyframes(&AnimationOptions::default())
                    .intra_period(),
            )
            .with_chroma_420(true)
            .with_image_sequence()
            .with_recon_output(true);
        for (i, source) in colors.iter().enumerate() {
            let raw = pipe.try_encode_frame_420(source, &uv, &uv, w).unwrap();
            fs::write(out.join("color.obu"), raw).unwrap();
            let mut pre = Vec::new();
            let (py, pu, pv) = pipe.last_recon_unfiltered.as_ref().unwrap();
            for (plane, stride, width, height) in [
                (py, pipe.width as usize, w, h),
                (pu, pipe.width as usize / 2, w.div_ceil(2), h.div_ceil(2)),
                (pv, pipe.width as usize / 2, w.div_ceil(2), h.div_ceil(2)),
            ] {
                for row in 0..height {
                    pre.extend_from_slice(&plane[row * stride..row * stride + width]);
                }
            }
            fs::write(out.join("color-prefilter.yuv"), pre).unwrap();
            let (y, u, v) = pipe.last_recon.take().unwrap();
            let mut expected = Vec::new();
            for (plane, stride, width, height) in [
                (&y, pipe.width as usize, w, h),
                (&u, pipe.width as usize / 2, w.div_ceil(2), h.div_ceil(2)),
                (&v, pipe.width as usize / 2, w.div_ceil(2), h.div_ceil(2)),
            ] {
                for row in 0..height {
                    expected.extend_from_slice(&plane[row * stride..row * stride + width]);
                }
            }
            if lossless {
                assert_eq!(
                    expected,
                    [source.as_slice(), uv.as_slice(), uv.as_slice()].concat()
                );
            }
            let decoded = fs::read(out.join(format!("frame-{i:010}.y4m"))).unwrap();
            let start = decoded.windows(6).position(|s| s == b"FRAME\n").unwrap() + 6;
            fs::write(out.join("color-final.yuv"), &expected).unwrap();
            assert_eq!(decoded.len() - start, expected.len());
            assert!(
                decoded[start..] == expected,
                "8-bit color frame {i}, {w}x{h}, speed {speed}, first differing byte {:?}",
                decoded[start..]
                    .iter()
                    .zip(&expected)
                    .position(|(a, b)| a != b)
            );
        }
        fs::remove_dir_all(out).unwrap();
    }
}

#[test]
fn native_ten_bit_animation_matches_color_and_alpha_reconstruction() {
    for w in [64usize, 65, 72] {
        let stride = w + 5;
        let directory =
            std::env::temp_dir().join(format!("svt-animation-hbd-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        for quality in [40.0, 98.0, 100.0] {
            for (speed, has_alpha) in [(9, true), (6, false)] {
                let enc = AvifEncoder::new()
                    .with_bit_depth(10)
                    .with_speed(speed)
                    .with_quality(quality);
                let colors: Vec<Vec<u16>> = (0..2)
                    .map(|f| {
                        (0..stride * w)
                            .map(|i| (100 + (i * 7 + f * 133) % 750) as u16)
                            .collect()
                    })
                    .collect();
                let alphas: Vec<Vec<u16>> = (0..2)
                    .map(|f| {
                        (0..w * w)
                            .map(|i| ((i * 3 + f * 47) % 1024) as u16)
                            .collect()
                    })
                    .collect();
                let u: Vec<u16> = (0..w.div_ceil(2).pow(2))
                    .map(|i| (480 + i % 64) as u16)
                    .collect();
                let v: Vec<u16> = (0..w.div_ceil(2).pow(2))
                    .map(|i| (500 + i % 32) as u16)
                    .collect();
                let frames: Vec<_> = (0..2)
                    .map(|i| AnimationFrame {
                        y: &colors[i],
                        u: &u,
                        v: &v,
                        y_stride: stride,
                        alpha: has_alpha.then_some(alphas[i].as_slice()),
                        duration: [17, 29][i],
                    })
                    .collect();
                let bytes = enc
                    .encode_animation_yuv420_hbd(
                        &frames,
                        w as u32,
                        w as u32,
                        AnimationTiming { timescale: 1000 },
                    )
                    .unwrap();
                let input = directory.join("input.avif");
                fs::write(&input, bytes).unwrap();
                for extension in ["png", "y4m"] {
                    let result = Command::new("avifdec")
                        .args(["-j", "1", "--index", "all"])
                        .arg(&input)
                        .arg(directory.join(format!("frame.{extension}")))
                        .output()
                        .unwrap();
                    assert!(
                        result.status.success(),
                        "{}",
                        String::from_utf8_lossy(&result.stderr)
                    );
                }
                // One pipeline for both frames on the animation's own GOP:
                // frame 1 is coded against frame 0, so re-encoding it as a
                // standalone still is not the same picture. The
                // recon-is-byte-inert check keeps its own pipeline and has
                // to walk the same frames to stay in step.
                let gop = enc
                    .animation_keyframes(&AnimationOptions::default())
                    .intra_period();
                let mut pipe = enc
                    .build_pipeline_gop(w as u32, w as u32, gop)
                    .with_chroma_420(true)
                    .with_image_sequence()
                    .with_recon_output(true);
                let mut pipe_no_recon = enc
                    .build_pipeline_gop(w as u32, w as u32, gop)
                    .with_chroma_420(true)
                    .with_image_sequence();
                let fps = 1000.0 / f64::from([17u32, 29][0].min([17u32, 29][1]));
                pipe.rc_config.framerate = fps;
                pipe_no_recon.rc_config.framerate = fps;
                for i in 0..2 {
                    let raw = pipe
                        .try_encode_frame_420_hbd(&colors[i], &u, &v, stride)
                        .unwrap();
                    let without_recon = pipe_no_recon
                        .try_encode_frame_420_hbd(&colors[i], &u, &v, stride)
                        .unwrap();
                    assert_eq!(
                        raw, without_recon,
                        "reconstruction must not change coded bytes"
                    );
                    fs::write(directory.join("color.obu"), raw).unwrap();
                    let mut pre = Vec::new();
                    let (pu, pv) = pipe.last_recon10_uv.as_ref().unwrap();
                    for (plane, stride, side) in [
                        (
                            pipe.last_recon10_y.as_ref().unwrap(),
                            pipe.width as usize,
                            w,
                        ),
                        (pu, pipe.width as usize / 2, w.div_ceil(2)),
                        (pv, pipe.width as usize / 2, w.div_ceil(2)),
                    ] {
                        for row in 0..side {
                            pre.extend(
                                plane[row * stride..row * stride + side]
                                    .iter()
                                    .flat_map(|n| n.to_le_bytes()),
                            );
                        }
                    }
                    fs::write(directory.join("color-prefilter.yuv"), pre).unwrap();
                    let (y, u, v) = pipe.last_recon10_final.take().unwrap();
                    let mut expected = Vec::new();
                    for (plane, stride, side) in [
                        (&y, pipe.width as usize, w),
                        (&u, pipe.width as usize / 2, w.div_ceil(2)),
                        (&v, pipe.width as usize / 2, w.div_ceil(2)),
                    ] {
                        for row in 0..side {
                            expected.extend(
                                plane[row * stride..row * stride + side]
                                    .iter()
                                    .flat_map(|n| n.to_le_bytes()),
                            );
                        }
                    }
                    if quality == 100.0 {
                        let mut source: Vec<u8> = colors[i]
                            .chunks_exact(stride)
                            .flat_map(|row| row[..w].iter().flat_map(|v| v.to_le_bytes()))
                            .collect();
                        source.extend(frames[i].u.iter().flat_map(|v| v.to_le_bytes()));
                        source.extend(frames[i].v.iter().flat_map(|v| v.to_le_bytes()));
                        assert_eq!(expected, source, "native lossless color must equal source");
                    }
                    assert!(
                        y.iter().any(|n| n & 3 != 0),
                        "fixture must preserve native low bits"
                    );
                    let decoded = fs::read(directory.join(format!("frame-{i:010}.y4m"))).unwrap();
                    let offset = decoded.windows(6).position(|p| p == b"FRAME\n").unwrap() + 6;
                    fs::write(directory.join("color-final.yuv"), &expected).unwrap();
                    assert_eq!(decoded.len() - offset, expected.len());
                    assert!(
                        decoded[offset..] == expected,
                        "10-bit color frame {i}, side {w}, quality {quality}, first differing byte {:?}",
                        decoded[offset..]
                            .iter()
                            .zip(&expected)
                            .position(|(a, b)| a != b)
                    );

                    if !has_alpha {
                        continue;
                    }
                    let mut settings = enc.clone();
                    settings.full_range = true;
                    let mut pipe = settings
                        .build_pipeline(w as u32, w as u32)
                        .with_recon_output(true);
                    pipe.try_encode_frame_hbd(&alphas[i], w).unwrap();
                    let (alpha, _, _) = pipe.last_recon10_final.unwrap();
                    assert_eq!(alpha.len(), pipe.width as usize * pipe.height as usize);
                    let file =
                        fs::File::open(directory.join(format!("frame-{i:010}.png"))).unwrap();
                    let mut reader = png::Decoder::new(std::io::BufReader::new(file))
                        .read_info()
                        .unwrap();
                    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
                    let info = reader.next_frame(&mut pixels).unwrap();
                    assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
                    assert_eq!(info.color_type, png::ColorType::Rgba);
                    assert_eq!((info.width as usize, info.height as usize), (w, w));
                    for (pixel_index, pixel) in pixels.as_chunks::<8>().0.iter().enumerate() {
                        let sample =
                            alpha[(pixel_index / w) * pipe.width as usize + pixel_index % w];
                        if quality == 100.0 {
                            assert_eq!(
                                sample, alphas[i][pixel_index],
                                "native lossless alpha must equal source"
                            );
                        }
                        let actual = u16::from_be_bytes([pixel[6], pixel[7]]);
                        // PNG expands alpha to 16 bits. Recover the native 10-bit
                        // integer to avoid testing the reader's expansion rounding.
                        let native = ((u32::from(actual) * 1023 + 32767) / 65535) as u16;
                        assert_eq!(native, sample, "10-bit alpha frame {i}");
                    }
                }
            }
        }
        fs::remove_dir_all(directory).unwrap();
    }
}

#[test]
fn monochrome_animation_decodes_with_exact_luma_and_alpha() {
    fn luma_sample(i: usize, frame: usize, depth: u8) -> u32 {
        let scale = 1u32 << (depth - 8);
        (32 + (i * 7 + frame * 30) % 180) as u32 * scale + i as u32 % scale
    }
    macro_rules! exercise {
            ($sample:ty, $depth:expr, $speed:expr, $entry:ident, $raw:ident, $sizes:expr) => {
                for (w, h) in $sizes {
                    for quality in [40.0, 98.0, 100.0] {
                        for has_alpha in [false, true] {
                            let dir = std::env::temp_dir().join(format!("svt-mono-animation-{}-{}-{w}x{h}-{}-{quality}-{has_alpha}", std::process::id(), $depth, $speed));
                            fs::create_dir_all(&dir).unwrap();
                            let stride = w + 5;
                            let max = (1u32 << $depth) - 1;
                            let colors: Vec<Vec<$sample>> = (0..2).map(|f| {
                                (0..stride*h).map(|i| luma_sample(i, f, $depth) as $sample).collect()
                            }).collect();
                            let alphas: Vec<Vec<$sample>> = (0..2).map(|f| {
                                (0..w*h).map(|i| ((i*3+f*47) as u32 & max) as $sample).collect()
                            }).collect();
                            let frames: Vec<_> = (0..2).map(|i| MonochromeAnimationFrame {
                                y: &colors[i], y_stride: stride,
                                alpha: has_alpha.then_some(alphas[i].as_slice()), duration: [17, 29][i],
                            }).collect();
                            let enc = AvifEncoder::new().with_bit_depth($depth).with_speed($speed).with_quality(quality);
                            let bytes = enc.$entry(&frames, w as u32, h as u32, AnimationTiming { timescale: 1000 }).unwrap();
                            fs::write(dir.join("input.avif"), bytes).unwrap();
                            for extension in ["y4m", "png"] {
                                let result = Command::new("avifdec").args(["-j", "1", "--index", "all"])
                                    .arg(dir.join("input.avif")).arg(dir.join(format!("frame.{extension}"))).output().unwrap();
                                assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
                            }
                            // The colour references follow the product's own GOP
                            // choice: 8-bit mono animations inter-code (561267534),
                            // and fall back to all-key when an inter frame would be
                            // coded-lossless (`encode_monochrome_animation_samples`).
                            let reference_run = |gop: u32| {
                                let mut pipe = enc.build_pipeline_gop(w as u32, h as u32, gop).with_chroma_420(false).with_image_sequence().with_recon_output(true);
                                pipe.rc_config.framerate = 1000.0 / 17.0;
                                (0..2).map(|i| {
                                    pipe.$raw(&colors[i], stride)?;
                                    Ok(if $depth == 8 {
                                        pipe.last_recon.take().unwrap().0.into_iter().map(u16::from).collect::<Vec<u16>>()
                                    } else { pipe.last_recon10_final.take().unwrap().0 })
                                }).collect::<svtav1_encoder::EncodeResult<Vec<_>>>().map(|refs| (refs, pipe.width as usize))
                            };
                            let (color_refs, color_width) = match reference_run(enc.animation_keyframes(&AnimationOptions::default()).intra_period()) {
                                Err(e) if matches!(e.error(), svtav1_encoder::EncodeError::UnsupportedConfig(why) if is_mono_inter_refusal(why)) => reference_run(1).unwrap(),
                                r => r.unwrap(),
                            };
                            let mut alpha_settings = enc.clone();
                            alpha_settings.full_range = true;
                            let mut alpha_pipe = alpha_settings.build_pipeline(w as u32, h as u32).with_image_sequence().with_recon_output(true);
                            alpha_pipe.rc_config.framerate = 1000.0 / 17.0;
                            for i in 0..2 {
                                let reference = &color_refs[i];
                                let y4m = fs::read(dir.join(format!("frame-{i:010}.y4m"))).unwrap();
                                let header_end = y4m.iter().position(|&b| b == b'\n').unwrap();
                                let header = std::str::from_utf8(&y4m[..header_end]).unwrap();
                                assert!(header.contains(if $depth == 8 { "Cmono " } else { "Cmono10 " }), "{header}");
                                assert_eq!(&y4m[header_end+1..header_end+7], b"FRAME\n");
                                let pixels = &y4m[header_end+7..];
                                assert_eq!(pixels.len(), w*h*if $depth == 8 { 1 } else { 2 });
                                for y in 0..h { for x in 0..w {
                                    let offset = y*w+x;
                                    let actual = if $depth == 8 { u16::from(pixels[offset]) }
                                        else { u16::from_le_bytes([pixels[2*offset], pixels[2*offset+1]]) };
                                    if quality == 100.0 { assert_eq!(actual, colors[i][y*stride+x] as u16, "lossless luma must equal source"); }
                                    assert_eq!(actual, reference[y*color_width+x], "luma depth={} {w}x{h} q={quality} frame={i} ({x},{y})", $depth);
                                }}
                                if has_alpha {
                                    alpha_pipe.$raw(&alphas[i], w).unwrap();
                                    let reference: Vec<u16> = if $depth == 8 {
                                        alpha_pipe.last_recon.take().unwrap().0.into_iter().map(u16::from).collect()
                                    } else { alpha_pipe.last_recon10_final.take().unwrap().0 };
                                    let mut reader = png::Decoder::new(std::io::BufReader::new(fs::File::open(dir.join(format!("frame-{i:010}.png"))).unwrap())).read_info().unwrap();
                                    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
                                    let info = reader.next_frame(&mut pixels).unwrap();
                                    assert_eq!(info.color_type, png::ColorType::GrayscaleAlpha);
                                    assert_eq!(info.bit_depth, if $depth == 8 { png::BitDepth::Eight } else { png::BitDepth::Sixteen });
                                    assert_eq!((info.width, info.height), (w as u32, h as u32));
                                    for y in 0..h { for x in 0..w {
                                        let pixel = y*w+x;
                                        let actual = if $depth == 8 { u16::from(pixels[2*pixel+1]) } else {
                                            let wide = u16::from_be_bytes([pixels[4*pixel+2], pixels[4*pixel+3]]);
                                            ((u32::from(wide)*1023+32767)/65535) as u16
                                        };
                                        if quality == 100.0 { assert_eq!(actual, alphas[i][y*w+x] as u16, "lossless alpha must equal source"); }
                                        assert_eq!(actual, reference[y*alpha_pipe.width as usize+x], "alpha depth={} {w}x{h} q={quality} frame={i} ({x},{y})", $depth);
                                    }}
                                }
                            }
                            fs::remove_dir_all(dir).unwrap();
                        }
                    }
                }
            };
        }
    exercise!(
        u8,
        8,
        7,
        encode_animation_mono,
        try_encode_frame,
        [(64usize, 80usize), (65, 67)]
    );
    exercise!(
        u8,
        8,
        2,
        encode_animation_mono,
        try_encode_frame,
        [(64usize, 64usize), (64, 80), (65, 67)]
    );
    exercise!(
        u16,
        10,
        9,
        encode_animation_mono_hbd,
        try_encode_frame_hbd,
        [(64usize, 80usize), (65, 67)]
    );
    exercise!(
        u16,
        10,
        2,
        encode_animation_mono_hbd,
        try_encode_frame_hbd,
        [(64usize, 80usize), (65, 67)]
    );
}

#[test]
fn validates_whole_monochrome_animation_before_encoding() {
    let plane = vec![128; 65 * 67];
    let frames = [
        MonochromeAnimationFrame {
            y: &plane,
            y_stride: 65,
            alpha: None,
            duration: 1,
        },
        MonochromeAnimationFrame {
            y: &plane,
            y_stride: 65,
            alpha: None,
            duration: 0,
        },
    ];
    // Validate the whole submission, including an invalid second frame.
    assert!(matches!(
        AvifEncoder::new()
            .with_speed(2)
            .encode_animation_mono(&frames, 65, 67, AnimationTiming { timescale: 1000 })
            .as_ref()
            .map_err(|error| error.error()),
        Err(EncodeError::InvalidDimensions {
            width: 65,
            height: 67,
            ..
        })
    ));
}

#[test]
fn validates_crop_before_encoding() {
    let plane = vec![128; 64 * 80];
    let frames = [AnimationFrame {
        y: &plane,
        u: &plane,
        v: &plane,
        y_stride: 64,
        alpha: None,
        duration: 1,
    }];
    for crop in [
        CropRect::new(0, 0, 0, 80),
        CropRect::new(0, 0, 64, 0),
        CropRect::new(64, 0, 1, 1),
        CropRect::new(0, 80, 1, 1),
        CropRect::new(1, 0, 64, 80),
        CropRect::new(0, 1, 64, 80),
        CropRect::new(u32::MAX, 0, 2, 2),
        CropRect::new(0, 0, u32::MAX, 1),
    ] {
        let options = AnimationOptions {
            crop: Some(crop),
            ..AnimationOptions::default()
        };
        assert!(matches!(
            AvifEncoder::new()
                .encode_animation_yuv420_with_options(
                    &frames,
                    64,
                    80,
                    AnimationTiming { timescale: 1000 },
                    &options
                )
                .as_ref()
                .map_err(|error| error.error()),
            Err(EncodeError::UnsupportedConfig(
                "crop rectangle must be nonempty and within the image"
            ))
        ));
    }
}

#[test]
fn validates_orientation_before_encoding() {
    let plane = vec![128; 64 * 64];
    let frames = [AnimationFrame {
        y: &plane,
        u: &plane,
        v: &plane,
        y_stride: 64,
        alpha: None,
        duration: 1,
    }];
    for (rotation, mirror) in [(4, 0), (255, 0), (0, 2), (0, 255)] {
        let options = AnimationOptions {
            rotation: Some(rotation),
            mirror: Some(mirror),
            ..AnimationOptions::default()
        };
        assert!(matches!(
            AvifEncoder::new()
                .encode_animation_yuv420_with_options(
                    &frames,
                    64,
                    64,
                    AnimationTiming { timescale: 1000 },
                    &options
                )
                .as_ref()
                .map_err(|error| error.error()),
            Err(EncodeError::UnsupportedConfig(
                "rotation must be 0..=3 and mirror axis must be 0..=1"
            ))
        ));
    }
}

#[test]
fn validates_pixel_aspect_ratio_before_encoding() {
    let plane = vec![128; 64 * 64];
    let frames = [AnimationFrame {
        y: &plane,
        u: &plane,
        v: &plane,
        y_stride: 64,
        alpha: None,
        duration: 1,
    }];
    for (h, v) in [(0, 0), (0, 1), (1, 0), (2, 1), (1, 2)] {
        let options = AnimationOptions {
            pixel_aspect_ratio: Some(PaspBox::new(h, v)),
            ..AnimationOptions::default()
        };
        assert!(matches!(
            AvifEncoder::new()
                .encode_animation_yuv420_with_options(
                    &frames,
                    64,
                    64,
                    AnimationTiming { timescale: 1000 },
                    &options
                )
                .as_ref()
                .map_err(|error| error.error()),
            Err(EncodeError::UnsupportedConfig(
                "AVIF pixel aspect ratio must be positive and 1:1"
            ))
        ));
    }
}

#[test]
fn validates_whole_animation_before_encoding() {
    let enc = AvifEncoder::new();
    assert!(
        enc.encode_animation_yuv420(&[], 64, 64, AnimationTiming { timescale: 1000 })
            .is_err()
    );
    let p = vec![128; 64 * 64];
    let frame = AnimationFrame {
        y: &p,
        u: &p,
        v: &p,
        y_stride: 64,
        alpha: None,
        duration: 0,
    };
    assert!(
        enc.encode_animation_yuv420(&[frame], 64, 64, AnimationTiming { timescale: 1000 })
            .is_err()
    );
}

#[test]
fn animation_refuses_444_setting_instead_of_coding_420_silently() {
    let y = [128u8; 64];
    let uv = [128u8; 16];
    let frames = [AnimationFrame {
        y: &y,
        u: &uv,
        v: &uv,
        y_stride: 8,
        alpha: None,
        duration: 1,
    }];
    let encoder =
        AvifEncoder::new().with_chroma_subsampling(super::super::ChromaSubsampling::Yuv444);
    let error = encoder
        .encode_animation_yuv420(&frames, 8, 8, AnimationTiming { timescale: 1000 })
        .unwrap_err();
    assert!(
        matches!(error.error(), EncodeError::UnsupportedConfig(reason) if reason.contains("4:4:4"))
    );
}

fn decode_obu_u16_planes(obu: &[u8], expected_bd: u8) -> (usize, usize, Vec<Vec<u16>>) {
    use rav1d_safe::{Decoder, Planes, Settings};
    let mut settings = Settings::default();
    settings.threads = 1;
    let mut dec = Decoder::with_settings(settings).unwrap();
    let frame = match dec.decode(obu).unwrap() {
        Some(f) => f,
        None => dec
            .flush()
            .unwrap()
            .into_iter()
            .next()
            .expect("independent sync-sample OBU must decode to a frame"),
    };
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let planes: Vec<Vec<u16>> = match frame.planes() {
        Planes::Depth8(p) => {
            assert_eq!(expected_bd, 8);
            let mut out = vec![p.y().rows().flatten().map(|&v| u16::from(v)).collect()];
            if let Some(u) = p.u() {
                out.push(u.rows().flatten().map(|&v| u16::from(v)).collect());
            }
            if let Some(v) = p.v() {
                out.push(v.rows().flatten().map(|&v| u16::from(v)).collect());
            }
            out
        }
        Planes::Depth16(p) => {
            assert_eq!(expected_bd, 10);
            let mut out = vec![p.y().rows().flatten().copied().collect()];
            if let Some(u) = p.u() {
                out.push(u.rows().flatten().copied().collect());
            }
            if let Some(v) = p.v() {
                out.push(v.rows().flatten().copied().collect());
            }
            out
        }
    };
    (w, h, planes)
}

#[test]
fn yuv444_and_rgb_identity_planar_animation_decodes_exact_frames() {
    use super::super::{ChromaSubsampling, NativePreset, SvtReference};
    use zenpixels::{
        BitPacking, Cicp, MatrixCoefficients, PlanarView, PlaneFormat, PlaneRole, PlaneView,
        SampleStride, SampleType, SignalRange,
    };

    struct Case {
        label: &'static str,
        w: usize,
        h: usize,
        bit_depth: u8,
        rgb: bool,
        lossless: bool,
        with_alpha: bool,
        reference: SvtReference,
        preset: i8,
    }

    let cases = [
        Case {
            label: "8b_ycbcr_lossy_64",
            w: 64,
            h: 64,
            bit_depth: 8,
            rgb: false,
            lossless: false,
            with_alpha: false,
            reference: SvtReference::Mainline431,
            preset: 6,
        },
        Case {
            label: "8b_ycbcr_lossless_odd_alpha",
            w: 33,
            h: 29,
            bit_depth: 8,
            rgb: false,
            lossless: true,
            with_alpha: true,
            reference: SvtReference::Ratchet,
            preset: 6,
        },
        Case {
            label: "8b_rgb_lossless_odd",
            w: 35,
            h: 27,
            bit_depth: 8,
            rgb: true,
            lossless: true,
            with_alpha: false,
            reference: SvtReference::Mainline431,
            preset: 6,
        },
        Case {
            label: "8b_rgb_lossless_odd_alpha",
            w: 35,
            h: 27,
            bit_depth: 8,
            rgb: true,
            lossless: true,
            with_alpha: true,
            reference: SvtReference::Ratchet,
            preset: 6,
        },
        Case {
            label: "10b_ycbcr_lossy_m9_odd",
            w: 33,
            h: 29,
            bit_depth: 10,
            rgb: false,
            lossless: false,
            with_alpha: true,
            reference: SvtReference::Ratchet,
            preset: 9,
        },
        Case {
            label: "10b_ycbcr_lossless_odd_alpha",
            w: 33,
            h: 29,
            bit_depth: 10,
            rgb: false,
            lossless: true,
            with_alpha: true,
            reference: SvtReference::Ratchet,
            preset: 9,
        },
        Case {
            label: "10b_rgb_lossless_odd_alpha",
            w: 35,
            h: 27,
            bit_depth: 10,
            rgb: true,
            lossless: true,
            with_alpha: true,
            reference: SvtReference::Ratchet,
            preset: 9,
        },
    ];

    let durations = [75u32, 150, 225];

    for case in cases {
        let (w, h) = (case.w, case.h);
        let max_val = (1u32 << case.bit_depth) - 1;
        let stride = w + 5;
        let poison = max_val as u16;

        // Build 3 distinct frames (plane0, plane1, plane2, alpha) in both tight and strided layouts.
        let mut tight_planes: Vec<[Vec<u16>; 4]> = Vec::with_capacity(3);
        let mut strided_u8: Vec<[Vec<u8>; 4]> = Vec::with_capacity(3);
        let mut strided_u16: Vec<[Vec<u16>; 4]> = Vec::with_capacity(3);

        for f in 0..3usize {
            let p0: Vec<u16> = (0..w * h)
                .map(|i| {
                    let (r, c) = (i / w, i % w);
                    (((r * 17 + c * 11 + f * 73) * max_val as usize / 255) % (max_val as usize + 1))
                        as u16
                })
                .collect();
            let p1: Vec<u16> = (0..w * h)
                .map(|i| {
                    let (r, c) = (i / w, i % w);
                    (((r * 7 + c * 23 + f * 59 + 40) * max_val as usize / 255)
                        % (max_val as usize + 1)) as u16
                })
                .collect();
            let p2: Vec<u16> = (0..w * h)
                .map(|i| {
                    let (r, c) = (i / w, i % w);
                    (((r * 29 + c * 5 + f * 97 + 80) * max_val as usize / 255)
                        % (max_val as usize + 1)) as u16
                })
                .collect();
            let pa: Vec<u16> = (0..w * h)
                .map(|i| {
                    let (r, c) = (i / w, i % w);
                    (((r * 13 + c * 19 + f * 41) * max_val as usize / 255) % (max_val as usize + 1))
                        as u16
                })
                .collect();

            let pad16 = |src: &[u16]| {
                let mut dst = vec![poison; stride * h];
                for r in 0..h {
                    dst[r * stride..r * stride + w].copy_from_slice(&src[r * w..(r + 1) * w]);
                }
                dst
            };
            let pad8 = |src: &[u16]| {
                let mut dst = vec![0xA5u8; stride * h];
                for r in 0..h {
                    for c in 0..w {
                        dst[r * stride + c] = src[r * w + c] as u8;
                    }
                }
                dst
            };
            strided_u8.push([pad8(&p0), pad8(&p1), pad8(&p2), pad8(&pa)]);
            strided_u16.push([pad16(&p0), pad16(&p1), pad16(&p2), pad16(&pa)]);
            tight_planes.push([p0, p1, p2, pa]);
        }

        let roles = if case.rgb {
            [PlaneRole::R, PlaneRole::G, PlaneRole::B]
        } else {
            [PlaneRole::Y, PlaneRole::Cb, PlaneRole::Cr]
        };

        let mut views = Vec::with_capacity(3);
        for f in 0..3 {
            let mut pv = Vec::with_capacity(4);
            for (idx, role) in roles.iter().copied().enumerate() {
                let plane = if case.bit_depth == 8 {
                    PlaneView::from_samples_strided(
                        &strided_u8[f][idx],
                        w as u32,
                        h as u32,
                        SampleStride(stride),
                        PlaneFormat::new(role, SampleType::U8),
                    )
                    .unwrap()
                } else {
                    PlaneView::from_samples_strided(
                        &strided_u16[f][idx],
                        w as u32,
                        h as u32,
                        SampleStride(stride),
                        PlaneFormat::new(role, SampleType::U16)
                            .try_with_packing(BitPacking::U10_LSB)
                            .unwrap(),
                    )
                    .unwrap()
                };
                pv.push(plane);
            }
            if case.with_alpha {
                let alpha_plane = if case.bit_depth == 8 {
                    PlaneView::from_samples_strided(
                        &strided_u8[f][3],
                        w as u32,
                        h as u32,
                        SampleStride(stride),
                        PlaneFormat::new(PlaneRole::Alpha, SampleType::U8),
                    )
                    .unwrap()
                } else {
                    PlaneView::from_samples_strided(
                        &strided_u16[f][3],
                        w as u32,
                        h as u32,
                        SampleStride(stride),
                        PlaneFormat::new(PlaneRole::Alpha, SampleType::U16)
                            .try_with_packing(BitPacking::U10_LSB)
                            .unwrap(),
                    )
                    .unwrap()
                };
                pv.push(alpha_plane);
            }
            let mut view = PlanarView::new(w as u32, h as u32, &pv).unwrap();
            if case.rgb {
                view = view
                    .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
                    .with_range_override(SignalRange::Full);
            } else {
                view = view
                    .with_matrix_coefficients(MatrixCoefficients::BT709)
                    .with_range_override(SignalRange::Full);
            }
            views.push(view);
        }

        let frames: Vec<PlanarAnimationFrame<'_>> = views
            .into_iter()
            .zip(durations)
            .map(|(view, duration)| PlanarAnimationFrame { view, duration })
            .collect();

        let mut enc = AvifEncoder::new()
            .with_reference(case.reference)
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .with_bit_depth(case.bit_depth)
            .with_speed(NativePreset::new(case.preset).unwrap())
            .with_lossless(case.lossless);
        if case.rgb {
            enc = enc.with_cicp(Cicp::SRGB);
        }

        let avif = enc
            .encode_animation_planar(
                &frames,
                AnimationTiming { timescale: 1000 },
                &AnimationOptions::default(),
            )
            .unwrap_or_else(|e| panic!("{}: encode failed: {e}", case.label));

        // 1. Parse container with zenavif-parse and verify av1C + sync samples + timing.
        let parser = zenavif_parse::AvifParser::from_bytes(&avif)
            .unwrap_or_else(|e| panic!("{}: parse failed: {e}", case.label));
        let info = parser.animation_info().expect("animated AVIF");
        assert_eq!(info.frame_count, 3, "{}: frame_count", case.label);
        assert_eq!(info.has_alpha, case.with_alpha, "{}: has_alpha", case.label);
        let cfg = parser.av1_config().expect("av1C config");
        assert_eq!(
            cfg.profile, 1,
            "{}: seq_profile must be 1 (High)",
            case.label
        );
        assert_eq!(cfg.bit_depth, case.bit_depth, "{}: bit_depth", case.label);
        assert!(!cfg.monochrome, "{}: monochrome must be false", case.label);
        assert_eq!(cfg.chroma_subsampling_x, 0, "{}: ssx must be 0", case.label);
        assert_eq!(cfg.chroma_subsampling_y, 0, "{}: ssy must be 0", case.label);
        assert_eq!(
            cfg.chroma_sample_position, 0,
            "{}: csp must be 0",
            case.label
        );

        // 2. Decode every frame's OBU independently via rav1d-safe (proves sync samples too).
        let mut decoded_color: Vec<Vec<Vec<u16>>> = Vec::with_capacity(3);
        for (i, &want_dur) in durations.iter().enumerate() {
            let timing = parser.frame_timing(i).unwrap();
            assert_eq!(
                timing.duration_in_timescales, want_dur,
                "{}: dur[{i}]",
                case.label
            );
            let frame_ref = parser.frame(i).unwrap();
            let (dw, dh, planes) = decode_obu_u16_planes(&frame_ref.data, case.bit_depth);
            assert_eq!((dw, dh), (w, h), "{}: color dims[{i}]", case.label);
            assert_eq!(planes.len(), 3, "{}: color plane count[{i}]", case.label);
            if case.lossless {
                let expected = if case.rgb {
                    // AV1 Identity/RGB maps R,G,B -> G(0), B(1), R(2).
                    [
                        &tight_planes[i][1],
                        &tight_planes[i][2],
                        &tight_planes[i][0],
                    ]
                } else {
                    [
                        &tight_planes[i][0],
                        &tight_planes[i][1],
                        &tight_planes[i][2],
                    ]
                };
                for p in 0..3 {
                    assert_eq!(
                        &planes[p], expected[p],
                        "{}: lossless color plane {p} mismatch at frame {i}",
                        case.label
                    );
                }
            }
            decoded_color.push(planes);

            if case.with_alpha {
                let alpha_obu = frame_ref.alpha_data.as_deref().expect("alpha OBU");
                let (aw, ah, aplanes) = decode_obu_u16_planes(alpha_obu, case.bit_depth);
                assert_eq!((aw, ah), (w, h), "{}: alpha dims[{i}]", case.label);
                assert_eq!(aplanes.len(), 1, "{}: alpha mono[{i}]", case.label);
                if case.lossless {
                    assert_eq!(
                        aplanes[0], tight_planes[i][3],
                        "{}: lossless alpha mismatch at frame {i}",
                        case.label
                    );
                }
            } else {
                assert!(frame_ref.alpha_data.is_none());
            }
        }
        assert!(
            decoded_color.windows(2).any(|pair| pair[0] != pair[1]),
            "{}: decoded frames must vary",
            case.label
        );

        // 3. Independent container decode with avifdec (dav1d-backed).
        let out =
            std::env::temp_dir().join(format!("svt-anim444-{}-{}", std::process::id(), case.label));
        let _ = fs::remove_dir_all(&out);
        fs::create_dir_all(&out).unwrap();
        let avif_path = out.join("seq.avif");
        fs::write(&avif_path, &avif).unwrap();
        let result = Command::new("avifdec")
            .args(["-j", "1", "--index", "all"])
            .arg(&avif_path)
            .arg(out.join("frame.png"))
            .output()
            .expect("avifdec required for animated AVIF conformance");
        assert!(
            result.status.success(),
            "{}: avifdec failed: {}",
            case.label,
            String::from_utf8_lossy(&result.stderr)
        );
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(stdout.contains("3 frames"), "{}: {stdout}", case.label);
        for d in durations {
            assert!(
                stdout.contains(&format!("({d} timescales)")),
                "{}: missing duration {d} in {stdout}",
                case.label
            );
        }
        // For 8-bit RGB identity lossless, verify exact pixel-for-pixel PNG RGB/RGBA match!
        if case.rgb && case.lossless && case.bit_depth == 8 {
            for i in 0..3 {
                let file = fs::File::open(out.join(format!("frame-{i:010}.png"))).unwrap();
                let mut reader = png::Decoder::new(std::io::BufReader::new(file))
                    .read_info()
                    .unwrap();
                let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
                let image = reader.next_frame(&mut pixels).unwrap();
                assert_eq!((image.width as usize, image.height as usize), (w, h));
                pixels.truncate(image.buffer_size());
                let want_ct = if case.with_alpha {
                    png::ColorType::Rgba
                } else {
                    png::ColorType::Rgb
                };
                assert_eq!(image.color_type, want_ct, "{}: png color_type", case.label);
                let channels = if case.with_alpha { 4 } else { 3 };
                for px in 0..w * h {
                    let base = px * channels;
                    assert_eq!(
                        pixels[base], tight_planes[i][0][px] as u8,
                        "{}: R[{i}][{px}]",
                        case.label
                    );
                    assert_eq!(
                        pixels[base + 1],
                        tight_planes[i][1][px] as u8,
                        "{}: G[{i}][{px}]",
                        case.label
                    );
                    assert_eq!(
                        pixels[base + 2],
                        tight_planes[i][2][px] as u8,
                        "{}: B[{i}][{px}]",
                        case.label
                    );
                    if case.with_alpha {
                        assert_eq!(
                            pixels[base + 3],
                            tight_planes[i][3][px] as u8,
                            "{}: A[{i}][{px}]",
                            case.label
                        );
                    }
                }
            }
        }
        // When the local avifdec links libaom as well as dav1d, cross-check
        // every decoded frame byte-for-byte between libaom and dav1d.
        let avifdec_ver = Command::new("avifdec").arg("--version").output().unwrap();
        let ver_str = String::from_utf8_lossy(&avifdec_ver.stdout);
        if ver_str.contains("aom [enc/dec]") {
            let aom_res = Command::new("avifdec")
                .args(["-c", "aom", "-j", "1", "--index", "all"])
                .arg(&avif_path)
                .arg(out.join("aom-frame.png"))
                .output()
                .expect("avifdec -c aom");
            assert!(
                aom_res.status.success(),
                "{}: avifdec -c aom failed: {}",
                case.label,
                String::from_utf8_lossy(&aom_res.stderr)
            );
            for i in 0..3 {
                let dav_png = fs::read(out.join(format!("frame-{i:010}.png"))).unwrap();
                let aom_png = fs::read(out.join(format!("aom-frame-{i:010}.png"))).unwrap();
                assert_eq!(
                    dav_png, aom_png,
                    "{}: dav1d vs libaom decoded PNG mismatch at frame {i}",
                    case.label
                );
            }
        }
        let _ = fs::remove_dir_all(&out);
    }
}

#[test]
fn planar_444_animation_refuses_mismatched_configs_and_roles() {
    use super::super::{ChromaSubsampling, EncodingPolicy, NativePreset, SvtReference};
    use zenpixels::{
        BitPacking, Cicp, MatrixCoefficients, PlanarView, PlaneFormat, PlaneRole, PlaneView,
        SampleType, SignalRange,
    };

    let (w, h) = (16u32, 16u32);
    let data8 = vec![120u8; (w * h) as usize];
    let uv8 = vec![128u8; ((w / 2) * (h / 2)) as usize];
    let data10 = vec![512u16; (w * h) as usize];
    let timing = AnimationTiming { timescale: 1000 };
    let opts = AnimationOptions::default();

    let mk8 = |role| {
        PlaneView::from_samples(&data8, w, h, PlaneFormat::new(role, SampleType::U8)).unwrap()
    };
    let mk420 = |role| {
        PlaneView::from_samples(
            &uv8,
            w / 2,
            h / 2,
            PlaneFormat::new(role, SampleType::U8).with_subsampling_420(),
        )
        .unwrap()
    };
    let mk10 = |role| {
        PlaneView::from_samples(
            &data10,
            w,
            h,
            PlaneFormat::new(role, SampleType::U16)
                .try_with_packing(BitPacking::U10_LSB)
                .unwrap(),
        )
        .unwrap()
    };

    let yuv444_view = PlanarView::new(
        w,
        h,
        &[mk8(PlaneRole::Y), mk8(PlaneRole::Cb), mk8(PlaneRole::Cr)],
    )
    .unwrap();
    let yuv420_view = PlanarView::new(
        w,
        h,
        &[
            mk8(PlaneRole::Y),
            mk420(PlaneRole::Cb),
            mk420(PlaneRole::Cr),
        ],
    )
    .unwrap();
    let rgb_view = PlanarView::new(
        w,
        h,
        &[mk8(PlaneRole::R), mk8(PlaneRole::G), mk8(PlaneRole::B)],
    )
    .unwrap()
    .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
    .with_range_override(SignalRange::Full);
    let yuv422_cb = PlaneView::from_samples(
        &data8[..(w as usize / 2) * h as usize],
        w / 2,
        h,
        PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let yuv422_cr = PlaneView::from_samples(
        &data8[..(w as usize / 2) * h as usize],
        w / 2,
        h,
        PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling(2, 1),
    )
    .unwrap();
    let yuv422_view = PlanarView::new(w, h, &[mk8(PlaneRole::Y), yuv422_cb, yuv422_cr]).unwrap();

    // 4:4:4 planes on 4:2:0-configured encoder -> refused
    assert!(matches!(
        AvifEncoder::new()
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: yuv444_view.clone(),
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // 4:2:0 planes on 4:4:4-configured encoder -> refused
    let enc444 = AvifEncoder::new().with_chroma_subsampling(ChromaSubsampling::Yuv444);
    assert!(matches!(
        enc444
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: yuv420_view,
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // RGB planes on 4:2:0-configured encoder -> refused
    assert!(matches!(
        AvifEncoder::new()
            .with_cicp(Cicp::SRGB)
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: rgb_view.clone(),
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // RGB planes with non-Identity matrix -> refused
    let rgb_bt709 = rgb_view
        .clone()
        .with_matrix_coefficients(MatrixCoefficients::BT709);
    assert!(matches!(
        enc444
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: rgb_bt709,
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // RGB sRGB-identity with limited range -> refused
    let rgb_limited = rgb_view.clone().with_range_override(SignalRange::Narrow);
    assert!(matches!(
        enc444
            .clone()
            .with_cicp(Cicp::SRGB)
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: rgb_limited,
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // 4:2:2 subsampling -> refused
    assert!(matches!(
        enc444
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: yuv422_view,
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));

    // Mixed color plane roles across frames ([R, G, B] then [Y, Cb, Cr]) -> refused
    let yuv444_identity = yuv444_view
        .clone()
        .with_matrix_coefficients(MatrixCoefficients::IDENTITY)
        .with_range_override(SignalRange::Full);
    assert!(matches!(
        enc444
            .clone()
            .with_cicp(Cicp::SRGB)
            .encode_animation_planar(
                &[
                    PlanarAnimationFrame {
                        view: rgb_view,
                        duration: 50
                    },
                    PlanarAnimationFrame {
                        view: yuv444_identity,
                        duration: 50
                    },
                ],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(msg)) if msg.contains("same color plane roles")
    ));

    // 10-bit 4:4:4 on Mainline431 -> refused; SvtParity(Ratchet) lossy M9 -> refused, lossless -> ok
    let yuv444_10 = PlanarView::new(
        w,
        h,
        &[mk10(PlaneRole::Y), mk10(PlaneRole::Cb), mk10(PlaneRole::Cr)],
    )
    .unwrap();
    assert!(matches!(
        enc444
            .clone()
            .with_reference(SvtReference::Mainline431)
            .with_bit_depth(10)
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: yuv444_10.clone(),
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    let ratchet_parity_m9 = enc444
        .clone()
        .with_reference(SvtReference::Ratchet)
        .with_bit_depth(10)
        .with_speed(NativePreset::new(9).unwrap())
        .with_policy(EncodingPolicy::SvtParity(SvtReference::Ratchet));
    assert!(matches!(
        ratchet_parity_m9
            .encode_animation_planar(
                &[PlanarAnimationFrame {
                    view: yuv444_10.clone(),
                    duration: 50
                }],
                timing,
                &opts,
            )
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
    ratchet_parity_m9
        .with_lossless(true)
        .encode_animation_planar(
            &[PlanarAnimationFrame {
                view: yuv444_10,
                duration: 50,
            }],
            timing,
            &opts,
        )
        .expect("SvtParity Ratchet 10-bit 4:4:4 lossless animation at M9 must succeed");

    // Raw monochrome animation helper also refuses Yuv444 configuration rather than ignoring it
    let mono_frame = MonochromeAnimationFrame {
        y: &data8,
        y_stride: w as usize,
        alpha: None,
        duration: 50,
    };
    assert!(matches!(
        enc444
            .encode_animation_mono(&[mono_frame], w, h, timing)
            .as_ref()
            .map_err(|e| e.error()),
        Err(EncodeError::UnsupportedConfig(_))
    ));
}
