# zenav1-svt-types

This crate defines the core AV1 data and error types used by
[`zenav1-svt`](https://crates.io/crates/zenav1-svt).

Most users should depend on [`zenav1-svt`](https://crates.io/crates/zenav1-svt) directly rather than this internal workspace crate.

## Features

- `default` (`[]`): `no_std + alloc`
- `std`: enables `zenpixels/std`
- `fallible-alloc`: switches `try_vec!` allocations to `try_reserve`-based fallible paths

## Production Supply Chain

`zenpixels` provides color information. `enough` provides cancellation
reasons, and `whereat` attaches source locations to encoding errors.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
