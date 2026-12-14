# zenav1-svt

zenav1-svt encodes AV1 still images, animations, and video. It is a Rust port
of the SVT-AV1 encoder.

## Features

- **`default` (`["std", "avx512"]`)**: raw AV1 OBU encoding through `AvifEncoder`, with runtime SIMD dispatch.
- **`std`**: compatibility flag. `zenav1-svt` always enables `std` (threading
  and timeouts remain available even with `default-features = false`). Among
  the internal crates, `zenav1-svt-types` is `no_std + alloc` (verified on
  `thumbv7em-none-eabihf`), `zenav1-svt-encoder` gates threading and
  `EncodePipeline::with_timeout` behind its `std` feature, and both
  `zenav1-svt-dsp` and `zenav1-svt-encoder` still pull `std` transitively via
  `archmage`/`magetypes` defaults and `f32`/`f64` math.
- **`avif-container`**: still and animated AVIF container output, including `encode_rgba` and `encode_pixels` via `zenavif-serialize`.
- **`__expert`**: exposes the raw frame-by-frame pipeline without a semver stability guarantee.
- **`zencodec`**: apply shared `EncodeParams` from zencodec 0.2 to `AvifEncoder` and inspect the resolved `OperatingPoint` for a raw still.
- **`fallible-alloc`**: returns `EncodeError` instead of aborting on large plane/frame OOM.

## Quick start

```rust,no_run
use zenav1_svt::avif::{AvifEncoder, SvtReference};

let w = 64u32;
let h = 64u32;
let y = vec![128u8; (w * h) as usize];
let uv = vec![128u8; ((w / 2) * (h / 2)) as usize];

let av1_obu = AvifEncoder::new()
    .with_quality(75.0)
    .with_speed(6)
    .with_reference(SvtReference::Mainline431)
    .encode_yuv420(&y, &uv, &uv, w, h, w)?;
# Ok::<(), zenav1_svt::At<zenav1_svt::avif::EncodeError>>(())
```

For `zenpixels 0.6` planar stills, use `AvifEncoder::encode_planar(&view)`.
It accepts monochrome, 8/10-bit 4:2:0, 8-bit 4:4:4, and 10-bit Ratchet
4:4:4 with the corresponding encoder settings. Use full-range 4:4:4 and
the identity matrix for planar RGB. Strided views borrow input planes.
For 4:2:0, planar views can signal left or top-left chroma siting in AV1.
Banded planes are packed before encoding. With `avif-container`, use
`encode_rgba` for tight RGBA8 or `encode_pixels` for a packed view to write
a complete AVIF still with optional lossless alpha. Use `encode_planar_with_stop`, `encode_pixels_with_stop`,
`encode_planar_with_pulse`, or `encode_pixels_with_pulse` to poll a borrowed
cancellation source or `how_far::Pulse`.

## Shared still parameters

With the `zencodec` feature enabled, resolve quality and effort alongside native SVT options before encoding.

| Input | How it resolves |
|---|---|
| Reference, tune, bit depth, subsampling | Use the encoder template unless the SVT custom options provide a value. |
| Effort and native preset | Fixed and adaptive effort map to the existing still presets. Integer effort uses the native preset scale, capped at M9. If effort and an explicit preset resolve to different presets, the conflict policy decides which to use or rejects the request. |
| Fidelity | Accept lossless or SVT quality. Lossless requires source-preserving settings. An explicit lossy quality that maps to QP 0 requires `SnapToSupported`. |
| Decode complexity, alpha, streaming | Decode complexity maps to `FastDecode` (`Normal`, `Fast`, `Fastest`), and `supported_decode_complexities()` lists the supported tiers. Raw stills carry one image without alpha and encode a complete frame. The operating point records accepted snaps and ignored hints. |

```rust,no_run
use zenav1_svt::{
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
`with_fast_decode`, `with_sharpness`, `with_qm`, and `with_variance_boost`
configure the selected reference's tuning and filter policy. Use
`with_film_grain` for supported 4:2:0
encodes. The encoder validates the combined settings, including lossless
restrictions.

For animation, use `encode_animation_planar` with matching 8/10-bit
4:2:0 or monochrome views. `AnimationOptions::with_keyframes` sets the keyframe
interval. Use the raw pipeline for video and random-access GOPs. Its
`RcConfig::aq_mode` controls TPL-based AQ, which is distinct from still
variance boost.

## Production Supply Chain

The facade uses the workspace's types, DSP, and encoder crates,
`zenpixels` for pixel views, `whereat` for error frames, and `enough`,
`almost-enough`, and `how-far` for cancellation and progress pulses. The implementation uses `bytemuck`
for typed slice casts, `smallvec` for inline buffers, `spin` for
synchronization, and `safe_unaligned_simd` for SIMD loads and stores.
The `archmage` and `magetypes` SIMD APIs are internal. `zencodec` and
`zenavif-serialize` are optional. The serializer uses `arrayvec` for
fixed-capacity buffers. Independent C oracles and third-party parsers and
decoders are development dependencies.

## License

Dual-licensed under `AGPL-3.0-only` OR `LicenseRef-Imazen-Commercial` (permissive commercial licenses start at $1 based on revenue/headcount at [imazen.io](https://www.imazen.io)).
