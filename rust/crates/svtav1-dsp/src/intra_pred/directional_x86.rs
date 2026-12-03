#![allow(clippy::too_many_arguments)]

use archmage::prelude::*;

const Z1_SMALL_MASK: [u64; 9] = [
    0x0000_0000_0000_0000,
    0x0000_0000_0000_00ff,
    0x0000_0000_0000_ffff,
    0x0000_0000_00ff_ffff,
    0x0000_0000_ffff_ffff,
    0x0000_00ff_ffff_ffff,
    0x0000_ffff_ffff_ffff,
    0x00ff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
];

const Z1_MASK16: [[u8; 16]; 17] = [
    [0; 16],
    [0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0,
    ],
    [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0,
    ],
    [0xff; 16],
];

#[inline(always)]
fn pmadd_weights(shift: u16) -> i16 {
    ((shift as i16) << 8) | (32 - shift as i16)
}

#[rite]
fn interp_u8_32_v3(
    _token: X64V3Token,
    a0: &[u8; 32],
    a1: &[u8; 32],
    w256: __m256i,
    r16: __m256i,
) -> __m256i {
    let v0 = _mm256_loadu_si256(a0);
    let v1 = _mm256_loadu_si256(a1);
    let p_lo = _mm256_srli_epi16::<5>(_mm256_add_epi16(
        _mm256_maddubs_epi16(_mm256_unpacklo_epi8(v0, v1), w256),
        r16,
    ));
    let p_hi = _mm256_srli_epi16::<5>(_mm256_add_epi16(
        _mm256_maddubs_epi16(_mm256_unpackhi_epi8(v0, v1), w256),
        r16,
    ));
    _mm256_packus_epi16(p_lo, p_hi)
}

#[rite]
fn interp_u8_16_v3(
    _token: X64V3Token,
    a0: &[u8; 16],
    a1: &[u8; 16],
    w128: __m128i,
    r16: __m128i,
) -> __m128i {
    let v0 = _mm_loadu_si128(a0);
    let v1 = _mm_loadu_si128(a1);
    let p_lo = _mm_srli_epi16::<5>(_mm_add_epi16(
        _mm_maddubs_epi16(_mm_unpacklo_epi8(v0, v1), w128),
        r16,
    ));
    let p_hi = _mm_srli_epi16::<5>(_mm_add_epi16(
        _mm_maddubs_epi16(_mm_unpackhi_epi8(v0, v1), w128),
        r16,
    ));
    _mm_packus_epi16(p_lo, p_hi)
}

#[rite]
fn interp_u8_8_v3(
    _token: X64V3Token,
    edge: &[u8],
    bi: usize,
    upsample: bool,
    w128: __m128i,
    r16: __m128i,
) -> __m128i {
    let pairs = if upsample {
        let v: &[u8; 16] = edge[bi..bi + 16].try_into().unwrap();
        _mm_loadu_si128(v)
    } else {
        // Strictly within `edge[bi..bi + 9]` to honor the non-upsampled +9 guard.
        let b0: [u8; 8] = edge[bi..bi + 8].try_into().unwrap();
        let b1: [u8; 8] = edge[bi + 1..bi + 9].try_into().unwrap();
        let v0 = _mm_cvtsi64_si128(u64::from_le_bytes(b0) as i64);
        let v1 = _mm_cvtsi64_si128(u64::from_le_bytes(b1) as i64);
        _mm_unpacklo_epi8(v0, v1)
    };
    let res = _mm_srli_epi16::<5>(_mm_add_epi16(_mm_maddubs_epi16(pairs, w128), r16));
    _mm_packus_epi16(res, res)
}

#[rite]
fn dr_small_row_v3(
    token: X64V3Token,
    w: usize,
    edge: &[u8],
    origin: usize,
    upsample: bool,
    max_base: i32,
    x: i32,
) -> __m128i {
    let up = upsample as i32;
    let fill_v = _mm_set1_epi8(edge[origin + max_base as usize] as i8);
    let base = x >> (6 - up);
    if base >= max_base {
        return fill_v;
    }
    let n_valid = (((max_base - base) + (1i32 << up) - 1) >> up).min(w as i32) as usize;
    let shift = (((x << up) & 0x3f) >> 1) as u16;
    let w128 = _mm_set1_epi16(pmadd_weights(shift));
    let r16 = _mm_set1_epi16(16);
    let res = interp_u8_8_v3(token, edge, origin + base as usize, upsample, w128, r16);
    if n_valid >= w {
        res
    } else {
        let mask = _mm_cvtsi64_si128(Z1_SMALL_MASK[n_valid] as i64);
        _mm_blendv_epi8(fill_v, res, mask)
    }
}

#[rite]
fn transpose_4x8_u8_v3(_token: X64V3Token, c: [__m128i; 4]) -> [u32; 8] {
    let u0 = _mm_unpacklo_epi8(c[0], c[1]);
    let u1 = _mm_unpacklo_epi8(c[2], c[3]);
    let q0 = _mm_unpacklo_epi16(u0, u1);
    let q1 = _mm_unpackhi_epi16(u0, u1);
    [
        _mm_cvtsi128_si32(q0) as u32,
        _mm_extract_epi32::<1>(q0) as u32,
        _mm_extract_epi32::<2>(q0) as u32,
        _mm_extract_epi32::<3>(q0) as u32,
        _mm_cvtsi128_si32(q1) as u32,
        _mm_extract_epi32::<1>(q1) as u32,
        _mm_extract_epi32::<2>(q1) as u32,
        _mm_extract_epi32::<3>(q1) as u32,
    ]
}

#[rite]
fn transpose_8x8_u8_v3(_token: X64V3Token, c: [__m128i; 8]) -> [u64; 8] {
    let a0 = _mm_unpacklo_epi8(c[0], c[1]);
    let a1 = _mm_unpacklo_epi8(c[2], c[3]);
    let a2 = _mm_unpacklo_epi8(c[4], c[5]);
    let a3 = _mm_unpacklo_epi8(c[6], c[7]);
    let b0 = _mm_unpacklo_epi16(a0, a1);
    let b1 = _mm_unpackhi_epi16(a0, a1);
    let b2 = _mm_unpacklo_epi16(a2, a3);
    let b3 = _mm_unpackhi_epi16(a2, a3);
    let r01 = _mm_unpacklo_epi32(b0, b2);
    let r23 = _mm_unpackhi_epi32(b0, b2);
    let r45 = _mm_unpacklo_epi32(b1, b3);
    let r67 = _mm_unpackhi_epi32(b1, b3);
    [
        _mm_cvtsi128_si64(r01) as u64,
        _mm_extract_epi64::<1>(r01) as u64,
        _mm_cvtsi128_si64(r23) as u64,
        _mm_extract_epi64::<1>(r23) as u64,
        _mm_cvtsi128_si64(r45) as u64,
        _mm_extract_epi64::<1>(r45) as u64,
        _mm_cvtsi128_si64(r67) as u64,
        _mm_extract_epi64::<1>(r67) as u64,
    ]
}

