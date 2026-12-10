//! Differential parity tests: svtav1-entropy vs the C reference implementation.
//!
//! Every test drives the Rust port and the actual C SVT-AV1 code (linked via
//! `svtav1-cref`) on identical inputs and asserts bit-for-bit identical
//! results — both the emitted bytes and the adapted CDF state.

use svtav1_cref as cref;
use svtav1_encoder::entropy::cdf::update_cdf;
use svtav1_encoder::entropy::range_coder::OdEcEnc;

/// Deterministic xorshift64* PRNG — no external deps, reproducible failures.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    /// Uniform in `[0, n)`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Generate a random valid CDF in C layout for `nsymbs` symbols:
/// strictly decreasing ICDF values, structural 0 at `[nsymbs-1]`, and a
/// random adaptation counter (0..=32) at `[nsymbs]`.
///
/// With probability ~1/4 the distribution is made extremely skewed so that
/// long runs of the dominant symbol exercise carry propagation.
fn random_cdf(rng: &mut Rng, nsymbs: usize) -> Vec<u16> {
    let mut cdf = vec![0u16; nsymbs + 1];
    let skewed = rng.below(4) == 0;
    loop {
        // Draw nsymbs-1 distinct cut points in (0, 32768), descending.
        let mut cuts: Vec<u16> = (0..nsymbs - 1)
            .map(|_| {
                if skewed {
                    // Cluster mass at one end: values near 1 or near 32767.
                    if rng.below(2) == 0 {
                        1 + rng.below(64) as u16
                    } else {
                        32767 - rng.below(64) as u16
                    }
                } else {
                    1 + rng.below(32766) as u16
                }
            })
            .collect();
        cuts.sort_unstable_by(|a, b| b.cmp(a));
        cuts.dedup();
        if cuts.len() == nsymbs - 1 {
            cdf[..nsymbs - 1].copy_from_slice(&cuts);
            break;
        }
    }
    cdf[nsymbs - 1] = 0; // structural zero
    cdf[nsymbs] = rng.below(33) as u16; // adaptation counter
    cdf
}

/// Serializes every test that calls `cref::fc_init`.
///
/// `fc_init(q)` initializes a PROCESS-GLOBAL C frame context and the
/// `fc_table` readers pull straight out of it, so two tests initializing at
/// different qindexes concurrently read each other's state — or a half-written
/// buffer. Symptom when it bites: the C side comes back mostly ZEROS (a
/// partially-filled table) rather than merely different values.
///
/// This was invisible on arm64 until the SSE2-extern gating in this commit made
/// the binary link there at all; it reproduces deterministically at default
/// test parallelism and passes under `--test-threads=1`, which is the
/// signature. Related but distinct from the archmage token race documented in
/// the crate CLAUDE.md — that one is about dispatch tiers, this one is about
/// shared C state.
fn fc_guard() -> std::sync::MutexGuard<'static, ()> {
    static FC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    FC_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn update_cdf_matches_c() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for nsymbs in 2..=16usize {
        for trial in 0..2000 {
            let start = random_cdf(&mut rng, nsymbs);
            let val = rng.below(nsymbs as u64) as usize;

            let mut rust = start.clone();
            update_cdf(&mut rust, val, nsymbs);

            let mut c = start.clone();
            cref::update_cdf(&mut c, val, nsymbs);

            assert_eq!(
                rust, c,
                "update_cdf diverged: nsymbs={nsymbs} val={val} trial={trial} start={start:?}"
            );
        }
    }
}

#[test]
fn ec_static_stream_matches_c() {
    let mut rng = Rng(0xA5A5_5A5A_1234_5678);
    for trial in 0..200 {
        let len = 1 + rng.below(768) as usize;
        let mut rust = OdEcEnc::new(64);
        let mut c = cref::RefEcEnc::new(64);

        for step in 0..len {
            if rng.below(4) == 0 {
                // Boolean path.
                let f = 1 + rng.below(32766) as u32;
                let val = rng.below(2) == 1;
                rust.encode_bool_q15(val, f);
                c.encode_bool_q15(val, f);
            } else {
                let nsymbs = 2 + rng.below(15) as usize;
                let cdf = random_cdf(&mut rng, nsymbs);
                let s = rng.below(nsymbs as u64) as usize;
                rust.encode_cdf_q15(s, &cdf, nsymbs);
                c.encode_cdf_q15(s, &cdf, nsymbs);
            }
            if step % 97 == 0 {
                assert_eq!(
                    rust.tell(),
                    c.tell() as i32,
                    "tell() diverged at trial={trial} step={step}"
                );
            }
        }

        let c_bytes = c.done();
        let rust_bytes = rust.done().to_vec();
        assert_eq!(
            rust_bytes, c_bytes,
            "static stream bytes diverged at trial={trial} len={len}"
        );
    }
}

