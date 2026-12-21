//! Safe Rust AV1 encoder — algorithm-for-algorithm port of SVT-AV1.
//!
//! Still pictures are byte-identical to the named C oracle across a broad
//! tested envelope; video encodes in a measured envelope verified against a
//! decoder rather than against C's bytes. The README's support table has the
//! gate behind every claim, and configurations outside the envelope are
//! refused with the measurement in the refusal text, never approximated.
//!
//! Use [`avif::AvifEncoder`] for raw AV1 stills and, with `avif-container`,
//! for still and animated AVIF files.
//!
//! ```no_run
//! use zenav1_svt::avif::AvifEncoder;
//!
//! let y = vec![128; 64 * 64];
//! let uv = vec![128; 32 * 32];
//! let obu = AvifEncoder::new().encode_yuv420(&y, &uv, &uv, 64, 64, 64)?;
//! assert!(!obu.data().is_empty());
//! # Ok::<(), whereat::At<zenav1_svt::avif::EncodeError>>(())
//! ```
//!
//! The `__expert` feature exposes the raw frame-by-frame pipeline and internal
//! implementation crates for callers who need control over the GOP.
//!
//! # Safety
//!
//! This crate uses `#![forbid(unsafe_code)]` — it is fully safe Rust.
//! SIMD acceleration is provided through the `archmage` crate's
//! safe intrinsics API.
#![forbid(unsafe_code)]

whereat::define_at_crate_info!();

pub use enough;
pub use how_far;
pub use whereat::At;
#[cfg(feature = "zencodec")]
pub use zencodec;
pub use zenpixels;
#[cfg(feature = "zenpsy")]
pub use zenpsy_api;

pub mod avif;
pub mod policy;
/// Perceptual RDO via `zenpsy-api` dependency injection (feature `zenpsy`).
#[cfg(feature = "zenpsy")]
pub mod psy_rdo;
/// RGBA / packed pixel convenience: decoded pixels in, still or animated AVIF out.
#[cfg(feature = "avif-container")]
pub mod rgba;

/// The raw-OBU encode API: the pipeline and the types its signatures take.
#[cfg(feature = "__expert")]
pub mod pipeline {
    pub use svtav1_encoder::entropy::obu::{
        ColorDescription, FilmGrainParams, compute_seq_level_idx,
    };
    pub use svtav1_encoder::film_grain_config::FilmGrainConfig;
    pub use svtav1_encoder::fork_config::ForkConfig;
    pub use svtav1_encoder::hdr_mode::{HdrForkConfig, SvtHdrMode};
    pub use svtav1_encoder::pipeline::{EncodePipeline, FastDecode, MetadataType, OwnedMetadata};
    pub use svtav1_encoder::rate_control::{RcConfig, RcMode};
    pub use svtav1_encoder::reference::SvtReference;
    pub use svtav1_types::chroma::ChromaFormat;
    pub use svtav1_types::{EncodeError, EncodeResult};
    pub use zenpixels::{
        BitPacking, ChromaSiting, Cicp, MatrixCoefficients, PixelView, PlanarView, PlaneFormat,
        PlaneRole, PlaneView, SampleStride, SampleType, SignalRange,
    };
}

#[cfg(feature = "__expert")]
pub use svtav1_dsp as dsp;
#[cfg(feature = "__expert")]
pub use svtav1_encoder as encoder;
#[cfg(feature = "__expert")]
pub use svtav1_encoder::entropy;
#[cfg(feature = "__expert")]
pub use svtav1_types as types;
#[cfg(feature = "__expert")]
pub use svtav1_types::tables;