#[rite]
fn transpose_8x16_u8_v3(_token: X64V3Token, c: [__m128i; 8]) -> [u64; 16] {
    let u0 = _mm_unpacklo_epi8(c[0], c[1]);
    let u1 = _mm_unpacklo_epi8(c[2], c[3]);
    let u2 = _mm_unpacklo_epi8(c[4], c[5]);
    let u3 = _mm_unpacklo_epi8(c[6], c[7]);
    let u4 = _mm_unpackhi_epi8(c[0], c[1]);
    let u5 = _mm_unpackhi_epi8(c[2], c[3]);
    let u6 = _mm_unpackhi_epi8(c[4], c[5]);
    let u7 = _mm_unpackhi_epi8(c[6], c[7]);

    let w0 = _mm_unpacklo_epi16(u0, u1);
    let w1 = _mm_unpackhi_epi16(u0, u1);
    let w2 = _mm_unpacklo_epi16(u2, u3);
    let w3 = _mm_unpackhi_epi16(u2, u3);
    let w4 = _mm_unpacklo_epi16(u4, u5);
    let w5 = _mm_unpackhi_epi16(u4, u5);
    let w6 = _mm_unpacklo_epi16(u6, u7);
    let w7 = _mm_unpackhi_epi16(u6, u7);

    let r0 = _mm_unpacklo_epi32(w0, w2);
    let r1 = _mm_unpackhi_epi32(w0, w2);
    let r2 = _mm_unpacklo_epi32(w1, w3);
    let r3 = _mm_unpackhi_epi32(w1, w3);
    let r4 = _mm_unpacklo_epi32(w4, w6);
    let r5 = _mm_unpackhi_epi32(w4, w6);
    let r6 = _mm_unpacklo_epi32(w5, w7);
    let r7 = _mm_unpackhi_epi32(w5, w7);

    [
        _mm_cvtsi128_si64(r0) as u64,
        _mm_extract_epi64::<1>(r0) as u64,
        _mm_cvtsi128_si64(r1) as u64,
        _mm_extract_epi64::<1>(r1) as u64,
        _mm_cvtsi128_si64(r2) as u64,
        _mm_extract_epi64::<1>(r2) as u64,
        _mm_cvtsi128_si64(r3) as u64,
        _mm_extract_epi64::<1>(r3) as u64,
        _mm_cvtsi128_si64(r4) as u64,
        _mm_extract_epi64::<1>(r4) as u64,
        _mm_cvtsi128_si64(r5) as u64,
        _mm_extract_epi64::<1>(r5) as u64,
        _mm_cvtsi128_si64(r6) as u64,
        _mm_extract_epi64::<1>(r6) as u64,
        _mm_cvtsi128_si64(r7) as u64,
        _mm_extract_epi64::<1>(r7) as u64,
    ]
}

/// Pure 128-bit (`xmm`-only) path for `bw == 16`: avoids AVX2 `ymm` setup and `vzeroupper`.
#[rite]
fn dr_z1_edged_flat_16_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bh: usize,
    above: &[u8],
    origin: usize,
    dx: i32,
) {
    let max_base_x = (16 + bh) as i32 - 1;
    let fill = above[origin + max_base_x as usize];
    let fill_v = _mm_set1_epi8(fill as i8);
    let r16_128 = _mm_set1_epi16(16);
    let mut x = dx;
    for r in 0..bh {
        let base = x >> 6;
        if base >= max_base_x {
            for row in dst.chunks_mut(dst_stride).skip(r).take(bh - r) {
                _mm_storeu_si128::<[u8; 16]>((&mut row[..16]).try_into().unwrap(), fill_v);
            }
            return;
        }
        let bi = origin + base as usize;
        let shift = ((x & 0x3f) >> 1) as u16;
        let w128 = _mm_set1_epi16(pmadd_weights(shift));
        let valid = core::cmp::min(16, (max_base_x - base) as usize);
        let a0: &[u8; 16] = above[bi..bi + 16].try_into().unwrap();
        let a1: &[u8; 16] = above[bi + 1..bi + 17].try_into().unwrap();
        let out = interp_u8_16_v3(token, a0, a1, w128, r16_128);
        let packed = if valid < 16 {
            _mm_blendv_epi8(fill_v, out, _mm_loadu_si128(&Z1_MASK16[valid]))
        } else {
            out
        };
        let d = (&mut dst[r * dst_stride..r * dst_stride + 16])
            .try_into()
            .unwrap();
        _mm_storeu_si128::<[u8; 16]>(d, packed);
        x += dx;
    }
}

