//! AV1 quantization-matrix weight tables, reconstructed verbatim from the
//! compact zero-RLE 2D-planar-predicted fundamental AV1 spec seed
//! (`32x32` upper triangle + `32x16` per level 0..15 and plane `{luma, chroma}`).
//!
//! Layout matches C: per level (0..15), per `{luma, chroma}`, the concatenation
//! of one flattened matrix per SELF-ADJUSTED tx size in `TX_SIZES_ALL` order
//! (see `qm::QM_OFFSET`). Level 15 has no matrices (identity).
//!
//! All 14 transform-size `iwt` matrices derive bit-exactly from just `32x32`
//! and `32x16` via AV1 spec subsampling and transposition, and `wt` derives via
//! `wt = (1024 + iwt / 2) / iwt`. Expanding lazily under `std` (`OnceLock`
//! directly into heap-allocated slices, zero stack spike) cuts static
//! `.rodata`/`.data` from 214,016 B to 14,411 B (~5.9 KiB Brotli-11) with
//! 0-diff parity across all 200,640 entries.

pub const QM_TOTAL_SIZE: usize = 3344;
pub const ACTIVE_QM_LEVELS: usize = 15;
const FLAT_LEN: usize = ACTIVE_QM_LEVELS * 2 * QM_TOTAL_SIZE;

mod iwt_seed;

#[inline(never)]
const fn subsample_into(
    buf: &mut [u8],
    src_off: usize,
    dst_off: usize,
    src_h: usize,
    hstep: usize,
    vstep: usize,
) {
    let start_off = ((vstep - 1) / 2) * 32 + (hstep - 1) / 2;
    let mut dst_i = 0usize;
    let mut y = 0usize;
    while y < src_h {
        let mut x = 0usize;
        while x < 32 {
            buf[dst_off + dst_i] = buf[src_off + start_off + y * 32 + x];
            dst_i += 1;
            x += hstep;
        }
        y += vstep;
    }
}

#[inline(never)]
const fn transpose_into(
    buf: &mut [u8],
    src_off: usize,
    dst_off: usize,
    src_w: usize,
    src_h: usize,
) {
    let mut y = 0usize;
    while y < src_h {
        let mut x = 0usize;
        while x < src_w {
            buf[dst_off + x * src_h + y] = buf[src_off + y * src_w + x];
            x += 1;
        }
        y += 1;
    }
}

