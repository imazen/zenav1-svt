//! Interleaved DSP runtime-tier comparisons. Token mutation is untimed.
//! AArch64 scalar fallbacks may auto-vectorize; dispatch labels alone do not
//! establish whether a path contains vector instructions.

#[cfg(target_arch = "aarch64")]
#[path = "support/arm_pairwise_reference.rs"]
mod arm_pairwise_reference;

use svtav1_dsp::{
    cdef, copy, fwd_txfm, hadamard, hbd, inter_pred, intra_pred, inv_txfm, quant, quant_coding,
    restoration, sad, variance,
};
use zenbench::prelude::*;

#[cfg(target_arch = "aarch64")]
type TierToken = archmage::NeonToken;
#[cfg(target_arch = "x86_64")]
type TierToken = archmage::X64V3Token;

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const TIER_NAME: &str = if cfg!(target_arch = "aarch64") {
    "neon"
} else {
    "v3(avx2)"
};

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn set_simd(enabled: bool) -> bool {
    #[cfg(target_arch = "aarch64")]
    let _ = archmage::Arm64V2Token::dangerously_disable_token_process_wide(!enabled);
    TierToken::dangerously_disable_token_process_wide(!enabled).is_ok()
}
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn set_simd(_e: bool) -> bool {
    false
}

fn plane8(n: usize, seed: u32) -> Vec<u8> {
    let mut s = seed | 1;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 24) as u8
        })
        .collect()
}

