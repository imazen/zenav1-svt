# zenav1-svt

Safe Rust (`#![forbid(unsafe_code)]`) port of SVT-AV1 v4.3.1 (plus opt-in SVT-AV1-HDR "Ratchet" v4.3.1), exposing high-level AV1 still, `zenpixels 0.5` planar/pixel, and optional AVIF animated container encoding (`svtav1`).

## Features

- **`default` (`["std"]`)**: raw AV1 OBU encoding (`AvifEncoder::encode_yuv420`, `encode_yuv420_strided`, `encode_yuv444`, `encode_y8`, `encode_planar`, plus `svtav1::pipeline::EncodePipeline`).
- **`avif-container`**: ISO-BMFF AVIF container muxing (`encode_animation_yuv420`, `encode_animation_planar`, `encode_rgba_animation`, `encode_pixels_animation`) via `zenavif-serialize` (currently pinned to `zenavif-serialize 0.2.0` via git until published to crates.io; default raw-AV1 builds and `zenav1-svt-{types,dsp,encoder}` have no git dependencies).
- **`fallible-alloc`**: returns `EncodeError` instead of aborting on large plane/frame OOM.

## Quick start

```rust,no_run
use svtav1::avif::{AvifEncoder, SvtReference};

let w = 64u32;
let h = 64u32;
let y = vec![128u8; (w * h) as usize];
let uv = vec![128u8; ((w / 2) * (h / 2)) as usize];

let av1_obu = AvifEncoder::new()
    .with_quality(75.0)
    .with_speed(6)
    .with_reference(SvtReference::Mainline431)
    .encode_yuv420(&y, &uv, &uv, w, h, w)?;
# Ok::<(), svtav1::avif::EncodeError>(())
```

For `zenpixels::PlanarView` stills (monochrome, 8/10-bit 4:2:0, 8/10-bit Ratchet 4:4:4, and RGB Identity), use `AvifEncoder::encode_planar(&view)`.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