#[test]
fn ec_adaptive_stream_matches_c() {
    // The real write path: symbols encoded through adapting CDF contexts.
    // Both sides maintain their own copies; final bytes AND final CDF states
    // must be identical.
    let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
    for trial in 0..100 {
        // A pool of adapting contexts of varying alphabet sizes.
        let nctx = 1 + rng.below(6) as usize;
        let mut ctxs: Vec<(usize, Vec<u16>)> = (0..nctx)
            .map(|_| {
                let nsymbs = 2 + rng.below(15) as usize;
                let mut cdf = random_cdf(&mut rng, nsymbs);
                cdf[nsymbs] = 0; // counters start at 0 like fresh contexts
                (nsymbs, cdf)
            })
            .collect();
        let mut c_ctxs = ctxs.clone();

        let mut rust = OdEcEnc::new(0); // also exercises zero-capacity growth
        let mut c = cref::RefEcEnc::new(0);

        let len = 1 + rng.below(2048) as usize;
        for _ in 0..len {
            let k = rng.below(nctx as u64) as usize;
            let (nsymbs, ref mut cdf) = ctxs[k];
            let s = rng.below(nsymbs as u64) as usize;
            // The real write path: encode then adapt (aom_write_symbol).
            rust.encode_cdf_q15(s, cdf, nsymbs);
            update_cdf(cdf, s, nsymbs);
            let (c_nsymbs, ref mut c_cdf) = c_ctxs[k];
            debug_assert_eq!(nsymbs, c_nsymbs);
            c.write_symbol(s, c_cdf, c_nsymbs);
        }

        let c_bytes = c.done();
        let rust_bytes = rust.done().to_vec();
        assert_eq!(
            rust_bytes, c_bytes,
            "adaptive stream bytes diverged at trial={trial}"
        );
        for (k, (r, c)) in ctxs.iter().zip(c_ctxs.iter()).enumerate() {
            assert_eq!(r.1, c.1, "context {k} CDF state diverged at trial={trial}");
        }
    }
}

#[test]
fn ec_carry_torture_matches_c() {
    // Deliberate carry chains: a dominant symbol keeps `low` near the top of
    // the interval, producing 0xFF runs; an occasional improbable symbol then
    // triggers backward carry propagation through those runs.
    for (seed, dominant_first) in [(1u64, true), (2, false), (3, true), (4, false)] {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        // Extreme 2-symbol CDFs in C layout.
        // icdf[0]=1     -> P(sym0) ~ 1        (dominant first symbol)
        // icdf[0]=32767 -> P(sym0) ~ 1/32768  (dominant second symbol)
        let cdf: [u16; 3] = if dominant_first {
            [1, 0, 0]
        } else {
            [32767, 0, 0]
        };
        let dominant = usize::from(!dominant_first);

        let mut rust = OdEcEnc::new(16);
        let mut c = cref::RefEcEnc::new(16);
        for _ in 0..4096 {
            let s = if rng.below(97) == 0 {
                1 - dominant
            } else {
                dominant
            };
            rust.encode_cdf_q15(s, &cdf, 2);
            c.encode_cdf_q15(s, &cdf, 2);
        }
        let c_bytes = c.done();
        let rust_bytes = rust.done().to_vec();
        assert_eq!(rust_bytes, c_bytes, "carry torture diverged (seed={seed})");
    }
}

#[test]
fn ec_empty_and_tiny_streams_match_c() {
    // Zero symbols.
    let mut rust = OdEcEnc::new(8);
    let mut c = cref::RefEcEnc::new(8);
    let c_bytes = c.done();
    assert_eq!(rust.done().to_vec(), c_bytes, "empty stream diverged");

    // One symbol, every alphabet size, every symbol index.
    for nsymbs in 2..=16usize {
        let mut rng = Rng(nsymbs as u64 * 7919 + 1);
        for s in 0..nsymbs {
            let cdf = random_cdf(&mut rng, nsymbs);
            let mut rust = OdEcEnc::new(8);
            let mut c = cref::RefEcEnc::new(8);
            rust.encode_cdf_q15(s, &cdf, nsymbs);
            c.encode_cdf_q15(s, &cdf, nsymbs);
            let c_bytes = c.done();
            assert_eq!(
                rust.done().to_vec(),
                c_bytes,
                "single-symbol stream diverged: nsymbs={nsymbs} s={s}"
            );
        }
    }
}