#[arcane]
#[inline(never)]
fn dr_z1_edged_flat_wide_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    origin: usize,
    dx: i32,
) {
    let max_base_x = (bw + bh) as i32 - 1;
    let fill = above[origin + max_base_x as usize];
    let fill_v = _mm_set1_epi8(fill as i8);
    let has_mask16_slack = above.len() >= origin + max_base_x as usize + 17;
    let r16_256 = _mm256_set1_epi16(16);
    let r16_128 = _mm_set1_epi16(16);
    let mut x = dx;
    for r in 0..bh {
        let base = x >> 6;
        if base >= max_base_x {
            for row in dst.chunks_mut(dst_stride).skip(r).take(bh - r) {
                row[..bw].fill(fill);
            }
            return;
        }
        let bi = origin + base as usize;
        let shift = ((x & 0x3f) >> 1) as u16;
        let w = pmadd_weights(shift);
        let w128 = _mm_set1_epi16(w);
        let valid = core::cmp::min(bw, (max_base_x - base) as usize);
        let drow = &mut dst[r * dst_stride..r * dst_stride + bw];
        let mut c = 0usize;
        if valid >= 32 {
            let w256 = _mm256_set1_epi16(w);
            while c + 32 <= valid {
                let a0: &[u8; 32] = above[bi + c..bi + c + 32].try_into().unwrap();
                let a1: &[u8; 32] = above[bi + c + 1..bi + c + 33].try_into().unwrap();
                let out = interp_u8_32_v3(token, a0, a1, w256, r16_256);
                let o: &mut [u8; 32] = (&mut drow[c..c + 32]).try_into().unwrap();
                _mm256_storeu_si256(o, out);
                c += 32;
            }
        }
        while c + 16 <= valid {
            let a0: &[u8; 16] = above[bi + c..bi + c + 16].try_into().unwrap();
            let a1: &[u8; 16] = above[bi + c + 1..bi + c + 17].try_into().unwrap();
            let out = interp_u8_16_v3(token, a0, a1, w128, r16_128);
            let o: &mut [u8; 16] = (&mut drow[c..c + 16]).try_into().unwrap();
            _mm_storeu_si128(o, out);
            c += 16;
        }
        if c < valid && c + 16 <= bw && has_mask16_slack {
            let a0: &[u8; 16] = above[bi + c..bi + c + 16].try_into().unwrap();
            let a1: &[u8; 16] = above[bi + c + 1..bi + c + 17].try_into().unwrap();
            let out = interp_u8_16_v3(token, a0, a1, w128, r16_128);
            let blended = _mm_blendv_epi8(fill_v, out, _mm_loadu_si128(&Z1_MASK16[valid - c]));
            let o: &mut [u8; 16] = (&mut drow[c..c + 16]).try_into().unwrap();
            _mm_storeu_si128(o, blended);
            c += 16;
            while c + 16 <= bw {
                _mm_storeu_si128::<[u8; 16]>((&mut drow[c..c + 16]).try_into().unwrap(), fill_v);
                c += 16;
            }
            if c < bw {
                drow[c..].fill(fill);
            }
            x += dx;
            continue;
        }
        if c + 8 <= valid {
            let out = interp_u8_8_v3(token, above, bi + c, false, w128, r16_128);
            let word = _mm_cvtsi128_si64(out) as u64;
            drow[c..c + 8].copy_from_slice(&word.to_le_bytes());
            c += 8;
        }
        let sh = shift as i32;
        while c < valid {
            let v = (above[bi + c] as i32 * (32 - sh) + above[bi + c + 1] as i32 * sh + 16) >> 5;
            drow[c] = v as u8;
            c += 1;
        }
        drow[c..].fill(fill);
        x += dx;
    }
}

#[arcane]
pub(super) fn dr_z1_edged_flat_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    origin: usize,
    dx: i32,
) {
    if bw == 0 || bh == 0 {
        return;
    }
    let max_base_x = (bw + bh) as i32 - 1;
    if bw == 16 && above.len() >= origin + max_base_x as usize + 17 {
        dr_z1_edged_flat_16_v3(token, dst, dst_stride, bh, above, origin, dx);
        return;
    }
    dr_z1_edged_flat_wide_v3(token, dst, dst_stride, bw, bh, above, origin, dx);
}

#[arcane]
pub(super) fn dr_z1_edged_small_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    origin: usize,
    upsample_above: bool,
    dx: i32,
) {
    let max_base = ((bw + bh) as i32 - 1) << upsample_above as i32;
    let mut x = dx;
    for r in 0..bh {
        let v = dr_small_row_v3(token, bw, above, origin, upsample_above, max_base, x);
        let d = &mut dst[r * dst_stride..r * dst_stride + bw];
        if bw == 8 {
            let word = _mm_cvtsi128_si64(v) as u64;
            d.copy_from_slice(&word.to_le_bytes());
        } else {
            let word = _mm_cvtsi128_si32(v) as u32;
            d.copy_from_slice(&word.to_le_bytes());
        }
        x += dx;
    }
}

#[rite]
fn gather32_u8_v3(_token: X64V3Token, tbl0: __m128i, tbl1: __m128i, idx: __m128i) -> __m128i {
    let lo = _mm_shuffle_epi8(tbl0, idx);
    let hi = _mm_shuffle_epi8(tbl1, idx);
    _mm_blendv_epi8(lo, hi, _mm_slli_epi16::<3>(idx))
}

