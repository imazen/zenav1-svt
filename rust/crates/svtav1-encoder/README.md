# zenav1-svt-encoder

Safe Rust (`#![forbid(unsafe_code)]`, `no_std + alloc`) AV1 encoding pipeline, mode decision, entropy coding, and rate control ported algorithm-for-algorithm from SVT-AV1 v4.3.1 (plus opt-in SVT-AV1-HDR "Ratchet" v4.3.1), backing [`zenav1-svt`](https://crates.io/crates/zenav1-svt).

Application callers should generally use the high-level [`zenav1-svt`](https://crates.io/crates/zenav1-svt) crate (`svtav1::avif::AvifEncoder`), or reach `svtav1_encoder::pipeline::EncodePipeline` for raw planar / `zenpixels::PlanarView` encoding and C-parity reference selection.

## Features

- `default` (`["std", "avx512"]`)
- `std`: enables `std` support and multi-threaded wave/tile scheduling
- `avx512`: compiles runtime-dispatched AVX-512 kernels alongside AVX2/NEON/WASM128/scalar
- `fallible-alloc`: turns major plane/frame allocations into `EncodeError::AllocFailed`

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
