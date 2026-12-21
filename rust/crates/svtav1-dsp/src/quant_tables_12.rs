//! AV1 12-bit quantizer step tables (`dc_qlookup_12_QTX` / `ac_qlookup_12_QTX`,
//! AV1 Bitstream Specification §7.12.2 / libaom `quant_common.c`).
//!
//! Used by 12-bit AV1 Profile 2 encoding across both `svtav1-dsp` and
//! `svtav1-encoder`.

#[rustfmt::skip]
pub static DC_QLOOKUP_12: [i16; 256] = [
    4,     12,    18,    25,    33,    41,    50,    60,    70,    80,    91,
    103,   115,   127,   140,   153,   166,   180,   194,   208,   222,   237,
    251,   266,   281,   296,   312,   327,   343,   358,   374,   390,   405,
    421,   437,   453,   469,   484,   500,   516,   532,   548,   564,   580,
    596,   611,   627,   643,   659,   674,   690,   706,   721,   737,   752,
    768,   783,   798,   814,   829,   844,   859,   874,   889,   904,   919,
    934,   949,   964,   978,   993,   1008,  1022,  1037,  1051,  1065,  1080,
    1094,  1108,  1122,  1136,  1151,  1165,  1179,  1192,  1206,  1220,  1234,
    1248,  1261,  1275,  1288,  1302,  1315,  1329,  1342,  1368,  1393,  1419,
    1444,  1469,  1494,  1519,  1544,  1569,  1594,  1618,  1643,  1668,  1692,
    1717,  1741,  1765,  1789,  1814,  1838,  1862,  1885,  1909,  1933,  1957,
    1992,  2027,  2061,  2096,  2130,  2165,  2199,  2233,  2267,  2300,  2334,
    2367,  2400,  2434,  2467,  2499,  2532,  2575,  2618,  2661,  2704,  2746,
    2788,  2830,  2872,  2913,  2954,  2995,  3036,  3076,  3127,  3177,  3226,
    3275,  3324,  3373,  3421,  3469,  3517,  3565,  3621,  3677,  3733,  3788,
    3843,  3897,  3951,  4005,  4058,  4119,  4181,  4241,  4301,  4361,  4420,
    4479,  4546,  4612,  4677,  4742,  4807,  4871,  4942,  5013,  5083,  5153,
    5222,  5291,  5367,  5442,  5517,  5591,  5665,  5745,  5825,  5905,  5984,
    6063,  6149,  6234,  6319,  6404,  6495,  6587,  6678,  6769,  6867,  6966,
    7064,  7163,  7269,  7376,  7483,  7599,  7715,  7832,  7958,  8085,  8214,
    8352,  8492,  8635,  8788,  8945,  9104,  9275,  9450,  9639,  9832,  10031,
    10245, 10465, 10702, 10946, 11210, 11482, 11776, 12081, 12409, 12750, 13118,
    13501, 13913, 14343, 14807, 15290, 15812, 16356, 16943, 17575, 18237, 18949,
    19718, 20521, 21387,
];

#[rustfmt::skip]
pub static AC_QLOOKUP_12: [i16; 256] = [
    4,     13,    19,    27,    35,    44,    54,    64,    75,    87,    99,
    112,   126,   139,   154,   168,   183,   199,   214,   230,   247,   263,
    280,   297,   314,   331,   349,   366,   384,   402,   420,   438,   456,
    475,   493,   511,   530,   548,   567,   586,   604,   623,   642,   660,
    679,   698,   716,   735,   753,   772,   791,   809,   828,   846,   865,
    884,   902,   920,   939,   957,   976,   994,   1012,  1030,  1049,  1067,
    1085,  1103,  1121,  1139,  1157,  1175,  1193,  1211,  1229,  1246,  1264,
    1282,  1299,  1317,  1335,  1352,  1370,  1387,  1405,  1422,  1440,  1457,
    1474,  1491,  1509,  1526,  1543,  1560,  1577,  1595,  1627,  1660,  1693,
    1725,  1758,  1791,  1824,  1856,  1889,  1922,  1954,  1987,  2020,  2052,
    2085,  2118,  2150,  2183,  2216,  2248,  2281,  2313,  2346,  2378,  2411,
    2459,  2508,  2556,  2605,  2653,  2701,  2750,  2798,  2847,  2895,  2943,
    2992,  3040,  3088,  3137,  3185,  3234,  3298,  3362,  3426,  3491,  3555,
    3619,  3684,  3748,  3812,  3876,  3941,  4005,  4069,  4149,  4230,  4310,
    4390,  4470,  4550,  4631,  4711,  4791,  4871,  4967,  5064,  5160,  5256,
    5352,  5448,  5544,  5641,  5737,  5849,  5961,  6073,  6185,  6297,  6410,
    6522,  6650,  6778,  6906,  7034,  7162,  7290,  7435,  7579,  7723,  7867,
    8011,  8155,  8315,  8475,  8635,  8795,  8956,  9132,  9308,  9484,  9660,
    9836,  10028, 10220, 10412, 10604, 10812, 11020, 11228, 11437, 11661, 11885,
    12109, 12333, 12573, 12813, 13053, 13309, 13565, 13821, 14093, 14365, 14637,
    14925, 15213, 15502, 15806, 16110, 16414, 16734, 17054, 17390, 17726, 18062,
    18414, 18766, 19134, 19502, 19886, 20270, 20670, 21070, 21486, 21902, 22334,
    22766, 23214, 23662, 24126, 24590, 25070, 25551, 26047, 26559, 27071, 27599,
    28143, 28687, 29247,
];