/// The committed default CDF tables must exactly match a fresh extraction
/// from the linked C library (guards against upstream bumps and manual
/// edits of the generated file).
#[test]
fn c_default_cdf_tables_match() {
    let _fc = fc_guard();
    use svtav1_encoder::entropy::default_cdfs as d;

    // Q-dependent coefficient tables: bucket k extracted at its
    // representative qindex.
    let q_reps = [10, 40, 100, 160];
    for (k, &q) in q_reps.iter().enumerate() {
        cref::fc_init(q);
        macro_rules! check_q {
            ($table:expr, $c:expr, $name:literal) => {{
                let rust_flat: Vec<u16> = $table.iter().flatten().flatten().copied().collect();
                assert_eq!(rust_flat, $c, concat!($name, " bucket mismatch"));
            }};
        }
        check_q!(
            d::TXB_SKIP_CDF[k],
            cref::fc_table(cref::FcTable::TxbSkip),
            "TXB_SKIP_CDF"
        );
        check_q!(
            d::DC_SIGN_CDF[k],
            cref::fc_table(cref::FcTable::DcSign),
            "DC_SIGN_CDF"
        );
        check_q!(
            d::EOB_FLAG_CDF16[k],
            cref::fc_table(cref::FcTable::EobFlag16),
            "EOB_FLAG_CDF16"
        );
        check_q!(
            d::EOB_FLAG_CDF1024[k],
            cref::fc_table(cref::FcTable::EobFlag1024),
            "EOB_FLAG_CDF1024"
        );
        let base: Vec<u16> = d::COEFF_BASE_CDF[k]
            .iter()
            .flatten()
            .flatten()
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            base,
            cref::fc_table(cref::FcTable::CoeffBase),
            "COEFF_BASE_CDF bucket {q}"
        );
        let br: Vec<u16> = d::COEFF_BR_CDF[k]
            .iter()
            .flatten()
            .flatten()
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            br,
            cref::fc_table(cref::FcTable::CoeffBr),
            "COEFF_BR_CDF bucket {q}"
        );
        let beob: Vec<u16> = d::COEFF_BASE_EOB_CDF[k]
            .iter()
            .flatten()
            .flatten()
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            beob,
            cref::fc_table(cref::FcTable::CoeffBaseEob),
            "COEFF_BASE_EOB_CDF bucket {q}"
        );
        let eex: Vec<u16> = d::EOB_EXTRA_CDF[k]
            .iter()
            .flatten()
            .flatten()
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            eex,
            cref::fc_table(cref::FcTable::EobExtra),
            "EOB_EXTRA_CDF bucket {q}"
        );
    }

    // Mode tables (q-independent).
    cref::fc_init(60);
    let part: Vec<u16> = d::PARTITION_CDF.iter().flatten().copied().collect();
    assert_eq!(
        part,
        cref::fc_table(cref::FcTable::Partition),
        "PARTITION_CDF"
    );
    let skip: Vec<u16> = d::SKIP_CDF.iter().flatten().copied().collect();
    assert_eq!(skip, cref::fc_table(cref::FcTable::Skip), "SKIP_CDF");
    let kf: Vec<u16> = d::KF_Y_CDF.iter().flatten().flatten().copied().collect();
    assert_eq!(kf, cref::fc_table(cref::FcTable::KfY), "KF_Y_CDF");
    let ad: Vec<u16> = d::ANGLE_DELTA_CDF.iter().flatten().copied().collect();
    assert_eq!(
        ad,
        cref::fc_table(cref::FcTable::AngleDelta),
        "ANGLE_DELTA_CDF"
    );
    let iet: Vec<u16> = d::INTRA_EXT_TX_CDF
        .iter()
        .flatten()
        .flatten()
        .flatten()
        .copied()
        .collect();
    assert_eq!(
        iet,
        cref::fc_table(cref::FcTable::IntraExtTx),
        "INTRA_EXT_TX_CDF"
    );
    let uv: Vec<u16> = d::UV_MODE_CDF.iter().flatten().flatten().copied().collect();
    assert_eq!(uv, cref::fc_table(cref::FcTable::UvMode), "UV_MODE_CDF");
    let ts: Vec<u16> = d::TX_SIZE_CDF.iter().flatten().flatten().copied().collect();
    assert_eq!(ts, cref::fc_table(cref::FcTable::TxSize), "TX_SIZE_CDF");
    assert_eq!(
        d::FILTER_INTRA_MODE_CDF.to_vec(),
        cref::fc_table(cref::FcTable::FilterIntraMode)
    );
    assert_eq!(
        d::DELTA_Q_CDF.to_vec(),
        cref::fc_table(cref::FcTable::DeltaQ)
    );
    assert_eq!(
        d::INTRABC_CDF.to_vec(),
        cref::fc_table(cref::FcTable::IntraBc)
    );
    let fi: Vec<u16> = d::FILTER_INTRA_CDF.iter().flatten().copied().collect();
    assert_eq!(
        fi,
        cref::fc_table(cref::FcTable::FilterIntra),
        "FILTER_INTRA_CDF"
    );
    let ym: Vec<u16> = d::Y_MODE_CDF.iter().flatten().copied().collect();
    assert_eq!(ym, cref::fc_table(cref::FcTable::YMode), "Y_MODE_CDF");
    // IBC chunk 7: the two inter-classified-block tables (IntraBC-only
    // consumers here) — inter tx-type rows + the var-tx split rows.
    let inter_et: Vec<u16> = d::INTER_EXT_TX_CDF
        .iter()
        .flatten()
        .flatten()
        .copied()
        .collect();
    assert_eq!(
        inter_et,
        cref::fc_table(cref::FcTable::InterExtTx),
        "INTER_EXT_TX_CDF"
    );
    let txp: Vec<u16> = d::TXFM_PARTITION_CDF.iter().flatten().copied().collect();
    assert_eq!(
        txp,
        cref::fc_table(cref::FcTable::TxfmPartition),
        "TXFM_PARTITION_CDF"
    );
}

