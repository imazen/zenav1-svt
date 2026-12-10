# zenav1-svt-encoder

This crate implements the AV1 encoding pipeline behind
[`zenav1-svt`](https://crates.io/crates/zenav1-svt). It includes mode
decision, entropy coding, and rate control.

Application callers should generally use the high-level [`zenav1-svt`](https://crates.io/crates/zenav1-svt) crate (`svtav1::avif::AvifEncoder`), or reach `svtav1_encoder::pipeline::EncodePipeline` for raw planar / `zenpixels::PlanarView` encoding and C-parity reference selection.

## Features

- `default` (`["std", "avx512"]`)
- `std`: enables `std` support and multi-threaded wave/tile scheduling
- `avx512`: compiles runtime-dispatched AVX-512 kernels alongside AVX2/NEON/WASM128/scalar
- `fallible-alloc`: turns major plane/frame allocations into `EncodeError::AllocFailed`

## Production Supply Chain

The pipeline uses the workspace's DSP and types crates, `zenpixels` for
input views, and `archmage` and `magetypes` for safe SIMD operations.
`enough` and `almost-enough` carry cancellation and `whereat` attaches
error locations. `bytemuck` handles checked byte conversions, and
`smallvec` keeps small temporary buffers on the stack. The C reference
crate is a development dependency.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