#[rite]
fn dr_z2_16xh_pshufb_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    dx: i32,
    dy: i32,
) {
    let tbl0 = _mm_loadu_si128::<[u8; 16]>(left[origin - 2..origin + 14].try_into().unwrap());
    let tbl1 = _mm_loadu_si128::<[u8; 16]>(left[origin + 14..origin + 30].try_into().unwrap());
    let dy_lo = _mm_setr_epi16(
        dy as i16,
        (2 * dy) as i16,
        (3 * dy) as i16,
        (4 * dy) as i16,
        (5 * dy) as i16,
        (6 * dy) as i16,
        (7 * dy) as i16,
        (8 * dy) as i16,
    );
    let dy_hi = _mm_setr_epi16(
        (9 * dy) as i16,
        (10 * dy) as i16,
        (11 * dy) as i16,
        (12 * dy) as i16,
        (13 * dy) as i16,
        (14 * dy) as i16,
        (15 * dy) as i16,
        (16 * dy) as i16,
    );
    let c1f = _mm_set1_epi16(0x1f);
    let c32 = _mm_set1_epi16(32);
    let r16 = _mm_set1_epi16(16);
    let c2 = _mm_set1_epi16(2);
    let c3 = _mm_set1_epi16(3);
    let zero = _mm_setzero_si128();
    let even_lo = _mm_setr_epi8(0, 2, 4, 6, 8, 10, 12, 14, -1, -1, -1, -1, -1, -1, -1, -1);
    let even_hi = _mm_setr_epi8(-1, -1, -1, -1, -1, -1, -1, -1, 0, 2, 4, 6, 8, 10, 12, 14);

    for r in 0..bh {
        let x0 = -((r as i32 + 1) * dx);
        let base0 = x0 >> 6;
        let c_star = ((-1 - base0).max(0) as usize).min(16);
        let res_a = if c_star < 16 {
            let bi = (origin as i32 + base0) as usize;
            let shift_a = ((x0 & 0x3f) >> 1) as u16;
            let w_a = _mm_set1_epi16(pmadd_weights(shift_a));
            interp_u8_16_v3(
                token,
                above[bi..bi + 16].try_into().unwrap(),
                above[bi + 1..bi + 17].try_into().unwrap(),
                w_a,
                r16,
            )
        } else {
            zero
        };
        let res_l = if c_star > 0 {
            let r_off = _mm_set1_epi16((r << 6) as i16);
            let y_lo = _mm_sub_epi16(r_off, dy_lo);
            let y_hi = _mm_sub_epi16(r_off, dy_hi);
            let base_lo = _mm_srai_epi16::<6>(y_lo);
            let base_hi = _mm_srai_epi16::<6>(y_hi);
            let idx0 = _mm_or_si128(
                _mm_shuffle_epi8(_mm_add_epi16(base_lo, c2), even_lo),
                _mm_shuffle_epi8(_mm_add_epi16(base_hi, c2), even_hi),
            );
            let idx1 = _mm_or_si128(
                _mm_shuffle_epi8(_mm_add_epi16(base_lo, c3), even_lo),
                _mm_shuffle_epi8(_mm_add_epi16(base_hi, c3), even_hi),
            );
            let a0_y = gather32_u8_v3(token, tbl0, tbl1, idx0);
            let a1_y = gather32_u8_v3(token, tbl0, tbl1, idx1);
            let sh_lo = _mm_and_si128(_mm_srli_epi16::<1>(y_lo), c1f);
            let sh_hi = _mm_and_si128(_mm_srli_epi16::<1>(y_hi), c1f);
            let w_lo = _mm_or_si128(_mm_slli_epi16::<8>(sh_lo), _mm_sub_epi16(c32, sh_lo));
            let w_hi = _mm_or_si128(_mm_slli_epi16::<8>(sh_hi), _mm_sub_epi16(c32, sh_hi));
            let p_lo = _mm_srli_epi16::<5>(_mm_add_epi16(
                _mm_maddubs_epi16(_mm_unpacklo_epi8(a0_y, a1_y), w_lo),
                r16,
            ));
            let p_hi = _mm_srli_epi16::<5>(_mm_add_epi16(
                _mm_maddubs_epi16(_mm_unpackhi_epi8(a0_y, a1_y), w_hi),
                r16,
            ));
            _mm_packus_epi16(p_lo, p_hi)
        } else {
            zero
        };
        let out = if c_star == 0 {
            res_a
        } else if c_star == 16 {
            res_l
        } else {
            _mm_blendv_epi8(res_a, res_l, _mm_loadu_si128(&Z1_MASK16[c_star]))
        };
        let o: &mut [u8; 16] = (&mut dst[r * dst_stride..r * dst_stride + 16])
            .try_into()
            .unwrap();
        _mm_storeu_si128::<[u8; 16]>(o, out);
    }
}

#[arcane]
pub(super) fn dr_z2_edged_flat_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    dx: i32,
    dy: i32,
) {
    if bw == 16 && bh <= 16 && origin >= 16 && dy <= 1900 && left.len() >= origin + 30 {
        dr_z2_16xh_pshufb_v3(token, dst, dst_stride, bh, above, left, origin, dx, dy);
        return;
    }
    dr_z2_edged_flat_wide_v3(token, dst, dst_stride, bw, bh, above, left, origin, dx, dy);
}