fn bench_dsp(suite: &mut Suite) {
    assert!(
        set_simd(true) && set_simd(false),
        "runtime SIMD tier must be toggleable"
    );
    set_simd(true);
    eprintln!("[kernel_tiers] comparing {TIER_NAME} vs forced scalar");
    #[cfg(target_arch = "aarch64")]
    bench_arm_pairwise(suite);

    // 64-wide planes so every block size below has stride room.
    const STRIDE: usize = 128;
    let src: &'static [u8] = Box::leak(plane8(STRIDE * 128, 3).into_boxed_slice());
    let rf: &'static [u8] = Box::leak(plane8(STRIDE * 128, 7).into_boxed_slice());

    macro_rules! pair {
        ($name:expr, $call:expr) => {
            assert!(set_simd(false));
            let scalar = $call;
            assert!(set_simd(true));
            assert_eq!(scalar, $call, "{}", $name);
            suite.compare($name, |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        b.with_input(move || assert!(set_simd(simd)))
                            .run(move |_| $call)
                    });
                }
            });
        };
    }

    // C dedicates RTCD kernels to these four sizes; the port has one
    // width/height-parameterised entry point (`sad::sad` ->
    // `me_sad::block_sad`), so the four sizes are benched through it.
    pair!("sad_8x8", sad::sad(src, STRIDE, rf, STRIDE, 8, 8));
    pair!("sad_16x16", sad::sad(src, STRIDE, rf, STRIDE, 16, 16));
    pair!("sad_32x32", sad::sad(src, STRIDE, rf, STRIDE, 32, 32));
    pair!("sad_64x64", sad::sad(src, STRIDE, rf, STRIDE, 64, 64));
    pair!("satd_4x4", hadamard::satd_4x4(src, STRIDE, rf, STRIDE));
    pair!("satd_8x8", hadamard::satd_8x8(src, STRIDE, rf, STRIDE));
    pair!(
        "cdef_find_dir_8bit",
        cdef::cdef_find_dir_8bit(src, STRIDE, 0)
    );
    {
        // Same input offset the C-parity tests use.
        const CDEF_IOFF: usize = cdef::CDEF_BSTRIDE * cdef::CDEF_VBORDER + cdef::CDEF_HBORDER;
        // CDEF filter on the 8x8 shape that takes the vector path.
        let inb: &'static [u16] = Box::leak(
            (0..cdef::CDEF_INBUF_SIZE)
                .map(|i| ((i * 7919) % 1024) as u16)
                .collect::<Vec<u16>>()
                .into_boxed_slice(),
        );
        // CDEF filter on the 4-wide chroma shape. BLOCK_4X4 is what the
        // encoder hands the filter for 4:2:0 chroma, and on photo_cid 512² p6
        // it is 10,752 of the 26,816 calls — see
        // benchmarks/cdef_i16_kernel_2026-09-05.meta. A whole-frame A/B cannot
        // resolve a change to it (its frame share is well under the 0.4 % floor
        // a same-binary control reads on a laptop), so it needs its own case.
        suite.compare("cdef_filter_block_4x4", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; 16];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        cdef::cdef_filter_block(
                            &mut dst,
                            0,
                            4,
                            inb,
                            CDEF_IOFF,
                            12,
                            2,
                            1,
                            6,
                            6,
                            cdef::BLOCK_4X4,
                            0,
                            1,
                        );
                    })
                });
            }
        });
        suite.compare("cdef_filter_block_8x8", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; 64];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        cdef::cdef_filter_block(
                            &mut dst,
                            0,
                            8,
                            inb,
                            CDEF_IOFF,
                            12,
                            2,
                            1,
                            6,
                            6,
                            cdef::BLOCK_8X8,
                            0,
                            1,
                        );
                    })
                });
            }
        });
    }
    pair!("variance_16x16", variance::variance(src, STRIDE, 16, 16));
    pair!("variance_64x64", variance::variance(src, STRIDE, 64, 64));
    // 4x4 and 8x8 are BELOW the vector body's 16-lane step, so they measure
    // the scalar tail and the per-call overhead, not the kernel; they are here
    // because the transform sizes MD spends most of its calls on are small and
    // a kernel win at 16/64 that cost anything at 4/8 would be a net loss.
    pair!("sse_4x4", variance::sse(src, STRIDE, rf, STRIDE, 4, 4));
    pair!("sse_8x8", variance::sse(src, STRIDE, rf, STRIDE, 8, 8));
    pair!("sse_16x16", variance::sse(src, STRIDE, rf, STRIDE, 16, 16));
    pair!("sse_32x32", variance::sse(src, STRIDE, rf, STRIDE, 32, 32));
    pair!("sse_64x64", variance::sse(src, STRIDE, rf, STRIDE, 64, 64));

    // Intra prediction is THE hot path in an all-intra (AVIF) encoder.
    {
        let above: &'static [u8] = Box::leak(plane8(64, 11).into_boxed_slice());
        let left: &'static [u8] = Box::leak(plane8(64, 13).into_boxed_slice());
        for &(label, w, h) in &[("16x16", 16usize, 16usize), ("32x32", 32, 32)] {
            suite.compare(format!("paeth_{label}"), |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut dst = vec![0u8; STRIDE * h];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            intra_pred::predict_paeth(&mut dst, STRIDE, above, left, 128, w, h);
                        })
                    });
                }
            });
            suite.compare(format!("dc_{label}"), |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut dst = vec![0u8; STRIDE * h];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            intra_pred::predict_dc(&mut dst, STRIDE, above, left, w, h, true, true);
                        })
                    });
                }
            });
            suite.compare(format!("smooth_v_{label}"), |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut dst = vec![0u8; STRIDE * h];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            intra_pred::predict_smooth_v(&mut dst, STRIDE, above, left, 0, h, w);
                        })
                    });
                }
            });
            suite.compare(format!("smooth_h_{label}"), |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut dst = vec![0u8; STRIDE * h];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            intra_pred::predict_smooth_h(&mut dst, STRIDE, above, left, w, h);
                        })
                    });
                }
            });
        }
    }

    {
        // HBD (dst16) CDEF: same column kernel as the 8-bit arm, u16 output.
        let inb: &'static [u16] = Box::leak(
            (0..cdef::CDEF_INBUF_SIZE)
                .map(|i| ((i * 7919) % 4096) as u16)
                .collect::<Vec<u16>>()
                .into_boxed_slice(),
        );
        const IOFF2: usize = cdef::CDEF_BSTRIDE * cdef::CDEF_VBORDER + cdef::CDEF_HBORDER;
        suite.compare("cdef_filter_block_hbd_8x8", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u16; 64];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        hbd::cdef_filter_block_hbd(
                            &mut dst,
                            0,
                            8,
                            inb,
                            IOFF2,
                            12,
                            2,
                            1,
                            6,
                            6,
                            cdef::BLOCK_8X8,
                            0,
                            1,
                        );
                    })
                });
            }
        });
    }

    {
        // Raster quantizers: whole-block quantize over 1024 coeffs (32x32).
        let coeffs: &'static [i32] = Box::leak(
            (0..1024)
                .map(|i| ((i * 5779) % 4001) - 2000)
                .collect::<Vec<i32>>()
                .into_boxed_slice(),
        );
        for (name, is_fp) in [
            ("quantize_fp_raster_1024", true),
            ("quantize_b_raster_1024", false),
        ] {
            suite.compare(name, move |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut q = vec![0i32; 1024];
                        let mut dq = vec![0i32; 1024];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            if is_fp {
                                quant_coding::quantize_fp_raster(
                                    coeffs,
                                    &mut q,
                                    &mut dq,
                                    &[195, 349],
                                    &[125, 70],
                                    &[522, 933],
                                    1,
                                );
                            } else {
                                quant_coding::quantize_b_raster(
                                    coeffs,
                                    &mut q,
                                    &mut dq,
                                    &[326, 583],
                                    &[195, 349],
                                    &[-1255, -29571],
                                    &[128, 128],
                                    &[522, 933],
                                    1,
                                );
                            }
                        })
                    });
                }
            });
        }
    }

    {
        // Wiener compute_stats: M/H moments over a 64x64 restoration unit.
        const W: usize = 64;
        const B: usize = 4;
        const STR: usize = W + 2 * B;
        let dgd: &'static [u8] = Box::leak(
            (0..STR * (W + 2 * B))
                .map(|i| ((i * 7919) % 256) as u8)
                .collect::<Vec<u8>>()
                .into_boxed_slice(),
        );
        for win in [5usize, 7] {
            suite.compare(format!("wiener_compute_stats_win{win}_64x64"), move |g| {
                for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                    g.bench(arm, move |b| {
                        let mut mm = vec![0i64; win * win];
                        let mut hh = vec![0i64; win * win * win * win];
                        b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                            restoration::compute_stats(
                                win,
                                dgd,
                                B * STR + B,
                                STR,
                                dgd,
                                B * STR + B,
                                STR,
                                0,
                                W as i32,
                                0,
                                W as i32,
                                &mut mm,
                                &mut hh,
                            );
                        })
                    });
                }
            });
        }
    }

    {
        // Inter-pred / compositing kernels: 64x64 blocks, the common MC size.
        const N: usize = 64;
        let mask: &'static [u8] = Box::leak(
            (0..STRIDE * 128)
                .map(|i| ((i * 31) % 65) as u8)
                .collect::<Vec<u8>>()
                .into_boxed_slice(),
        );
        // 8-tap filters: the sub-pel ME refinement kernels.
        let filt: &'static [i16; 8] = Box::leak(Box::new([-2i16, 6, -14, 110, 34, -12, 4, 0]));
        suite.compare("block_average_64x64", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; STRIDE * N];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        copy::block_average(&mut dst, STRIDE, src, STRIDE, rf, STRIDE, N, N);
                    })
                });
            }
        });
        suite.compare("block_blend_64x64", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; STRIDE * N];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        copy::block_blend(
                            &mut dst, STRIDE, src, STRIDE, rf, STRIDE, mask, STRIDE, N, N,
                        );
                    })
                });
            }
        });
        suite.compare("convolve_horiz_64x64", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; STRIDE * N];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        inter_pred::convolve_horiz(src, STRIDE, &mut dst, STRIDE, filt, N, N);
                    })
                });
            }
        });
        suite.compare("convolve_2d_64x64", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; STRIDE * N];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        inter_pred::convolve_2d(src, STRIDE, &mut dst, STRIDE, filt, filt, N, N);
                    })
                });
            }
        });
        suite.compare("convolve_vert_64x64", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut dst = vec![0u8; STRIDE * N];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        inter_pred::convolve_vert(src, STRIDE, &mut dst, STRIDE, filt, N, N);
                    })
                });
            }
        });
    }

    {
        // Warped-motion prediction: the 8-bit affine kernel on a 32x32 window
        // interior to a 64x64 reference, so every 8x8 sub-block takes the
        // vector path. C binds `svt_av1_warp_affine` to neon/i8mm/sve on
        // aarch64; the port's dispatch was [v3, scalar] until the shared
        // magetypes body gained its neon tier.
        use svtav1_dsp::port_warp::{self, WarpConvolveParams};
        use svtav1_types::motion::WarpedMotionParams;
        const WR: usize = 64;
        const PW: usize = 32;
        let wreff: &'static [u8] = Box::leak(plane8(WR * WR, 29).into_boxed_slice());
        let prec = 1i32 << port_warp::WARPEDMODEL_PREC_BITS;
        let mat = [0i32, 0, prec + 4000, -3000, 2500, prec - 3500];
        let mut wm = WarpedMotionParams {
            wmmat: mat,
            ..Default::default()
        };
        assert!(port_warp::get_shear_params(&mut wm), "bench warp model");
        let shear = [wm.alpha, wm.beta, wm.gamma, wm.delta];
        let cp = WarpConvolveParams::simple(false, 8);
        let warp_call = move |pred: &mut [u8]| {
            port_warp::warp_affine(
                &mat, wreff, WR as i32, WR as i32, WR, pred, None, 8, 8, PW as i32, PW as i32, PW,
                0, 0, &cp, shear[0], shear[1], shear[2], shear[3],
            );
        };
        assert!(set_simd(false));
        let mut scalar_out = vec![0u8; PW * PW];
        warp_call(&mut scalar_out);
        assert!(set_simd(true));
        let mut simd_out = vec![0u8; PW * PW];
        warp_call(&mut simd_out);
        assert_eq!(scalar_out, simd_out, "warp_affine_32x32");
        suite.compare("warp_affine_32x32", |g| {
            for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                g.bench(arm, move |b| {
                    let mut pred = vec![0u8; PW * PW];
                    b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                        warp_call(&mut pred);
                        black_box(&pred);
                    })
                });
            }
        });
    }

    {
        // Transforms: the shared 8-lane kernels, now live on aarch64.
        let coef: &'static [i32] = Box::leak(
            (0..64 * 64)
                .map(|i| (((i * 2654435761u64 as usize) % 4001) as i32) - 2000)
                .collect::<Vec<i32>>()
                .into_boxed_slice(),
        );
        // The fwd cores take the i16 residual input; the inv cores take
        // TranLow coefficients.
        let coef16: &'static [i16] = Box::leak(
            coef.iter()
                .map(|&v| v as i16)
                .collect::<Vec<i16>>()
                .into_boxed_slice(),
        );
        macro_rules! txbench {
            ($label:expr, $n:expr, $f:path, $cin:expr) => {
                assert!(set_simd(false));
                let mut scalar = vec![0i32; $n * $n];
                $f($cin, &mut scalar, $n);
                assert!(set_simd(true));
                let mut native = vec![0i32; $n * $n];
                $f($cin, &mut native, $n);
                assert_eq!(scalar, native, "{}", $label);
                suite.compare($label, |g| {
                    for (arm, simd) in [(TIER_NAME, true), ("scalar", false)] {
                        g.bench(arm, move |b| {
                            let mut out = vec![0i32; $n * $n];
                            b.with_input(move || assert!(set_simd(simd))).run(move |_| {
                                $f($cin, &mut out, $n);
                                black_box(&out);
                            })
                        });
                    }
                });
            };
        }
        txbench!(
            "fwd_txfm2d_4x4_dct",
            4,
            fwd_txfm::fwd_txfm2d_4x4_dct_dct,
            coef16
        );
        txbench!(
            "fwd_txfm2d_8x8_dct",
            8,
            fwd_txfm::fwd_txfm2d_8x8_dct_dct,
            coef16
        );
        txbench!(
            "fwd_txfm2d_16x16_dct",
            16,
            fwd_txfm::fwd_txfm2d_16x16_dct_dct,
            coef16
        );
        txbench!(
            "fwd_txfm2d_32x32_dct",
            32,
            fwd_txfm::fwd_txfm2d_32x32_dct_dct,
            coef16
        );
        txbench!(
            "inv_txfm2d_8x8_dct",
            8,
            inv_txfm::inv_txfm2d_8x8_dct_dct,
            coef
        );
        txbench!(
            "inv_txfm2d_16x16_dct",
            16,
            inv_txfm::inv_txfm2d_16x16_dct_dct,
            coef
        );
        txbench!(
            "inv_txfm2d_32x32_dct",
            32,
            inv_txfm::inv_txfm2d_32x32_dct_dct,
            coef
        );
        txbench!(
            "fwd_txfm2d_64x64_dct",
            64,
            fwd_txfm::fwd_txfm2d_64x64_dct_dct,
            coef16
        );
        txbench!(
            "inv_txfm2d_64x64_dct",
            64,
            inv_txfm::inv_txfm2d_64x64_dct_dct,
            coef
        );
    }

    // Quantize: measured to decide whether a magic-reciprocal NEON port is
    // worth the risk. It divides by a loop-invariant `dequant` per
    // coefficient, and NEON has no integer divide.
    {
        let coeffs: &'static [i32] = Box::leak(
            (0..1024)
                .map(|i| ((i * 7919) % 8192) - 4096)
                .collect::<Vec<i32>>()
                .into_boxed_slice(),
        );
        for n in [64usize, 1024] {
            suite.compare(format!("quantize/{n}"), move |g| {
                g.bench("scalar_algorithm", move |b| {
                    let qp = quant::QuantParam {
                        dequant: [20, 24],
                        shift: 2,
                    };
                    let mut qc = vec![0i32; n];
                    let mut dqc = vec![0i32; n];
                    b.with_input(|| assert!(set_simd(true)))
                        .run(move |_| quant::quantize(&coeffs[..n], &qp, &mut qc, &mut dqc, n))
                });
            });
        }
    }

    set_simd(true);
}