/// IBC chunk 0: `FrameContext::new_default()` must carry the C defaults for
/// the two IntraBC entropy states (`intrabc_cdf` + `ndvc`), field-for-field
/// against the C FRAME_CONTEXT after `svt_aom_init_mode_probs` — locking the
/// FrameContext WIRING, not just the raw generated tables (covered above /
/// in c_parity_mv.rs). Flat order == C struct layout order (all-u16 structs,
/// no padding — same serialization the Nmvc drift test uses).
#[test]
fn frame_context_intrabc_defaults_match_c() {
    let _fc = fc_guard();
    use svtav1_encoder::entropy::context::FrameContext;
    cref::fc_init(60);
    let fc = FrameContext::new_default();
    assert_eq!(
        fc.intrabc_cdf.to_vec(),
        cref::fc_table(cref::FcTable::IntraBc),
        "FrameContext.intrabc_cdf"
    );
    let mut ndvc_flat: Vec<u16> = Vec::new();
    ndvc_flat.extend_from_slice(&fc.ndvc.joints_cdf);
    for comp in &fc.ndvc.comps {
        ndvc_flat.extend_from_slice(&comp.classes_cdf);
        for fp in &comp.class0_fp_cdf {
            ndvc_flat.extend_from_slice(fp);
        }
        ndvc_flat.extend_from_slice(&comp.fp_cdf);
        ndvc_flat.extend_from_slice(&comp.sign_cdf);
        ndvc_flat.extend_from_slice(&comp.class0_hp_cdf);
        ndvc_flat.extend_from_slice(&comp.hp_cdf);
        ndvc_flat.extend_from_slice(&comp.class0_cdf);
        for b in &comp.bits_cdf {
            ndvc_flat.extend_from_slice(b);
        }
    }
    // Direct extraction of C's fc.ndvc (not just its nmvc twin).
    assert_eq!(
        ndvc_flat,
        cref::fc_table(cref::FcTable::Ndvc),
        "FrameContext.ndvc"
    );
    // ...and C indeed seeds ndvc == nmvc from default_nmv_context
    // (cabac_context_model.c:795) — assert the C-side twin-ness too, so a
    // future C version divergence here would be caught.
    assert_eq!(
        cref::fc_table(cref::FcTable::Ndvc),
        cref::fc_table(cref::FcTable::Nmvc),
        "C ndvc default != C nmvc default"
    );
}

// ---- coeff_c helper parity ----

#[test]
fn coeff_c_dims_and_scans_match_c() {
    use svtav1_encoder::entropy::{coeff_c, scan_tables};
    for ts in 0..19usize {
        assert_eq!(coeff_c::txb_bwl(ts), cref::txb_bwl(ts), "bwl ts={ts}");
        assert_eq!(coeff_c::txb_wide(ts), cref::txb_wide(ts), "wide ts={ts}");
        assert_eq!(coeff_c::txb_high(ts), cref::txb_high(ts), "high ts={ts}");
        assert_eq!(
            coeff_c::txsize_entropy_ctx(ts),
            cref::txsize_entropy_ctx(ts),
            "txs_ctx ts={ts}"
        );
        for class in 0..3usize {
            let c_scan: Vec<u16> = cref::scan(ts, class).iter().map(|&v| v as u16).collect();
            assert_eq!(
                scan_tables::scan(ts, class),
                &c_scan[..],
                "scan ts={ts} class={class}"
            );
        }
        // 2D nz-map context offsets: our generator formula vs the C table.
        let n = cref::scan_len(ts);
        for idx in 0..n {
            assert_eq!(
                coeff_c::nz_map_ctx_offset_2d(ts, idx) as i32,
                cref::nz_map_ctx_offset(ts, idx),
                "nz_map_ctx_offset ts={ts} idx={idx}"
            );
        }
    }
    for t in 0..16usize {
        assert_eq!(
            scan_tables::TX_TYPE_TO_SCAN_INDEX[t] as usize,
            cref::tx_type_to_scan_index(t),
            "scan index tx_type={t}"
        );
    }
}

#[test]
fn coeff_c_eob_pos_token_matches_c() {
    use svtav1_encoder::entropy::coeff_c;
    for eob in 1..=1024i32 {
        let (t, extra) = coeff_c::eob_pos_token(eob);
        let (ct, cextra) = cref::get_eob_pos_token(eob);
        assert_eq!((t as i32, extra), (ct, cextra), "eob={eob}");
    }
}