#[arcane]
#[inline(never)]
fn dr_z2_edged_flat_wide_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    dx: i32,
    dy: i32,
) {
    let mut c0 = [0usize; 64];
    debug_assert!(bh <= 64);
    for (r, slot) in c0[..bh].iter_mut().enumerate() {
        let x = -((r as i32 + 1) * dx);
        *slot = ((-1 - (x >> 6)).max(0) as usize).min(bw);
    }

    let r16_256 = _mm256_set1_epi16(16);
    let r16_128 = _mm_set1_epi16(16);

    // ---- Pass 1: `above` staircase, row-major. ----
    for (r, &c_start) in c0[..bh].iter().enumerate() {
        if c_start >= bw {
            continue;
        }
        let x = -((r as i32 + 1) * dx);
        let bi = origin as i32 + (x >> 6);
        let shift = ((x & 0x3f) >> 1) as u16;
        let w = pmadd_weights(shift);
        let drow = &mut dst[r * dst_stride..r * dst_stride + bw];
        let n = bw - c_start;
        if n >= 32 {
            let w256 = _mm256_set1_epi16(w);
            let mut c = c_start;
            while c + 32 <= bw {
                let i0 = (bi + c as i32) as usize;
                let a0: &[u8; 32] = above[i0..i0 + 32].try_into().unwrap();
                let a1: &[u8; 32] = above[i0 + 1..i0 + 33].try_into().unwrap();
                let out = interp_u8_32_v3(token, a0, a1, w256, r16_256);
                let o: &mut [u8; 32] = (&mut drow[c..c + 32]).try_into().unwrap();
                _mm256_storeu_si256(o, out);
                c += 32;
            }
            if c < bw {
                let c2 = bw - 32;
                let i0 = (bi + c2 as i32) as usize;
                let a0: &[u8; 32] = above[i0..i0 + 32].try_into().unwrap();
                let a1: &[u8; 32] = above[i0 + 1..i0 + 33].try_into().unwrap();
                let out = interp_u8_32_v3(token, a0, a1, w256, r16_256);
                let o: &mut [u8; 32] = (&mut drow[c2..c2 + 32]).try_into().unwrap();
                _mm256_storeu_si256(o, out);
            }
        } else if n >= 16 {
            let w128 = _mm_set1_epi16(w);
            let i0 = (bi + c_start as i32) as usize;
            let out = interp_u8_16_v3(
                token,
                above[i0..i0 + 16].try_into().unwrap(),
                above[i0 + 1..i0 + 17].try_into().unwrap(),
                w128,
                r16_128,
            );
            _mm_storeu_si128::<[u8; 16]>(
                (&mut drow[c_start..c_start + 16]).try_into().unwrap(),
                out,
            );
            if n > 16 {
                let c2 = bw - 16;
                let i0 = (bi + c2 as i32) as usize;
                let out = interp_u8_16_v3(
                    token,
                    above[i0..i0 + 16].try_into().unwrap(),
                    above[i0 + 1..i0 + 17].try_into().unwrap(),
                    w128,
                    r16_128,
                );
                _mm_storeu_si128::<[u8; 16]>((&mut drow[c2..c2 + 16]).try_into().unwrap(), out);
            }
        } else if n >= 8 {
            let w128 = _mm_set1_epi16(w);
            let i0 = (bi + c_start as i32) as usize;
            let out = interp_u8_8_v3(token, above, i0, false, w128, r16_128);
            drow[c_start..c_start + 8]
                .copy_from_slice(&(_mm_cvtsi128_si64(out) as u64).to_le_bytes());
            if n > 8 {
                let c2 = bw - 8;
                let i0 = (bi + c2 as i32) as usize;
                let out = interp_u8_8_v3(token, above, i0, false, w128, r16_128);
                drow[c2..c2 + 8].copy_from_slice(&(_mm_cvtsi128_si64(out) as u64).to_le_bytes());
            }
        } else {
            let sh = shift as i32;
            for (c, out) in drow[c_start..bw].iter_mut().enumerate() {
                let i0 = (bi + (c_start + c) as i32) as usize;
                let v = (above[i0] as i32 * (32 - sh) + above[i0 + 1] as i32 * sh + 16) >> 5;
                *out = v as u8;
            }
        }
    }

    // ---- Pass 2: `left` staircase, 8-column transposed groups + remainder. ----
    let mut r0 = 0usize;
    let mut c = 0usize;
    let mut tmp = [0u8; 16];
    while c + 8 <= bw {
        let mut r0_grp = [0usize; 8];
        for (k, slot) in r0_grp.iter_mut().enumerate() {
            while r0 < bh && c0[r0] <= c + k {
                r0 += 1;
            }
            *slot = r0;
        }
        if r0_grp[0] >= bh {
            return;
        }
        let r_rect = r0_grp[7].min(bh);
        for (k, &rs) in r0_grp.iter().enumerate() {
            let col = c + k;
            let yv = -((col as i32 + 1) * dy);
            let li = origin as i32 + (yv >> 6);
            let sh = ((yv & 0x3f) >> 1) as i32;
            for r in rs..r_rect {
                let i0 = (li + r as i32) as usize;
                let v = (left[i0] as i32 * (32 - sh) + left[i0 + 1] as i32 * sh + 16) >> 5;
                dst[r * dst_stride + col] = v as u8;
            }
        }
        if r_rect < bh {
            let mut lis = [0i32; 8];
            let mut ws = [_mm_setzero_si128(); 8];
            for k in 0..8 {
                let col = c + k;
                let yv = -((col as i32 + 1) * dy);
                lis[k] = origin as i32 + (yv >> 6);
                let shift = ((yv & 0x3f) >> 1) as u16;
                ws[k] = _mm_set1_epi16(pmadd_weights(shift));
            }
            if bh - r_rect >= 16 {
                let mut r = r_rect;
                loop {
                    let rr = if r + 16 <= bh {
                        r
                    } else if r < bh {
                        bh - 16
                    } else {
                        break;
                    };
                    let mut cols = [_mm_setzero_si128(); 8];
                    for k in 0..8 {
                        let i0 = (lis[k] + rr as i32) as usize;
                        cols[k] = interp_u8_16_v3(
                            token,
                            left[i0..i0 + 16].try_into().unwrap(),
                            left[i0 + 1..i0 + 17].try_into().unwrap(),
                            ws[k],
                            r16_128,
                        );
                    }
                    let rows = transpose_8x16_u8_v3(token, cols);
                    for (j, &rv) in rows.iter().enumerate() {
                        let off = (rr + j) * dst_stride + c;
                        dst[off..off + 8].copy_from_slice(&rv.to_le_bytes());
                    }
                    r = rr + 16;
                }
            } else if bh - r_rect >= 8 {
                let mut cols = [_mm_setzero_si128(); 8];
                for k in 0..8 {
                    let i0 = (lis[k] + r_rect as i32) as usize;
                    cols[k] = interp_u8_8_v3(token, left, i0, false, ws[k], r16_128);
                }
                let rows = transpose_8x8_u8_v3(token, cols);
                for (j, &rv) in rows.iter().enumerate() {
                    let off = (r_rect + j) * dst_stride + c;
                    dst[off..off + 8].copy_from_slice(&rv.to_le_bytes());
                }
                if r_rect + 8 < bh {
                    let rr = bh - 8;
                    for k in 0..8 {
                        let i0 = (lis[k] + rr as i32) as usize;
                        cols[k] = interp_u8_8_v3(token, left, i0, false, ws[k], r16_128);
                    }
                    let rows = transpose_8x8_u8_v3(token, cols);
                    for (j, &rv) in rows.iter().enumerate() {
                        let off = (rr + j) * dst_stride + c;
                        dst[off..off + 8].copy_from_slice(&rv.to_le_bytes());
                    }
                }
            } else {
                for k in 0..8 {
                    let col = c + k;
                    let yv = -((col as i32 + 1) * dy);
                    let li = lis[k];
                    let sh = ((yv & 0x3f) >> 1) as i32;
                    for r in r_rect..bh {
                        let i0 = (li + r as i32) as usize;
                        let v = (left[i0] as i32 * (32 - sh) + left[i0 + 1] as i32 * sh + 16) >> 5;
                        dst[r * dst_stride + col] = v as u8;
                    }
                }
            }
        }
        c += 8;
    }

    while c < bw {
        while r0 < bh && c0[r0] <= c {
            r0 += 1;
        }
        if r0 >= bh {
            break;
        }
        let yv = -((c as i32 + 1) * dy);
        let li = origin as i32 + (yv >> 6);
        let shift = ((yv & 0x3f) >> 1) as u16;
        let w128 = _mm_set1_epi16(pmadd_weights(shift));
        let mut r = r0;
        if bh - r0 >= 16 {
            loop {
                let rr = if r + 16 <= bh {
                    r
                } else if r < bh {
                    bh - 16
                } else {
                    break;
                };
                let i0 = (li + rr as i32) as usize;
                let out = interp_u8_16_v3(
                    token,
                    left[i0..i0 + 16].try_into().unwrap(),
                    left[i0 + 1..i0 + 17].try_into().unwrap(),
                    w128,
                    r16_128,
                );
                _mm_storeu_si128(&mut tmp, out);
                for (k, &v) in tmp.iter().enumerate() {
                    dst[(rr + k) * dst_stride + c] = v;
                }
                r = rr + 16;
            }
        }
        let sh = shift as i32;
        while r < bh {
            let i0 = (li + r as i32) as usize;
            let v = (left[i0] as i32 * (32 - sh) + left[i0 + 1] as i32 * sh + 16) >> 5;
            dst[r * dst_stride + c] = v as u8;
            r += 1;
        }
        c += 1;
    }
}