#[cold]
#[inline(never)]
const fn decode_qm_flat(seed: &[u8], iwt: &mut [u8], wt: &mut [u8]) {
    let mut si = 0usize;
    let mut zero_run = 0usize;

    macro_rules! next_res {
        () => {{
            if zero_run > 0 {
                zero_run -= 1;
                0i32
            } else {
                let b = seed[si];
                si += 1;
                if b < 128 {
                    zero_run = b as usize;
                    0i32
                } else {
                    (b as i32 - 128) - 63
                }
            }
        }};
    }

    let mut lv = 0usize;
    while lv < ACTIVE_QM_LEVELS {
        let mut p = 0usize;
        while p < 2 {
            let base = (lv * 2 + p) * QM_TOTAL_SIZE;

            // 1. Decode fundamental 32x32 (upper triangle -> symmetric full 32x32 at off 336).
            let off32 = base + 336;
            let mut r = 0usize;
            while r < 32 {
                let mut c = r;
                while c < 32 {
                    let pred = if r == 0 && c == 0 {
                        32i32
                    } else if r == 0 {
                        iwt[off32 + c - 1] as i32
                    } else if c == r {
                        iwt[off32 + (r - 1) * 32 + c] as i32
                    } else {
                        let a = iwt[off32 + r * 32 + c - 1] as i32;
                        let b = iwt[off32 + (r - 1) * 32 + c] as i32;
                        let d = iwt[off32 + (r - 1) * 32 + c - 1] as i32;
                        let sum = a + b - d;
                        if sum < 0 {
                            0
                        } else if sum > 255 {
                            255
                        } else {
                            sum
                        }
                    };
                    let v = (pred + next_res!()) as u8;
                    iwt[off32 + r * 32 + c] = v;
                    iwt[off32 + c * 32 + r] = v;
                    c += 1;
                }
                r += 1;
            }

            // 2. Decode fundamental 32x16 (at off 2192) and transpose into 16x32 (at off 1680).
            let off32x16 = base + 2192;
            let mut y = 0usize;
            while y < 16 {
                let mut x = 0usize;
                while x < 32 {
                    let pred = if y == 0 && x == 0 {
                        32i32
                    } else if y == 0 {
                        iwt[off32x16 + x - 1] as i32
                    } else if x == 0 {
                        iwt[off32x16 + (y - 1) * 32] as i32
                    } else {
                        let a = iwt[off32x16 + y * 32 + x - 1] as i32;
                        let b = iwt[off32x16 + (y - 1) * 32 + x] as i32;
                        let d = iwt[off32x16 + (y - 1) * 32 + x - 1] as i32;
                        let sum = a + b - d;
                        if sum < 0 {
                            0
                        } else if sum > 255 {
                            255
                        } else {
                            sum
                        }
                    };
                    let v = (pred + next_res!()) as u8;
                    iwt[off32x16 + y * 32 + x] = v;
                    iwt[base + 1680 + x * 16 + y] = v;
                    x += 1;
                }
                y += 1;
            }

            // 3. Derive smaller square and rectangular matrices via table-driven loops
            //    so LLVM does not unroll 11 constant-stride copies into cold startup code.
            //    (src_rel_off, dst_rel_off, src_h, hstep, vstep)
            const SUBS: [(usize, usize, usize, usize, usize); 7] = [
                (336, 0, 32, 8, 8),     // 4x4 from 32x32
                (336, 16, 32, 4, 4),    // 8x8 from 32x32
                (336, 80, 32, 2, 2),    // 16x16 from 32x32
                (2192, 1392, 16, 4, 4), // 8x4 from 32x16
                (2192, 1552, 16, 2, 2), // 16x8 from 32x16
                (2192, 2768, 16, 2, 4), // 16x4 from 32x16
                (2192, 3088, 16, 1, 2), // 32x8 from 32x16
            ];
            let mut si_sub = 0usize;
            while si_sub < SUBS.len() {
                let (src_rel, dst_rel, src_h, hstep, vstep) = SUBS[si_sub];
                subsample_into(iwt, base + src_rel, base + dst_rel, src_h, hstep, vstep);
                si_sub += 1;
            }

            // (src_rel_off, dst_rel_off, src_w, src_h)
            const TRANS: [(usize, usize, usize, usize); 4] = [
                (1392, 1360, 8, 4),  // 8x4 -> 4x8
                (1552, 1424, 16, 8), // 16x8 -> 8x16
                (2768, 2704, 16, 4), // 16x4 -> 4x16
                (3088, 2832, 32, 8), // 32x8 -> 8x32
            ];
            let mut ti = 0usize;
            while ti < TRANS.len() {
                let (src_rel, dst_rel, sw, sh) = TRANS[ti];
                transpose_into(iwt, base + src_rel, base + dst_rel, sw, sh);
                ti += 1;
            }

            // 5. Derive forward wt = round(1024 / iwt).
            let mut j = 0usize;
            while j < QM_TOTAL_SIZE {
                let v = iwt[base + j] as u32;
                wt[base + j] = ((1024 + (v >> 1)) / v) as u8;
                j += 1;
            }
            p += 1;
        }
        lv += 1;
    }
}

#[cfg(feature = "std")]
#[inline]
pub(crate) fn qm_flat_tables() -> (&'static [u8], &'static [u8]) {
    struct QmHeap {
        wt: alloc::boxed::Box<[u8]>,
        iwt: alloc::boxed::Box<[u8]>,
    }
    static TABLES: std::sync::OnceLock<QmHeap> = std::sync::OnceLock::new();
    let t = TABLES.get_or_init(|| {
        let mut iwt = alloc::vec![0u8; FLAT_LEN].into_boxed_slice();
        let mut wt = alloc::vec![0u8; FLAT_LEN].into_boxed_slice();
        decode_qm_flat(&iwt_seed::IWT_SEED, &mut iwt, &mut wt);
        QmHeap { wt, iwt }
    });
    (&t.wt, &t.iwt)
}

#[cfg(not(feature = "std"))]
#[inline]
pub(crate) fn qm_flat_tables() -> (&'static [u8], &'static [u8]) {
    struct QmStatic {
        wt: [u8; FLAT_LEN],
        iwt: [u8; FLAT_LEN],
    }
    const fn build_static() -> QmStatic {
        let mut iwt = [0u8; FLAT_LEN];
        let mut wt = [0u8; FLAT_LEN];
        decode_qm_flat(&iwt_seed::IWT_SEED, &mut iwt, &mut wt);
        QmStatic { wt, iwt }
    }
    static TABLES: QmStatic = build_static();
    (&TABLES.wt, &TABLES.iwt)
}