#[cfg(test)]
mod tests {
    use super::{AC_QLOOKUP_12, DC_QLOOKUP_12};

    #[test]
    fn tables_are_monotonic_and_match_av1_spec_endpoints() {
        assert_eq!(DC_QLOOKUP_12[0], 4);
        assert_eq!(DC_QLOOKUP_12[1], 12);
        assert_eq!(DC_QLOOKUP_12[128], 2233);
        assert_eq!(DC_QLOOKUP_12[255], 21387);
        assert_eq!(AC_QLOOKUP_12[0], 4);
        assert_eq!(AC_QLOOKUP_12[1], 13);
        assert_eq!(AC_QLOOKUP_12[128], 2798);
        assert_eq!(AC_QLOOKUP_12[255], 29247);
        for i in 1..256 {
            assert!(DC_QLOOKUP_12[i] > DC_QLOOKUP_12[i - 1]);
            assert!(AC_QLOOKUP_12[i] > AC_QLOOKUP_12[i - 1]);
            assert!(AC_QLOOKUP_12[i] >= DC_QLOOKUP_12[i]);
        }
    }

    #[test]
    fn bd12_fwd_inv_transforms_all_sizes_and_types_extreme_full_swing() {
        use crate::fwd_txfm::fwht4x4;
        use crate::fwd_txfm_pf::tx_size_dims;
        use crate::inv_txfm::{highbd_iwht4x4_16_add, iadst4};
        use crate::txfm_dispatch::{fwd_txfm2d_dispatch_bd, inv_txfm2d_dispatch_bd};
        use alloc::vec;
        use svtav1_types::transform::{TxSize, TxType};

        // Direct worst-case iadst4 at 20-bit row range ([-524_288, +524_287]):
        // previously overflowed i32 on s0 + s3 = 2.68e9.
        let mut out4 = [0i32; 4];
        iadst4(&[524_287, 524_287, 524_287, 524_287], &mut out4, 20);
        assert!(out4.iter().all(|&v| v > 0));
        iadst4(&[-524_288, -524_288, -524_288, -524_288], &mut out4, 20);
        assert!(out4.iter().all(|&v| v < 0));

        // 12-bit WHT lossless exact round-trip at extreme 0/4095 checkerboard.
        let mut pred = [0u16; 16];
        let mut src = [0u16; 16];
        let mut res = [0i16; 16];
        for i in 0..16 {
            pred[i] = if i % 2 == 0 { 0 } else { 4095 };
            src[i] = if i % 2 == 0 { 4095 } else { 0 };
            res[i] = src[i] as i16 - pred[i] as i16;
        }
        let mut wht = [0i32; 16];
        fwht4x4(&res, &mut wht, 4);
        let mut coeffs = [0i32; 16];
        for r in 0..4 {
            for c in 0..4 {
                coeffs[c * 4 + r] = wht[r * 4 + c];
            }
        }
        let mut recon = [0u16; 16];
        highbd_iwht4x4_16_add(&coeffs, &pred, 4, &mut recon, 4, 12);
        assert_eq!(recon, src);

        let all_sizes = [
            TxSize::Tx4x4,
            TxSize::Tx8x8,
            TxSize::Tx16x16,
            TxSize::Tx32x32,
            TxSize::Tx64x64,
            TxSize::Tx4x8,
            TxSize::Tx8x4,
            TxSize::Tx8x16,
            TxSize::Tx16x8,
            TxSize::Tx16x32,
            TxSize::Tx32x16,
            TxSize::Tx32x64,
            TxSize::Tx64x32,
            TxSize::Tx4x16,
            TxSize::Tx16x4,
            TxSize::Tx8x32,
            TxSize::Tx32x8,
            TxSize::Tx16x64,
            TxSize::Tx64x16,
        ];
        let all_types = [
            TxType::DctDct,
            TxType::AdstDct,
            TxType::DctAdst,
            TxType::AdstAdst,
            TxType::FlipAdstDct,
            TxType::DctFlipAdst,
            TxType::FlipAdstFlipAdst,
            TxType::AdstFlipAdst,
            TxType::FlipAdstAdst,
            TxType::Idtx,
            TxType::VDct,
            TxType::HDct,
            TxType::VAdst,
            TxType::HAdst,
            TxType::VFlipAdst,
            TxType::HFlipAdst,
        ];

        for tx_size in all_sizes {
            let (w, h) = tx_size_dims(tx_size);
            let n = w * h;
            let input_const = vec![4095i16; n];
            let input_alt: alloc::vec::Vec<i16> = (0..n)
                .map(|i| {
                    if ((i / w) ^ (i % w)) & 1 == 0 {
                        4095
                    } else {
                        -4095
                    }
                })
                .collect();
            for tx_type in all_types {
                let mut coeffs = vec![0i32; n];
                let ok_fwd =
                    fwd_txfm2d_dispatch_bd(&input_const, &mut coeffs, w, tx_size, tx_type, 12);
                if !ok_fwd {
                    continue;
                }
                let mut inv = vec![0i32; n];
                let ok_inv = inv_txfm2d_dispatch_bd(&coeffs, &mut inv, w, tx_size, tx_type, 12);
                assert!(ok_inv, "inv failed for {tx_size:?} {tx_type:?}");
                // Constant 4095 input must reconstruct near 4095 (zero wrap-around).
                // On 64-dim sizes AV1 truncates coefficients outside the top-left 32x32,
                // so only DCT_DCT (all energy in DC) reconstructs the full block.
                if (w <= 32 && h <= 32) || tx_type == TxType::DctDct {
                    let max_err = inv.iter().map(|&v| (v - 4095).abs()).max().unwrap();
                    assert!(
                        max_err <= 8,
                        "{tx_size:?} {tx_type:?} const-4095 max_err={max_err}"
                    );
                }

                // Alternating ±4095 input must not panic or wrap in either pass.
                assert!(fwd_txfm2d_dispatch_bd(
                    &input_alt,
                    &mut coeffs,
                    w,
                    tx_size,
                    tx_type,
                    12
                ));
                assert!(inv_txfm2d_dispatch_bd(
                    &coeffs, &mut inv, w, tx_size, tx_type, 12
                ));
                if w <= 32 && h <= 32 {
                    let max_err_alt = inv
                        .iter()
                        .zip(&input_alt)
                        .map(|(&v, &s)| (v - i32::from(s)).abs())
                        .max()
                        .unwrap();
                    assert!(
                        max_err_alt <= 8,
                        "{tx_size:?} {tx_type:?} alt-4095 max_err={max_err_alt}"
                    );
                }
            }
        }
    }

