# zenav1-svt

zenav1-svt encodes AV1 still images, animations, and video. It is a Rust port
of the SVT-AV1 encoder.

## Features

- **`default` (`["std", "avx512"]`)**: raw AV1 OBU encoding through `AvifEncoder` and `svtav1::pipeline::EncodePipeline`, with runtime SIMD dispatch.
- **`avif-container`**: ISO-BMFF AVIF container muxing (`encode_animation_yuv420`, `encode_animation_planar`, `encode_rgba_animation`, `encode_pixels_animation`) via `zenavif-serialize` (currently pinned to `zenavif-serialize 0.2.0` via git until published to crates.io).
- **`zencodec`**: apply shared `EncodeParams` from zencodec 0.2 to `AvifEncoder` and inspect the resolved `OperatingPoint` for a raw still.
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

For `zenpixels 0.6` planar stills, use `AvifEncoder::encode_planar(&view)`.
It accepts monochrome, 8/10-bit 4:2:0, 8-bit 4:4:4, and 10-bit Ratchet
4:4:4 with the corresponding encoder settings. Use full-range 4:4:4 and
the identity matrix for planar RGB. Strided views borrow input planes.
Banded planes are packed before encoding.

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

## Still and animation tuning

Use `Speed::Avif` for the 1–10 AVIF scale, `Speed::Preset` for an exact
SVT preset, or `Speed::Effort` for normalized still effort. `with_tune`,
`with_sharpness`, `with_qm`, and `with_variance_boost` configure the
selected reference's tuning. Use `with_film_grain` for supported 4:2:0
encodes. The encoder validates the combined settings, including lossless
restrictions.

For animation, use `encode_animation_planar` with matching 8/10-bit
4:2:0 or monochrome views. `AnimationOptions::keyframes` sets the keyframe
interval. Use the raw pipeline for video and random-access GOPs. Its
`RcConfig::aq_mode` controls TPL-based AQ, which is distinct from still
variance boost.

## Production Supply Chain

The facade uses the workspace's types, DSP, and encoder crates,
`zenpixels` for pixel views, and `enough` and `almost-enough` for
cancellation. `zencodec` and `zenavif-serialize` are optional. The latter
uses `arrayvec` for fixed-capacity buffers. Independent C oracles and
third-party parsers and decoders are development dependencies.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
