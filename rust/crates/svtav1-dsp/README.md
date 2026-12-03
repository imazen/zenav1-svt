# zenav1-svt-dsp

Safe Rust (`#![forbid(unsafe_code)]`, `no_std + alloc`) AV1 transforms, intra/inter prediction, loop filters (deblocking, CDEF, Wiener/self-guided restoration), and SIMD kernels (`x86_64` AVX2/AVX-512, `aarch64` NEON, `wasm32` SIMD128) for [`zenav1-svt`](https://crates.io/crates/zenav1-svt).

Most users should depend on [`zenav1-svt`](https://crates.io/crates/zenav1-svt) directly.

## Features

- `default` (`["avx512"]`): compiles runtime-detected AVX-512 (`X64V4Token`) kernels alongside AVX2/NEON/WASM128/scalar fallbacks
- `std`: forwards `zenav1-svt-types/std`

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