#[test]
fn coeff_c_levels_and_contexts_match_c() {
    use svtav1_encoder::entropy::coeff_c;
    let mut rng = Rng(0xC0FFEE_D00D_1234);
    // All square/rect sizes after adjustment; classes 2D/H/V via tx types.
    for ts in 0..19usize {
        let width = coeff_c::txb_wide(ts);
        let height = coeff_c::txb_high(ts);
        let n = width * height;
        for &tx_type in &[0usize, 10, 11] {
            // DCT_DCT (2D), V_DCT (VERT), H_DCT (HORIZ)
            let tx_class = coeff_c::TX_TYPE_TO_CLASS[tx_type];
            for _trial in 0..8 {
                // Sparse random coefficients.
                let mut coeffs = vec![0i32; n];
                let nnz = 1 + rng.below((n as u64 / 4).max(1)) as usize;
                for _ in 0..nnz {
                    let p = rng.below(n as u64) as usize;
                    let mag = 1 + rng.below(300) as i32;
                    coeffs[p] = if rng.below(2) == 0 { mag } else { -mag };
                }

                // Level map parity. `txb_init_levels` returns the
                // bottom-anchored body slice (index 0 = the (0,0) level) —
                // the same `levels` pointer C's `set_levels` hands its
                // readers, so the C side just gets a zeroed buffer slice.
                let mut rust_buf = vec![0u8; coeff_c::LEVELS_SCRATCH_LEN];
                let levels = coeff_c::txb_init_levels(&coeffs, width, height, &mut rust_buf);
                let stride = width + coeff_c::TX_PAD_HOR;
                let written = stride * height;
                let mut c_buf = vec![0u8; coeff_c::TX_PAD_2D];
                cref::txb_init_levels(&coeffs, width, height, &mut c_buf[..]);
                assert_eq!(&levels[..written], &c_buf[..written], "levels ts={ts}");

                // Scan + eob from the level map.
                let scan = svtav1_encoder::entropy::scan_tables::scan(
                    ts,
                    svtav1_encoder::entropy::scan_tables::TX_TYPE_TO_SCAN_INDEX[tx_type] as usize,
                );
                let mut eob = 0usize;
                for (i, &pos) in scan.iter().enumerate() {
                    if coeffs[pos as usize] != 0 {
                        eob = i + 1;
                    }
                }
                if eob == 0 {
                    continue;
                }

                // nz-map contexts parity.
                let mut rust_ctx = [0i8; 32 * 32];
                coeff_c::get_nz_map_contexts(levels, scan, eob, ts, tx_class, &mut rust_ctx);
                let c_scan: Vec<i16> = scan.iter().map(|&v| v as i16).collect();
                let mut c_ctx = [0i8; 32 * 32];
                cref::get_nz_map_contexts(
                    &c_buf[..],
                    &c_scan,
                    eob as u16,
                    ts,
                    tx_class,
                    &mut c_ctx,
                );
                // Compared at the scan positions — the bytes `_c` defines and
                // the only ones any caller reads. Non-scan positions are
                // tier-dependent (raster values on the x86 arm, untouched on
                // scalar), exactly C's own `_c` vs `_sse2` RTCD difference;
                // `nz_map_contexts_simd_matches_c` pins every raster position
                // via dense-eob trials.
                for &pos in scan[..eob].iter() {
                    let p = pos as usize;
                    assert_eq!(
                        rust_ctx[p], c_ctx[p],
                        "nz ctx ts={ts} type={tx_type} pos={p}"
                    );
                }

                // br context parity at every nonzero position.
                let bwl = coeff_c::txb_bwl(ts);
                for &pos in scan[..eob].iter() {
                    let r = coeff_c::br_ctx(levels, pos as usize, bwl, tx_class);
                    let c = cref::get_br_ctx(&c_buf[..], pos as usize, bwl, tx_class);
                    assert_eq!(r as i32, c, "br_ctx ts={ts} pos={pos}");
                }
            }
        }
    }
}

