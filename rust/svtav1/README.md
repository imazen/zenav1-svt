# zenav1-svt

Safe Rust (`#![forbid(unsafe_code)]`) port of SVT-AV1 v4.3.1 (plus opt-in SVT-AV1-HDR "Ratchet" v4.3.1), exposing high-level AV1 still, `zenpixels 0.5` planar/pixel, and optional AVIF animated container encoding (`svtav1`).

## Features

- **`default` (`["std"]`)**: raw AV1 OBU encoding (`AvifEncoder::encode_yuv420`, `encode_yuv420_strided`, `encode_yuv444`, `encode_y8`, `encode_planar`, plus `svtav1::pipeline::EncodePipeline`).
- **`avif-container`**: ISO-BMFF AVIF container muxing (`encode_animation_yuv420`, `encode_animation_planar`, `encode_rgba_animation`, `encode_pixels_animation`) via `zenavif-serialize` (currently pinned to `zenavif-serialize 0.2.0` via git until published to crates.io).
- **`zencodec`**: apply shared `EncodeParams` to `AvifEncoder` and inspect the resolved `OperatingPoint` for a raw still. The optional integration tracks the prerelease zencodec 0.2 API.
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

## Shared still parameters

With the `zencodec` feature enabled, resolve quality and effort alongside native SVT options before encoding.

| Input | How it resolves |
|---|---|
| Reference, tune, bit depth, subsampling | Use the encoder template unless the SVT custom options provide a value. |
| Effort and native preset | Fixed and adaptive effort map to the existing still presets. Integer effort uses the native preset scale, capped at M9. If effort and an explicit preset resolve to different presets, the conflict policy decides which to use or rejects the request. |
| Fidelity | Accept lossless or SVT quality. Lossless requires source-preserving settings. An explicit lossy quality that maps to QP 0 requires `SnapToSupported`. |
| Decode complexity, alpha, streaming | Raw stills use normal decode complexity. Faster tiers require `SnapToSupported`. Raw stills carry one image without alpha and encode a complete frame. The operating point records accepted snaps and ignored hints. |

```rust,no_run
use svtav1::{
    avif::{AvifEncoder, StillInputFormat, SvtEncodeParams, SvtReference},
    zencodec::{encode::{Effort, EncodeParams, Fidelity}, estimate::ImageCharacteristics},
    zenpixels::PixelFormat,
};

let image = ImageCharacteristics::new(64, 64, PixelFormat::GRAY8_SRGB);
let request = EncodeParams::new()
    .with_fidelity(Fidelity::codec_quality(75.0))
    .with_effort(Effort::Fixed(0.5))
    .with_custom(SvtEncodeParams::new().with_reference(SvtReference::Ratchet));
let (encoder, point) =
    AvifEncoder::new().try_with_params(&request, &image, StillInputFormat::Monochrome)?;
assert_eq!(point.effective_native_effort(), Some(4));
let encoded = encoder.encode_y8(&[128; 64 * 64], 64, 64, 64)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

This repository applies the zenpixels patch across its workspace. Downstream
workspace roots enabling the zencodec feature need the same patch until its
prerelease pixel APIs reach crates.io.

```toml
[patch.crates-io]
zenpixels = { git = "https://github.com/imazen/zenpixels", rev = "08f3753ff9a776c84a38269a6b750316946c6d14" }
```

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