#[rite]
fn dr_z2_4xh_pshufb_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    upsample_above: bool,
    upsample_left: bool,
    dx: i32,
    dy: i32,
) {
    let up_a = upsample_above as i32;
    let min_base_x = -(1i32 << up_a);
    let frac_x = 6 - up_a;
    let step_x = 1usize << up_a;

    let left_tbl = _mm_loadu_si128::<[u8; 16]>(left[origin - 2..origin + 14].try_into().unwrap());
    let dy_1234 = _mm_setr_epi16(
        dy as i16,
        (2 * dy) as i16,
        (3 * dy) as i16,
        (4 * dy) as i16,
        0,
        0,
        0,
        0,
    );
    let c1f = _mm_set1_epi16(0x1f);
    let c32 = _mm_set1_epi16(32);
    let r16 = _mm_set1_epi16(16);
    let c2 = _mm_set1_epi16(2);
    let c3 = _mm_set1_epi16(3);
    let zero = _mm_setzero_si128();
    let even4 = _mm_setr_epi8(0, 2, 4, 6, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);

    for r in 0..bh {
        let x0 = -((r as i32 + 1) * dx);
        let base0 = x0 >> frac_x;
        let need = min_base_x - base0;
        let c_star = if need <= 0 {
            0
        } else {
            (need as usize).div_ceil(step_x).min(4)
        };
        let res_a = if c_star < 4 {
            let shift_a = (((x0 << up_a) & 0x3f) >> 1) as u16;
            let w_a = _mm_set1_epi16(pmadd_weights(shift_a));
            interp_u8_8_v3(
                token,
                above,
                (origin as i32 + base0) as usize,
                upsample_above,
                w_a,
                r16,
            )
        } else {
            zero
        };
        let res_l = if c_star > 0 {
            let y_vec = _mm_sub_epi16(_mm_set1_epi16((r << 6) as i16), dy_1234);
            let base_y = if upsample_left {
                _mm_srai_epi16::<5>(y_vec)
            } else {
                _mm_srai_epi16::<6>(y_vec)
            };
            let idx0 = _mm_shuffle_epi8(_mm_add_epi16(base_y, c2), even4);
            let idx1 = _mm_shuffle_epi8(_mm_add_epi16(base_y, c3), even4);
            let a0_y = _mm_shuffle_epi8(left_tbl, idx0);
            let a1_y = _mm_shuffle_epi8(left_tbl, idx1);
            let sh_y = if upsample_left {
                _mm_and_si128(y_vec, c1f)
            } else {
                _mm_and_si128(_mm_srli_epi16::<1>(y_vec), c1f)
            };
            let w_y = _mm_or_si128(_mm_slli_epi16::<8>(sh_y), _mm_sub_epi16(c32, sh_y));
            let res = _mm_srli_epi16::<5>(_mm_add_epi16(
                _mm_maddubs_epi16(_mm_unpacklo_epi8(a0_y, a1_y), w_y),
                r16,
            ));
            _mm_packus_epi16(res, zero)
        } else {
            zero
        };
        let out = if c_star == 0 {
            res_a
        } else if c_star == 4 {
            res_l
        } else {
            _mm_blendv_epi8(
                res_a,
                res_l,
                _mm_cvtsi64_si128(Z1_SMALL_MASK[c_star] as i64),
            )
        };
        let word = _mm_cvtsi128_si32(out) as u32;
        dst[r * dst_stride..r * dst_stride + 4].copy_from_slice(&word.to_le_bytes());
    }
}

#[rite]
fn dr_z2_8xh_pshufb_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    upsample_above: bool,
    upsample_left: bool,
    dx: i32,
    dy: i32,
) {
    let up_a = upsample_above as i32;
    let min_base_x = -(1i32 << up_a);
    let frac_x = 6 - up_a;
    let step_x = 1usize << up_a;

    let tbl0 = _mm_loadu_si128::<[u8; 16]>(left[origin - 2..origin + 14].try_into().unwrap());
    let tbl1 = _mm_loadu_si128::<[u8; 16]>(left[origin + 14..origin + 30].try_into().unwrap());
    let dy_1_to_8 = _mm_setr_epi16(
        dy as i16,
        (2 * dy) as i16,
        (3 * dy) as i16,
        (4 * dy) as i16,
        (5 * dy) as i16,
        (6 * dy) as i16,
        (7 * dy) as i16,
        (8 * dy) as i16,
    );
    let c1f = _mm_set1_epi16(0x1f);
    let c32 = _mm_set1_epi16(32);
    let r16 = _mm_set1_epi16(16);
    let c2 = _mm_set1_epi16(2);
    let c3 = _mm_set1_epi16(3);
    let zero = _mm_setzero_si128();
    let even8 = _mm_setr_epi8(0, 2, 4, 6, 8, 10, 12, 14, -1, -1, -1, -1, -1, -1, -1, -1);

    for r in 0..bh {
        let x0 = -((r as i32 + 1) * dx);
        let base0 = x0 >> frac_x;
        let need = min_base_x - base0;
        let c_star = if need <= 0 {
            0
        } else {
            (need as usize).div_ceil(step_x).min(8)
        };
        let res_a = if c_star < 8 {
            let shift_a = (((x0 << up_a) & 0x3f) >> 1) as u16;
            let w_a = _mm_set1_epi16(pmadd_weights(shift_a));
            interp_u8_8_v3(
                token,
                above,
                (origin as i32 + base0) as usize,
                upsample_above,
                w_a,
                r16,
            )
        } else {
            zero
        };
        let res_l = if c_star > 0 {
            let y_vec = _mm_sub_epi16(_mm_set1_epi16((r << 6) as i16), dy_1_to_8);
            let base_y = if upsample_left {
                _mm_srai_epi16::<5>(y_vec)
            } else {
                _mm_srai_epi16::<6>(y_vec)
            };
            let idx0 = _mm_shuffle_epi8(_mm_add_epi16(base_y, c2), even8);
            let idx1 = _mm_shuffle_epi8(_mm_add_epi16(base_y, c3), even8);
            let a0_y = gather32_u8_v3(token, tbl0, tbl1, idx0);
            let a1_y = gather32_u8_v3(token, tbl0, tbl1, idx1);
            let sh_y = if upsample_left {
                _mm_and_si128(y_vec, c1f)
            } else {
                _mm_and_si128(_mm_srli_epi16::<1>(y_vec), c1f)
            };
            let w_y = _mm_or_si128(_mm_slli_epi16::<8>(sh_y), _mm_sub_epi16(c32, sh_y));
            let res = _mm_srli_epi16::<5>(_mm_add_epi16(
                _mm_maddubs_epi16(_mm_unpacklo_epi8(a0_y, a1_y), w_y),
                r16,
            ));
            _mm_packus_epi16(res, zero)
        } else {
            zero
        };
        let out = if c_star == 0 {
            res_a
        } else if c_star == 8 {
            res_l
        } else {
            _mm_blendv_epi8(
                res_a,
                res_l,
                _mm_cvtsi64_si128(Z1_SMALL_MASK[c_star] as i64),
            )
        };
        let word = _mm_cvtsi128_si64(out) as u64;
        dst[r * dst_stride..r * dst_stride + 8].copy_from_slice(&word.to_le_bytes());
    }
}