/// Locks the bottom-anchored layout of [`coeff_c::txb_init_levels`]: the fused
/// fill writes exactly the `height * (width + 4)` body — every reader's
/// downward/rightward taps then land either in bytes this call wrote or in the
/// permanently-zero `[LEVELS_TAIL, len)` tail, so NO per-call memset is needed.
/// Two hazards this pins:
///   1. The fill must not write past the body — a stray store into the tail
///      would corrupt the permanent zero pad later calls rely on (asserted by
///      poisoning the tail before `txb_init_levels` and checking it survives).
///   2. No reader may touch bytes above the anchored base or stale bytes a
///      previous call left inside the body — checked by running a MIXED
///      sequence of shapes through ONE scratch buffer (each trial inherits the
///      leftovers of every previous shape) and comparing
///      `get_nz_map_contexts`/`br_ctx` against the real-C reference built on a
///      correctly-zeroed buffer.
///
/// x86_64 ONLY: compares against `cref::get_nz_map_contexts_sse2`, an SSE2
/// kernel with no counterpart on other architectures. Gated at COMPILE time
/// (not skipped at runtime) so the rest of this suite links and runs on arm64 —
/// it previously did not link there at all, so every test in this file was
/// silently absent on that architecture.
#[cfg(target_arch = "x86_64")]
#[test]
fn coeff_c_txb_init_levels_partial_zero_no_stale_reads() {
    use svtav1_encoder::entropy::coeff_c;
    // PIN THE DISPATCH TIER. The whole-buffer raster assert below compares the
    // port's RASTER arm against C's `_sse2` raster fill, which is only a valid
    // oracle while the v3 token is live: the scalar arm
    // (`nz_map_contexts_scan_order`) faithfully reproduces C's `_c` and writes
    // ONLY `scan[0..eob]`, leaving every other raster position at its initial
    // value — so comparing it against a raster fill is meaningless.
    //
    // archmage's token disabling is PROCESS-WIDE
    // (`dangerously_disable_token_process_wide`), and its
    // `TOKEN_PERMUTATION_MUTEX` only serialises other permutation callers. The
    // sibling `txb_init_levels_simd_matches_c` /
    // `nz_map_contexts_simd_matches_c` tests call
    // `for_each_token_permutation`, so at default test parallelism THIS test
    // could observe the tier they flipped off — the failure signature being a
    // 0 (never written) at a non-scan raster position, and a different cell
    // each run. Taking the same lock pins a stable tier for the duration.
    // Nothing is relaxed: every assert keeps full strength.
    //
    // STANDING RULE for this workspace: a test that asserts TIER-DEPENDENT
    // output must hold `archmage::testing::lock_token_testing()`.
    let _tier_lock = archmage::testing::lock_token_testing();
    let mut rng = Rng(0x5EED_1EAF_9911_ABCD);
    // ONE scratch for the whole sweep: every call inherits the previous
    // shapes' leftovers, which is exactly the contamination the bottom anchor
    // must be immune to. The tail is zeroed once — the production invariant.
    let mut rust_buf = vec![0u8; coeff_c::LEVELS_SCRATCH_LEN];
    for ts in 0..19usize {
        let width = coeff_c::txb_wide(ts);
        let height = coeff_c::txb_high(ts);
        let n = width * height;
        let stride = width + coeff_c::TX_PAD_HOR;
        for &tx_type in &[0usize, 10, 11] {
            let tx_class = coeff_c::TX_TYPE_TO_CLASS[tx_type];
            for _trial in 0..8 {
                let mut coeffs = vec![0i32; n];
                let nnz = 1 + rng.below((n as u64 / 4).max(1)) as usize;
                for _ in 0..nnz {
                    let p = rng.below(n as u64) as usize;
                    let mag = 1 + rng.below(300) as i32;
                    coeffs[p] = if rng.below(2) == 0 { mag } else { -mag };
                }

                // Sentinel-poison the body arena AND the tail: the fill must
                // overwrite every body byte readers can reach and NEVER touch
                // the tail (a stray store there — even a zero — is a bug).
                rust_buf[..coeff_c::LEVELS_TAIL].fill(0xFF);
                rust_buf[coeff_c::LEVELS_TAIL..].fill(0x77);
                {
                    let levels = coeff_c::txb_init_levels(&coeffs, width, height, &mut rust_buf);
                    assert!(
                        levels[height * stride..].iter().all(|&b| b == 0x77),
                        "fill wrote into the permanent tail: ts={ts} w={width} h={height}"
                    );
                }
                // Production invariant: the tail is the scratch's permanent
                // zero pad — restore it before the readers run.
                rust_buf[coeff_c::LEVELS_TAIL..].fill(0);
                let levels = &rust_buf[coeff_c::levels_base(width, height)..];
                // Real-C reference from a correctly-zeroed buffer.
                let mut c_buf = vec![0u8; coeff_c::TX_PAD_2D];
                cref::txb_init_levels(&coeffs, width, height, &mut c_buf[..]);

                let scan = svtav1_encoder::entropy::scan_tables::scan(
                    ts,
                    svtav1_encoder::entropy::scan_tables::TX_TYPE_TO_SCAN_INDEX[tx_type] as usize,
                );
                let mut eob = 0usize;
                for (i, &pos) in scan.iter().enumerate() {
                    if coeffs[pos as usize] != 0 {
                        eob = i + 1;
                    }
                }
                if eob == 0 {
                    continue;
                }

                let mut rust_ctx = [0i8; 32 * 32];
                coeff_c::get_nz_map_contexts(levels, scan, eob, ts, tx_class, &mut rust_ctx);
                let c_scan: Vec<i16> = scan.iter().map(|&v| v as i16).collect();
                let mut c_ctx = [0i8; 32 * 32];
                cref::get_nz_map_contexts(
                    &c_buf[..],
                    &c_scan,
                    eob as u16,
                    ts,
                    tx_class,
                    &mut c_ctx,
                );
                // Scan positions: identical to `_c` regardless of dispatch
                // tier (the bytes every caller reads).
                for &pos in scan[..eob].iter() {
                    let p = pos as usize;
                    assert_eq!(
                        rust_ctx[p], c_ctx[p],
                        "nz ctx (dirty scratch) ts={ts} type={tx_type} pos={p}"
                    );
                }
                // On an AVX2 host the dispatch takes the raster arm, which
                // computes ALL `n` positions from the dirty buffer — assert the
                // WHOLE buffer against the real-C `_sse2` raster kernel (run on
                // the correctly-zeroed buffer): any read past `used` would
                // surface 0xFF (clamps to 3, inflating the count) at some
                // raster position and diverge. This extends the stale-read
                // police from the scan positions to every raster coordinate.
                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("avx2") && eob >= 2 {
                    let mut sse2_ctx = [0i8; 32 * 32];
                    cref::get_nz_map_contexts_sse2(
                        &c_buf[..],
                        &c_scan,
                        eob as u16,
                        ts,
                        tx_class,
                        &mut sse2_ctx,
                    );
                    assert_eq!(
                        &rust_ctx[..n],
                        &sse2_ctx[..n],
                        "raster nz ctx (dirty scratch) != _sse2 ts={ts} type={tx_type}"
                    );
                }

                let bwl = coeff_c::txb_bwl(ts);
                for &pos in scan[..eob].iter() {
                    let r = coeff_c::br_ctx(levels, pos as usize, bwl, tx_class);
                    let c = cref::get_br_ctx(&c_buf[..], pos as usize, bwl, tx_class);
                    assert_eq!(r as i32, c, "br_ctx (dirty scratch) ts={ts} pos={pos}");
                }
            }
        }
    }
}

