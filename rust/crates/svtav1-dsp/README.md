# zenav1-svt-dsp

This is an internal implementation crate of `zenav1-svt` with no semver
stability guarantee. Depend on [`zenav1-svt`](https://crates.io/crates/zenav1-svt)
for the supported API.

This crate provides AV1 transforms, prediction, and loop filters for
[`zenav1-svt`](https://crates.io/crates/zenav1-svt).

## Features

- `default` (`["avx512"]`): compiles runtime-detected AVX-512 (`X64V4Token`) kernels alongside AVX2/NEON/WASM128/scalar fallbacks
- `std`: forwards `zenav1-svt-types/std`

## Production Supply Chain

The kernels use `zenav1-svt-types` for codec types and tables, and
`archmage` and `magetypes` for safe SIMD dispatch and operations.
The C reference crate is a development dependency.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
