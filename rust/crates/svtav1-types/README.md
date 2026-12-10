# zenav1-svt-types

This is an internal implementation crate of `zenav1-svt` with no semver
stability guarantee. Depend on [`zenav1-svt`](https://crates.io/crates/zenav1-svt)
for the supported API.

This crate defines the core AV1 data and error types used by
[`zenav1-svt`](https://crates.io/crates/zenav1-svt).

## Features

- `default` (`[]`): `no_std + alloc`
- `std`: enables `zenpixels/std`
- `fallible-alloc`: switches `try_vec!` allocations to `try_reserve`-based fallible paths

## Production Supply Chain

`zenpixels` provides color information. `enough` provides cancellation
reasons, and `whereat` attaches source locations to encoding errors.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