/// Coefficient patterns that stress the `abs` / 127-clamp / i32→u8 narrow of
/// `txb_init_levels`. `i32::MIN` is deliberately excluded: C's `abs(INT_MIN)`
/// is undefined behavior, so it is not a valid oracle input (it is also never a
/// real quantized coefficient). `-i32::MAX` (= `i32::MIN + 1`) IS well-defined
/// and included as the negative extreme.
fn txb_gen_coeffs(pat: usize, n: usize, rng: &mut Rng) -> Vec<i32> {
    match pat {
        0 => vec![0i32; n],
        1 => vec![127i32; n], // exactly INT8_MAX
        2 => vec![128i32; n], // first clamped value
        3 => vec![-127i32; n],
        4 => vec![-128i32; n],
        5 => vec![i32::MAX; n],                  // positive extreme
        6 => vec![-i32::MAX; n],                 // negative extreme (i32::MIN + 1; C-abs safe)
        7 => (0..n).map(|c| c as i32).collect(), // ramp crossing 127
        8 => (0..n).map(|c| -(c as i32)).collect(),
        9 => (0..n)
            .map(|c| {
                let m = 125 + (c % 6) as i32; // straddles 127 per lane position
                if c % 2 == 0 { m } else { -m }
            })
            .collect(),
        _ => (0..n)
            .map(|_| {
                let mag = match rng.below(8) {
                    0 => rng.below(1 << 24) as i32, // large magnitude
                    1 => 125 + rng.below(6) as i32, // dense straddle of 127
                    _ => rng.below(300) as i32,     // small, dense over the clamp
                };
                if rng.below(2) == 0 { mag } else { -mag }
            })
            .collect(),
    }
}

/// The SIMD `txb_init_levels` fill equals the exported real-C
/// `svt_av1_txb_init_levels_c` under EVERY archmage dispatch tier (the AVX2
/// `v3` path AND the scalar fallback), across all tx sizes and the coefficient
/// patterns above. Locks the SIMD to the C kernel the same way
/// `c_parity_cdef::filter_block_dispatch_all_tiers_match_c` does for CDEF.
#[test]
fn txb_init_levels_simd_matches_c() {
    use archmage::testing::{CompileTimePolicy, for_each_token_permutation};
    use svtav1_encoder::entropy::coeff_c;

    let mut rng = Rng(0x7B12_C0DE_5EED_1234);
    for ts in 0..coeff_c::TX_SIZES_ALL {
        let width = coeff_c::txb_wide(ts);
        let height = coeff_c::txb_high(ts);
        let n = width * height;
        let stride = width + coeff_c::TX_PAD_HOR;
        // Bytes the fill writes in the body-anchored slice: `height` rows of
        // `width` values + `TX_PAD_HOR` trailing zeros each.
        let region = height * stride;
        for pat in 0..50usize {
            let coeffs = txb_gen_coeffs(pat, n, &mut rng);
            let mut c_buf = vec![0u8; coeff_c::TX_PAD_2D];
            cref::txb_init_levels(&coeffs, width, height, &mut c_buf[..]);
            let _ = for_each_token_permutation(CompileTimePolicy::WarnStderr, |_perm| {
                let mut rust_buf = vec![0u8; coeff_c::LEVELS_SCRATCH_LEN];
                let levels = coeff_c::txb_init_levels(&coeffs, width, height, &mut rust_buf);
                assert_eq!(
                    &levels[..region],
                    &c_buf[..region],
                    "txb_init_levels tier != C: ts={ts} pat={pat} w={width} h={height}"
                );
            });
        }
    }
}