#[arcane]
pub(super) fn dr_z2_edged_small_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    above: &[u8],
    left: &[u8],
    origin: usize,
    upsample_above: bool,
    upsample_left: bool,
    dx: i32,
    dy: i32,
) {
    let up_l = upsample_left as i32;
    if bw == 4 && bh <= 8 && dy <= 4096 && ((((bh as i32 - 1) << 6) - dy) >> (6 - up_l)) <= 12 {
        dr_z2_4xh_pshufb_v3(
            token,
            dst,
            dst_stride,
            bh,
            above,
            left,
            origin,
            upsample_above,
            upsample_left,
            dx,
            dy,
        );
        return;
    }
    if bw == 8
        && bh <= 16
        && origin >= 16
        && dy <= 3072
        && ((((bh as i32 - 1) << 6) - dy) >> (6 - up_l)) <= 28
        && left.len() >= origin + 30
    {
        dr_z2_8xh_pshufb_v3(
            token,
            dst,
            dst_stride,
            bh,
            above,
            left,
            origin,
            upsample_above,
            upsample_left,
            dx,
            dy,
        );
        return;
    }

    let up_a = upsample_above as i32;
    let min_base_x = -(1i32 << up_a);
    let frac_x = 6 - up_a;
    let frac_y = 6 - up_l;
    let step_x = 1usize << up_a;
    let step_y = 1usize << up_l;
    let r16_128 = _mm_set1_epi16(16);
    let mut c0 = [0u8; 64];

    // ---- Pass A: above suffix `[c_star, bw)` row-major. ----
    for r in 0..bh {
        let x0 = -((r as i32 + 1) * dx);
        let base0 = x0 >> frac_x;
        let need = min_base_x - base0;
        let c_star = if need <= 0 {
            0
        } else {
            (need as usize).div_ceil(step_x).min(bw)
        };
        if r < 64 {
            c0[r] = c_star as u8;
        }
        let n = bw - c_star;
        if n == 0 {
            continue;
        }
        let shift = (((x0 << up_a) & 0x3f) >> 1) as u16;
        let w128 = _mm_set1_epi16(pmadd_weights(shift));
        let bi = (origin as i32 + base0 + (c_star * step_x) as i32) as usize;
        let out = interp_u8_8_v3(token, above, bi, upsample_above, w128, r16_128);
        let drow = r * dst_stride + c_star;
        if n == 8 {
            let word = _mm_cvtsi128_si64(out) as u64;
            dst[drow..drow + 8].copy_from_slice(&word.to_le_bytes());
        } else if n == 4 {
            let word = _mm_cvtsi128_si32(out) as u32;
            dst[drow..drow + 4].copy_from_slice(&word.to_le_bytes());
        } else {
            let word = _mm_cvtsi128_si64(out) as u64;
            dst[drow..drow + n].copy_from_slice(&word.to_le_bytes()[..n]);
        }
    }

    // ---- Pass B: left tail `[r_star, bh)` column-major. ----
    let load_need = if upsample_left { 16 } else { 9 };
    let mut r0 = 0usize;
    for c in 0..bw {
        let r_star = if bh <= 64 {
            while r0 < bh && (c0[r0] as usize) <= c {
                r0 += 1;
            }
            r0
        } else {
            (((64 * (c as i32 + 1)) / dx) as usize).min(bh)
        };
        let n = bh - r_star;
        if n == 0 {
            continue;
        }
        let y20 = -((c as i32 + 1) * dy);
        let shift = (((y20 << up_l) & 0x3f) >> 1) as u16;
        let w128 = _mm_set1_epi16(pmadd_weights(shift));
        let bi = (origin as i32 + (y20 >> frac_y) + (r_star * step_y) as i32) as usize;
        let mut k = 0usize;
        while k + 8 <= n {
            let out = interp_u8_8_v3(token, left, bi + k * step_y, upsample_left, w128, r16_128);
            let bytes = (_mm_cvtsi128_si64(out) as u64).to_le_bytes();
            for (j, &b) in bytes.iter().enumerate() {
                dst[(r_star + k + j) * dst_stride + c] = b;
            }
            k += 8;
        }
        if k < n {
            let idx = bi + k * step_y;
            if idx + load_need <= left.len() {
                let out = interp_u8_8_v3(token, left, idx, upsample_left, w128, r16_128);
                let bytes = (_mm_cvtsi128_si64(out) as u64).to_le_bytes();
                for (j, &b) in bytes[..n - k].iter().enumerate() {
                    dst[(r_star + k + j) * dst_stride + c] = b;
                }
            } else {
                let sh = shift as i32;
                let keep = 32 - sh;
                for j in 0..n - k {
                    let i0 = idx + j * step_y;
                    let v = (left[i0] as i32 * keep + left[i0 + 1] as i32 * sh + 16) >> 5;
                    dst[(r_star + k + j) * dst_stride + c] = v as u8;
                }
            }
        }
    }
}

