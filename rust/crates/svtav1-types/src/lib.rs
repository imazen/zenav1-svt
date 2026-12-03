//! Core data structures, constants, and enums for the SVT-AV1 Rust port.
//!
//! This crate contains all AV1 bitstream types, encoder-internal types,
//! and constants. No runtime code — just type definitions and const data.
//!
//! All types are ported from SVT-AV1's `definitions.h`, `mv.h`,
//! `block_structures.h`, and `av1_structs.h`.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod alloc_util;
pub mod bitstream;
pub mod block;
pub mod block_mode;
pub mod chroma;
pub mod constants;
pub mod error;
pub mod frame;
pub mod interp;
pub mod math;
pub mod metadata;
pub mod motion;
pub mod partition;
pub mod prediction;
pub mod quantization;
pub mod reference;
pub mod restoration;
pub mod segmentation;
pub mod tables;
pub mod transform;

pub use error::{EncodeError, EncodeResult};
pub use metadata::MetadataType;
