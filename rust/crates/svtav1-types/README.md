# zenav1-svt-types

Core AV1 block, transform, motion, color/chroma, and error types for [`zenav1-svt`](https://crates.io/crates/zenav1-svt) (`#![forbid(unsafe_code)]`, `no_std + alloc`).

Most users should depend on [`zenav1-svt`](https://crates.io/crates/zenav1-svt) directly rather than this internal workspace crate.

## Features

- `default` (`[]`): `no_std + alloc`
- `std`: enables `zenpixels/std`
- `fallible-alloc`: switches `try_vec!` allocations to `try_reserve`-based fallible paths

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