    #[test]
    fn bd12_highbd_hadamard_4x4_matches_bd10_and_handles_wide_inputs() {
        use crate::hadamard::{aom_hadamard_4x4, aom_highbd_hadamard_4x4};

        let mut block10 = [0i16; 16];
        for (i, v) in block10.iter_mut().enumerate() {
            *v = ((i as i16 * 137) % 1023) - 511;
        }
        let mut c_std = [0i32; 16];
        let mut c_hbd = [0i32; 16];
        aom_hadamard_4x4(&block10, 4, &mut c_std);
        aom_highbd_hadamard_4x4(&block10, 4, &mut c_hbd);
        assert_eq!(c_std, c_hbd);

        // Extreme ±4095 and beyond-i16-pass2 (±16384) inputs must not overflow.
        let extreme12 = [4095i16; 16];
        aom_highbd_hadamard_4x4(&extreme12, 4, &mut c_hbd);
        assert_eq!(c_hbd[0], 4 * 4095);
        assert!(c_hbd[1..].iter().all(|&v| v == 0));

        let ultra = [16384i16; 16];
        aom_highbd_hadamard_4x4(&ultra, 4, &mut c_hbd);
        assert_eq!(c_hbd[0], 65536);
    }

    #[test]
    fn bd12_wiener_convolve_rebalances_shifts_and_preserves_identity() {
        use crate::restoration::wiener_convolve_add_src_hbd;
        use alloc::vec;

        let (w, h) = (16usize, 16usize);
        let stride = w + 8;
        let mut src = vec![0u16; (h + 8) * stride];
        for y in 0..h + 8 {
            for x in 0..stride {
                src[y * stride + x] = match (x + y) % 4 {
                    0 => 0,
                    1 => 4095,
                    2 => 2048,
                    _ => ((x * 257 + y * 509) % 4096) as u16,
                };
            }
        }
        let origin = 3 * stride + 3;
        let mut dst = vec![0u16; (h + 8) * stride];
        let identity = [0i16, 0, 0, 0, 0, 0, 0, 0];
        wiener_convolve_add_src_hbd(
            &src, origin, stride, &mut dst, origin, stride, &identity, &identity, w, h, 12,
        );
        for y in 0..h {
            for x in 0..w {
                assert_eq!(
                    dst[origin + y * stride + x],
                    src[origin + y * stride + x],
                    "bd12 identity wiener mismatch at ({x},{y})"
                );
            }
        }

        // Non-trivial symmetric Wiener taps (sum = 0, center += 128 via add_src).
        let taps = [3i16, -7, 15, -22, 15, -7, 3, 0];
        wiener_convolve_add_src_hbd(
            &src, origin, stride, &mut dst, origin, stride, &taps, &taps, w, h, 12,
        );
        assert!(dst.iter().all(|&p| p <= 4095));
    }
}