#[arcane]
pub(super) fn dr_z3_edged_flat_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    left: &[u8],
    origin: usize,
    dy: i32,
) {
    if bw == 0 || bh == 0 {
        return;
    }
    let max_base_y = (bw + bh) as i32 - 1;
    let fill = left[origin + max_base_y as usize];
    let r16_256 = _mm256_set1_epi16(16);
    let r16_128 = _mm_set1_epi16(16);
    let mut y = dy;
    let mut c = 0usize;
    let mut tmp = [0u8; 16];
    let mut tmp32 = [0u8; 32];

    while c + 8 <= bw {
        let mut bis = [0usize; 8];
        let mut valids = [0usize; 8];
        let mut shifts = [0i32; 8];
        let mut ws = [_mm_setzero_si128(); 8];
        for k in 0..8 {
            let base = y >> 6;
            let shift = ((y & 0x3f) >> 1) as u16;
            shifts[k] = shift as i32;
            ws[k] = _mm_set1_epi16(pmadd_weights(shift));
            valids[k] = if base >= max_base_y {
                0
            } else {
                core::cmp::min(bh, (max_base_y - base) as usize)
            };
            bis[k] = (origin as i32 + base).max(0) as usize;
            y += dy;
        }
        let min_valid = valids.iter().copied().min().unwrap();
        let mut r = 0usize;
        while r + 16 <= min_valid {
            let mut cols = [_mm_setzero_si128(); 8];
            for k in 0..8 {
                let idx = bis[k] + r;
                cols[k] = interp_u8_16_v3(
                    token,
                    left[idx..idx + 16].try_into().unwrap(),
                    left[idx + 1..idx + 17].try_into().unwrap(),
                    ws[k],
                    r16_128,
                );
            }
            let rows = transpose_8x16_u8_v3(token, cols);
            for (j, &rv) in rows.iter().enumerate() {
                let off = (r + j) * dst_stride + c;
                dst[off..off + 8].copy_from_slice(&rv.to_le_bytes());
            }
            r += 16;
        }
        if r + 8 <= min_valid {
            let mut cols = [_mm_setzero_si128(); 8];
            for k in 0..8 {
                cols[k] = interp_u8_8_v3(token, left, bis[k] + r, false, ws[k], r16_128);
            }
            let rows = transpose_8x8_u8_v3(token, cols);
            for (j, &rv) in rows.iter().enumerate() {
                let off = (r + j) * dst_stride + c;
                dst[off..off + 8].copy_from_slice(&rv.to_le_bytes());
            }
            r += 8;
        }
        for k in 0..8 {
            let col = c + k;
            let bi = bis[k];
            let valid = valids[k];
            let sh = shifts[k];
            let mut rk = r;
            while rk + 16 <= valid {
                let idx = bi + rk;
                let out = interp_u8_16_v3(
                    token,
                    left[idx..idx + 16].try_into().unwrap(),
                    left[idx + 1..idx + 17].try_into().unwrap(),
                    ws[k],
                    r16_128,
                );
                _mm_storeu_si128(&mut tmp, out);
                for (j, &v) in tmp.iter().enumerate() {
                    dst[(rk + j) * dst_stride + col] = v;
                }
                rk += 16;
            }
            while rk < valid {
                let v =
                    (left[bi + rk] as i32 * (32 - sh) + left[bi + rk + 1] as i32 * sh + 16) >> 5;
                dst[rk * dst_stride + col] = v as u8;
                rk += 1;
            }
            while rk < bh {
                dst[rk * dst_stride + col] = fill;
                rk += 1;
            }
        }
        c += 8;
    }

    while c < bw {
        let base = y >> 6;
        let shift = ((y & 0x3f) >> 1) as u16;
        let w = pmadd_weights(shift);
        let w256 = _mm256_set1_epi16(w);
        let w128 = _mm_set1_epi16(w);
        let valid = if base >= max_base_y {
            0
        } else {
            core::cmp::min(bh, (max_base_y - base) as usize)
        };
        let bi = (origin as i32 + base).max(0) as usize;
        let mut r = 0usize;
        while r + 32 <= valid {
            let out = interp_u8_32_v3(
                token,
                left[bi + r..bi + r + 32].try_into().unwrap(),
                left[bi + r + 1..bi + r + 33].try_into().unwrap(),
                w256,
                r16_256,
            );
            _mm256_storeu_si256(&mut tmp32, out);
            for (k, &v) in tmp32.iter().enumerate() {
                dst[(r + k) * dst_stride + c] = v;
            }
            r += 32;
        }
        while r + 16 <= valid {
            let out = interp_u8_16_v3(
                token,
                left[bi + r..bi + r + 16].try_into().unwrap(),
                left[bi + r + 1..bi + r + 17].try_into().unwrap(),
                w128,
                r16_128,
            );
            _mm_storeu_si128(&mut tmp, out);
            for (k, &v) in tmp.iter().enumerate() {
                dst[(r + k) * dst_stride + c] = v;
            }
            r += 16;
        }
        let sh = shift as i32;
        while r < valid {
            let v = (left[bi + r] as i32 * (32 - sh) + left[bi + r + 1] as i32 * sh + 16) >> 5;
            dst[r * dst_stride + c] = v as u8;
            r += 1;
        }
        while r < bh {
            dst[r * dst_stride + c] = fill;
            r += 1;
        }
        y += dy;
        c += 1;
    }
}

#[arcane]
pub(super) fn dr_z3_edged_small_v3(
    token: X64V3Token,
    dst: &mut [u8],
    dst_stride: usize,
    bw: usize,
    bh: usize,
    left: &[u8],
    origin: usize,
    upsample_left: bool,
    dy: i32,
) {
    let max_base = ((bw + bh) as i32 - 1) << upsample_left as i32;
    let mut y = dy;
    if bw == 4 {
        let mut cols = [_mm_setzero_si128(); 4];
        for col in &mut cols {
            *col = dr_small_row_v3(token, bh, left, origin, upsample_left, max_base, y);
            y += dy;
        }
        let rows = transpose_4x8_u8_v3(token, cols);
        for (r, &rv) in rows.iter().enumerate().take(bh) {
            dst[r * dst_stride..r * dst_stride + 4].copy_from_slice(&rv.to_le_bytes());
        }
    } else {
        for g in 0..bw / 8 {
            let mut cols = [_mm_setzero_si128(); 8];
            for col in &mut cols {
                *col = dr_small_row_v3(token, bh, left, origin, upsample_left, max_base, y);
                y += dy;
            }
            let rows = transpose_8x8_u8_v3(token, cols);
            for (r, &rv) in rows.iter().enumerate().take(bh) {
                dst[r * dst_stride + g * 8..r * dst_stride + g * 8 + 8]
                    .copy_from_slice(&rv.to_le_bytes());
            }
        }
    }
}