// Same-binary comparison with the frozen pre-change ARM implementation.
#[cfg(target_arch = "aarch64")]
fn bench_arm_pairwise(suite: &mut Suite) {
    use archmage::{Arm64V2Token, NeonToken, SimdToken};
    use svtav1_dsp::me_sad;
    let token = NeonToken::summon().expect("ARM benchmark requires NEON");
    type Sse = fn(&[u8], usize, &[u8], usize, usize, usize) -> u64;
    for (w, h) in [
        (4, 4),
        (8, 8),
        (16, 16),
        (17, 9),
        (32, 32),
        (64, 64),
        (128, 128),
    ] {
        for padding in [0, 7] {
            let ss = w + padding;
            let rs = w + padding * 2;
            let src: &'static [u8] = Box::leak(plane8(ss * h, 3).into_boxed_slice());
            let rf: &'static [u8] = Box::leak(plane8(rs * h, 7).into_boxed_slice());
            let tag = format!("{w}x{h}_pad{padding}");
            assert!(set_simd(true));
            assert_eq!(
                arm_pairwise_reference::sse(src, ss, rf, rs, w, h),
                variance::sse(src, ss, rf, rs, w, h)
            );
            if w == 4 || w == 8 {
                // Validate odd heights, maximum differences and unequal strides
                // before measuring the register-only row-packing experiment.
                for height in [0, 1, 3, 5, 9, 33, 128, 70_000] {
                    let a = plane8(ss * height, 13);
                    let b = vec![255; rs * height];
                    assert_eq!(
                        arm_pairwise_reference::sse_rowpack(&a, ss, &b, rs, w, height),
                        arm_pairwise_reference::sse(&a, ss, &b, rs, w, height)
                    );
                }
                suite.compare(format!("arm_rowpack_sse_{tag}"), |g| {
                    for (name, f) in [
                        ("hand_neon", arm_pairwise_reference::sse as Sse),
                        ("rowpack", arm_pairwise_reference::sse_rowpack as Sse),
                    ] {
                        g.bench(name, move |b| {
                            b.with_input(|| assert!(set_simd(true)))
                                .run(|_| f(src, ss, rf, rs, w, h))
                        });
                    }
                });
            }
            suite.compare(format!("arm_pairwise_sse_{tag}"), |g| {
                for (name, f) in [
                    ("hand_neon", arm_pairwise_reference::sse as Sse),
                    ("magetypes", variance::sse as Sse),
                ] {
                    g.bench(name, move |b| {
                        b.with_input(|| assert!(set_simd(true)))
                            .run(|_| f(src, ss, rf, rs, w, h))
                    });
                }
            });
            // Exercise the NEON pairwise arm inside `me_sad::block_sad` rather than `arm_v2` dotprod.
            assert!(set_simd(true));
            let _ = Arm64V2Token::dangerously_disable_token_process_wide(true);
            assert!(
                Arm64V2Token::summon().is_none() && NeonToken::summon().is_some(),
                "arm_pairwise_sad setup requires NEON without dotprod"
            );
            assert_eq!(
                arm_pairwise_reference::block_sad_neon(token, src, ss, rf, rs, w, h),
                me_sad::block_sad(src, ss, rf, rs, w, h)
            );
            suite.compare(format!("arm_pairwise_sad_{tag}"), |g| {
                g.bench("hand_neon", move |b| {
                    b.with_input(|| ()).run(|_| {
                        arm_pairwise_reference::block_sad_neon(token, src, ss, rf, rs, w, h)
                    })
                });
                g.bench("magetypes", move |b| {
                    b.with_input(|| {
                        assert!(set_simd(true));
                        let _ = Arm64V2Token::dangerously_disable_token_process_wide(true);
                        assert!(
                            Arm64V2Token::summon().is_none() && NeonToken::summon().is_some(),
                            "arm_pairwise_sad must run NEON pairwise, not dotprod"
                        );
                    })
                    .run(|_| me_sad::block_sad(src, ss, rf, rs, w, h))
                });
            });
            assert!(set_simd(true));
            assert_eq!(
                arm_pairwise_reference::block_sum_sse_neon(token, src, ss, rf, rs, w, h),
                me_sad::block_sum_sse(src, ss, rf, rs, w, h)
            );
            suite.compare(format!("arm_pairwise_sum_sse_{tag}"), |g| {
                g.bench("hand_neon", move |b| {
                    b.with_input(|| ()).run(|_| {
                        arm_pairwise_reference::block_sum_sse_neon(token, src, ss, rf, rs, w, h)
                    })
                });
                g.bench("magetypes", move |b| {
                    b.with_input(|| assert!(set_simd(true)))
                        .run(|_| me_sad::block_sum_sse(src, ss, rf, rs, w, h))
                });
            });
        }
    }
}

zenbench::main!(bench_dsp);