/// The SIMD-dispatched `get_nz_map_contexts` equals the exported real-C kernels
/// under EVERY archmage dispatch tier (the AVX2 `v3` raster path AND the
/// scan-order scalar fallback), across all tx sizes, all tx classes (2D /
/// HORIZ / VERT), and every eob bucket including the DC-only (eob == 1),
/// bucket-edge, and scan-last special cases. Compared at every `scan[0..eob]`
/// position — the positions the two C kernels themselves agree on, and the
/// only ones any caller reads — against BOTH:
///   * the scalar `svt_av1_get_nz_map_contexts_c` (scan-order), and
///   * the production RTCD-default SIMD `svt_av1_get_nz_map_contexts_sse2`
///     (raster fill + scan-last stamp — the kernel the port's v3 arm
///     reproduces).
///
/// Fully-dense trials (eob == n, the scan a full permutation) make every
/// raster position a compared position, exercising every position-base offset
/// and the 5-neighbour stencil at every coordinate of every block shape.
/// This is the nz-map analogue of `txb_init_levels_simd_matches_c`.
///
/// x86_64 ONLY: compares against `cref::get_nz_map_contexts_sse2`, an SSE2
/// kernel with no counterpart on other architectures. Gated at COMPILE time
/// (not skipped at runtime) so the rest of this suite links and runs on arm64 —
/// it previously did not link there at all, so every test in this file was
/// silently absent on that architecture.
#[cfg(target_arch = "x86_64")]
#[test]
fn nz_map_contexts_simd_matches_c() {
    use archmage::testing::{CompileTimePolicy, for_each_token_permutation};
    use svtav1_encoder::entropy::coeff_c;
    use svtav1_encoder::entropy::scan_tables;

    let mut rng = Rng(0x4E5A_9AB1_0FF5_E7C3);
    for ts in 0..coeff_c::TX_SIZES_ALL {
        let width = coeff_c::txb_wide(ts);
        let height = coeff_c::txb_high(ts);
        let n = width * height;
        let bwl = coeff_c::txb_bwl(ts);
        let total = height << bwl;
        for &tx_type in &[0usize, 10, 11] {
            // DCT_DCT (2D), V_DCT (VERT), H_DCT (HORIZ)
            let tx_class = coeff_c::TX_TYPE_TO_CLASS[tx_type];
            let scan = scan_tables::scan(ts, scan_tables::TX_TYPE_TO_SCAN_INDEX[tx_type] as usize);
            let c_scan: Vec<i16> = scan.iter().map(|&v| v as i16).collect();

            // eob targets that pin the scan-last context buckets (`<=(h<<bwl)/8`
            // -> 1, `<=(h<<bwl)/4` -> 2, else 3), DC-only (eob==1), and dense
            // (eob==n -> whole-buffer coverage).
            let mut eob_targets = vec![1usize, n];
            for e in [total / 8, total / 8 + 1, total / 4, total / 4 + 1, n / 2] {
                if (1..=n).contains(&e) {
                    eob_targets.push(e);
                }
            }

            for trial in 0..24usize {
                let target_last = if trial < eob_targets.len() {
                    eob_targets[trial]
                } else {
                    1 + rng.below(n as u64) as usize
                }
                .clamp(1, n);
                let dense = target_last == n;

                // Fill scan[0..target_last] with a random-density subset, forcing
                // scan[target_last-1] nonzero so eob == target_last exactly.
                let mut coeffs = vec![0i32; n];
                for i in 0..target_last {
                    if i == target_last - 1 || dense || rng.below(2) == 0 {
                        let mag = 1 + rng.below(6) as i32; // straddles the clip-to-3
                        coeffs[scan[i] as usize] = if rng.below(2) == 0 { mag } else { -mag };
                    }
                }

                // Level maps: port (body-anchored sub-slice) and C.
                let mut rust_buf = vec![0u8; coeff_c::LEVELS_SCRATCH_LEN];
                let levels: &[u8] = coeff_c::txb_init_levels(&coeffs, width, height, &mut rust_buf);
                let mut c_levels = vec![0u8; coeff_c::TX_PAD_2D];
                cref::txb_init_levels(&coeffs, width, height, &mut c_levels[..]);

                let mut eob = 0usize;
                for (i, &pos) in scan.iter().enumerate() {
                    if coeffs[pos as usize] != 0 {
                        eob = i + 1;
                    }
                }
                if eob == 0 {
                    continue;
                }

                let mut c_ctx = vec![0i8; n];
                cref::get_nz_map_contexts(
                    &c_levels[..],
                    &c_scan,
                    eob as u16,
                    ts,
                    tx_class,
                    &mut c_ctx,
                );
                let mut sse2_ctx = vec![0i8; n];
                cref::get_nz_map_contexts_sse2(
                    &c_levels[..],
                    &c_scan,
                    eob as u16,
                    ts,
                    tx_class,
                    &mut sse2_ctx,
                );

                let report = for_each_token_permutation(CompileTimePolicy::WarnStderr, |_perm| {
                    let mut port = vec![0i8; n];
                    coeff_c::get_nz_map_contexts(levels, scan, eob, ts, tx_class, &mut port);
                    // Identical to BOTH real-C kernels at every scan position
                    // (dense trials, eob == n, make that every raster position).
                    for &p in &scan[..eob] {
                        let p = p as usize;
                        assert_eq!(
                            port[p], c_ctx[p],
                            "port != _c @pos {p}: ts={ts} class={tx_class} eob={eob} trial={trial}"
                        );
                        assert_eq!(
                            port[p], sse2_ctx[p],
                            "port != _sse2 @pos {p}: ts={ts} class={tx_class} eob={eob} trial={trial}"
                        );
                    }
                });
                // The closure must have run under BOTH the SIMD-live and the
                // tier-disabled (scalar scan-order) permutations wherever the
                // v3 arm can exist — a silent single-permutation run would
                // leave one arm untested.
                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("avx2") {
                    assert!(
                        report.permutations_run >= 2,
                        "expected >= 2 dispatch permutations on an AVX2 host, ran {}",
                        report.permutations_run
                    );
                }
                #[cfg(not(target_arch = "x86_64"))]
                let _ = report;
            }
        }
    }
}
