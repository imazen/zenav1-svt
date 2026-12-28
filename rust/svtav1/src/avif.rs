//! AVIF encoding backend for zenavif integration.
//!
//! Provides a builder-pattern API compatible with zenavif's encoder backend
//! interface, allowing zenav1-svt to be used as an AV1 encoder for still
//! images (instead of or alongside zenrav1e).
//!
//! # Usage
//!
//! ```
//! use zenav1_svt::avif::AvifEncoder;
//!
//! let encoder = AvifEncoder::new()
//!     .with_quality(80.0)
//!     .with_speed(6);
//!
//! // Encode a 16x16 grayscale image
//! let pixels = vec![128u8; 16 * 16];
//! let result = encoder.encode_y8(&pixels, 16, 16, 16).unwrap();
//! assert!(!result.data().is_empty());
//! ```

/// Animated AVIF container encoding (requires Rust 1.93).
#[cfg(feature = "avif-container")]
#[path = "animation.rs"]
pub mod animation;

use crate::At;
pub use crate::policy::{Effort, EncodingPolicy, Speed, StillSuitability};
/// `__expert`: fixed per-plane chroma delta-q; see
/// [`AvifEncoder::with_chroma_q_override`].
#[cfg(feature = "__expert")]
pub use svtav1_encoder::chroma_q::ChromaQOverride;
/// Explicit, uncalibrated Zen experiments for the region beyond native −1.
pub use svtav1_encoder::enhancements::{ZenEnhancement, ZenEnhancements};
/// C film-grain estimation and synthesis configuration accepted by [`AvifEncoder::with_film_grain`].
pub use svtav1_encoder::film_grain_config::FilmGrainConfig;
pub use svtav1_encoder::fork_config::ForkConfig;
pub use svtav1_encoder::pipeline::FastDecode;
/// Raw AV1 metadata OBU payload kind accepted by [`AvifEncoder::with_metadata`].
pub use svtav1_encoder::pipeline::MetadataType;
/// Pinned C source identity, separate from speed and policy.
pub use svtav1_encoder::reference::SvtReference;
/// Checked C preset domain, including research -1.
pub use svtav1_encoder::speed_config::NativePreset;
/// C `--tune` bundles (`--tune 0..=6`) for the still/allintra path.
pub use svtav1_encoder::tune::SvtTune;

/// Chroma subsampling format for AVIF encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChromaSubsampling {
    /// 4:2:0 subsampling (most common for AVIF).
    Yuv420,
    /// 4:4:4 no subsampling (higher quality chroma).
    Yuv444,
}

impl From<ChromaSubsampling> for zenpixels::ChromaSubsampling {
    #[inline]
    fn from(cs: ChromaSubsampling) -> Self {
        match cs {
            ChromaSubsampling::Yuv420 => Self::Yuv420,
            ChromaSubsampling::Yuv444 => Self::Yuv444,
        }
    }
}

impl TryFrom<zenpixels::ChromaSubsampling> for ChromaSubsampling {
    type Error = At<EncodeError>;

    fn try_from(sub: zenpixels::ChromaSubsampling) -> Result<Self, Self::Error> {
        match sub {
            zenpixels::ChromaSubsampling::Yuv420 => Ok(Self::Yuv420),
            zenpixels::ChromaSubsampling::Yuv444 => Ok(Self::Yuv444),
            _ => Err(whereat::at!(EncodeError::UnsupportedConfig(
                "only 4:2:0 and 4:4:4 ChromaSubsampling are supported on AvifEncoder \
                 (pass PlaneRole::Y monochrome directly to encode_y8/encode_planar)",
            ))),
        }
    }
}

/// Actual raw-plane input path for allocation-free support queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StillInputFormat {
    Monochrome,
    Yuv420,
    /// Full-resolution 4:4:4 color planes (8-bit Mainline/Ratchet; 10-bit Ratchet).
    Yuv444,
}

/// Encoded still image as raw AV1 OBUs.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct EncodedAvif {
    /// AV1 bitstream (OBU sequence).
    data: Vec<u8>,
    /// Image width in pixels.
    width: u32,
    /// Image height in pixels.
    height: u32,
    /// Bit depth of the encoded image.
    bit_depth: u8,
}

impl EncodedAvif {
    #[cfg(feature = "zenpsy")]
    pub(crate) fn from_parts(data: Vec<u8>, width: u32, height: u32, bit_depth: u8) -> Self {
        Self {
            data,
            width,
            height,
            bit_depth,
        }
    }

    /// Borrow the raw AV1 OBU sequence.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Consume the image and return the raw AV1 OBU sequence.
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Encoded sample depth.
    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }
}

/// Resolved search policy. Full pixel/config identity is the wrapper's concern.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ResolvedStillPolicy {
    version: u32,
    /// None preserves the legacy constructor contract.
    policy: Option<EncodingPolicy>,
    reference: SvtReference,
    requested_speed: Speed,
    requested_effort: Option<Effort>,
    native_preset: NativePreset,
    enhancements: ZenEnhancements,
    suitability: StillSuitability,
}

impl ResolvedStillPolicy {
    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn policy(&self) -> Option<EncodingPolicy> {
        self.policy
    }

    pub fn reference(&self) -> SvtReference {
        self.reference
    }

    pub fn requested_speed(&self) -> Speed {
        self.requested_speed
    }

    pub fn requested_effort(&self) -> Option<Effort> {
        self.requested_effort
    }

    pub fn native_preset(&self) -> NativePreset {
        self.native_preset
    }

    pub fn enhancements(&self) -> ZenEnhancements {
        self.enhancements
    }

    pub fn suitability(&self) -> StillSuitability {
        self.suitability
    }
}

/// Errors that can occur during AVIF encoding.
#[derive(Debug)]
#[non_exhaustive]
pub enum EncodeError {
    /// Image dimensions are invalid (zero, too large, or not aligned).
    InvalidDimensions {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
        /// The validation rule that failed.
        reason: &'static str,
    },
    /// Quality value is out of the valid range (1.0-100.0).
    InvalidQuality {
        /// Rejected quality value.
        quality: f32,
    },
    /// Effort must be finite and between 0.0 and 1.0 inclusive.
    InvalidEffort {
        /// Rejected effort value.
        value: f32,
    },
    /// An input pixel buffer or view is invalid.
    Buffer(zenpixels::BufferError),
    /// A pixel or plane layout is invalid.
    Layout(zenpixels::LayoutError),
    /// The AV1 pipeline failed.
    Pipeline(svtav1_types::EncodeError),
    /// AVIF container serialization failed.
    #[cfg(feature = "avif-container")]
    Mux(zenavif_serialize::SerializeError),
    /// The AV1 encoder did not emit a sequence header.
    #[cfg(feature = "avif-container")]
    MissingSequenceHeader,
    /// A shared encoder parameter is invalid or unsupported.
    #[cfg(feature = "zencodec")]
    Params(zencodec::encode::EncodeParamsError),
    /// A perceptual quality metric or cue model failed during `zenpsy` RDO.
    #[cfg(feature = "zenpsy")]
    Metric(zenpsy_api::MetricError),
    /// A builder knob was set that this encoder records but does not consume,
    /// where ignoring it would silently emit output the caller did not ask for.
    UnsupportedConfig(&'static str),
    /// A borrowed or owned cooperative stop fired during the call. The payload keeps
    /// `TimedOut` distinguishable from an explicit `Cancelled` — the
    /// difference between "the caller's budget expired" and "the caller
    /// aborted", which a watchdog needs to name a wedged encode.
    Cancelled(enough::StopReason),
}

impl core::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnsupportedConfig(what) => write!(f, "Unsupported configuration: {what}"),
            Self::Cancelled(reason) => write!(f, "Encode stopped: {reason}"),
            Self::InvalidDimensions {
                width,
                height,
                reason,
            } => write!(f, "Invalid image dimensions {width}x{height}: {reason}"),
            Self::InvalidQuality { quality } => {
                write!(f, "Quality must be between 1.0 and 100.0; got {quality}")
            }
            Self::InvalidEffort { value } => {
                write!(f, "Effort must be finite and in 0..=1; got {value}")
            }
            Self::Buffer(error) => error.fmt(f),
            Self::Layout(error) => error.fmt(f),
            Self::Pipeline(error) => error.fmt(f),
            #[cfg(feature = "avif-container")]
            Self::Mux(error) => error.fmt(f),
            #[cfg(feature = "avif-container")]
            Self::MissingSequenceHeader => {
                f.write_str("AV1 encoder did not emit a sequence header")
            }
            #[cfg(feature = "zencodec")]
            Self::Params(error) => error.fmt(f),
            #[cfg(feature = "zenpsy")]
            Self::Metric(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for EncodeError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Buffer(error) => Some(error),
            Self::Layout(error) => Some(error),
            Self::Pipeline(error) => Some(error),
            #[cfg(feature = "avif-container")]
            Self::Mux(error) => Some(error),
            #[cfg(feature = "zencodec")]
            Self::Params(error) => Some(error),
            #[cfg(feature = "zenpsy")]
            Self::Metric(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(feature = "avif-container")]
pub(crate) fn buffer_error(error: At<zenpixels::BufferError>) -> At<EncodeError> {
    error
        .map_error(EncodeError::Buffer)
        .at()
        .at_crate(crate::at_crate_info())
}

#[cfg(feature = "avif-container")]
pub(crate) fn mux_error(error: At<zenavif_serialize::SerializeError>) -> At<EncodeError> {
    error
        .map_error(EncodeError::Mux)
        .at()
        .at_crate(crate::at_crate_info())
}

#[cfg(feature = "zenpsy")]
pub(crate) fn metric_error(error: At<zenpsy_api::MetricError>) -> At<EncodeError> {
    if let Some(reason) = zenpsy_api::stop_reason(&error) {
        return error
            .map_error(|_| EncodeError::Cancelled(reason))
            .at()
            .at_crate(crate::at_crate_info());
    }
    error
        .map_error(EncodeError::Metric)
        .at()
        .at_crate(crate::at_crate_info())
}

/// AVIF still-image encoder using zenav1-svt as the AV1 backend.
///
/// Follows the builder pattern from zenrav1e for compatibility with
/// zenavif's encoder abstraction.
#[derive(Debug, Clone)]
pub struct AvifEncoder {
    /// Quality level (1.0-100.0). Higher = better quality, larger file.
    quality: f32,
    /// Algebraic speed/preset/effort selector (default `Speed::Avif(6)`).
    speed: Speed,
    policy: Option<EncodingPolicy>,
    reference: SvtReference,
    enhancements: ZenEnhancements,
    /// Bit depth (8 or 10).
    bit_depth: u8,
    /// Chroma subsampling format.
    /// Used when full YUV encoding with chroma-aware QP offsets is wired through.
    chroma_subsampling: ChromaSubsampling,
    /// Number of encoding threads (None = auto).
    threads: Option<usize>,
    /// Fork and mainline knobs by their C names ([`AvifEncoder::with_fork`],
    /// [`AvifEncoder::with_qm`], [`AvifEncoder::with_variance_boost`]). Unset
    /// fields keep the selected reference's own defaults (for example QM and
    /// variance boost: off under mainline, on under Ghost Robot).
    fork: ForkConfig,
    /// C `static_config.tune` (`--tune`) — the per-tune configuration
    /// bundle C applies in `svt_av1_enc_set_parameter`. Wired to
    /// `EncodePipeline::hdr.tune`; see [`AvifEncoder::with_tune`].
    tune: SvtTune,
    fast_decode: FastDecode,
    film_grain: svtav1_encoder::film_grain_config::FilmGrainConfig,
    /// Raw metadata OBUs forwarded to every encoded frame.
    metadata: Vec<svtav1_encoder::pipeline::OwnedMetadata>,
    /// Lossless encoding mode.
    lossless: bool,
    /// CICP color primaries (1=BT.709, 9=BT.2020, 12=P3).
    color_primaries: u8,
    /// CICP transfer characteristics (1=BT.709, 13=sRGB, 16=PQ, 18=HLG).
    transfer_characteristics: u8,
    /// CICP matrix coefficients (1=BT.709, 9=BT.2020, 0=Identity/RGB).
    matrix_coefficients: u8,
    /// Full range (true) or limited/studio range (false).
    full_range: bool,
    /// Cooperative cancellation token forwarded to every `EncodePipeline`
    /// this encoder builds; see [`Self::with_stop`].
    stop: Option<almost_enough::StopToken>,
    /// `__expert`: see [`Self::with_chroma_q_override`].
    #[cfg(feature = "__expert")]
    chroma_q_override: Option<ChromaQOverride>,
}

impl Default for AvifEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AvifEncoder {
    /// Create a new AVIF encoder with default settings.
    ///
    /// Defaults: quality 75, speed 6, 8-bit, YUV420, auto threads.
    pub fn new() -> Self {
        Self {
            quality: 75.0,
            speed: Speed::DEFAULT,
            policy: None,
            reference: SvtReference::Mainline431,
            enhancements: ZenEnhancements::default(),
            bit_depth: 8,
            chroma_subsampling: ChromaSubsampling::Yuv420,
            threads: None,
            // Empty: the selected reference's own defaults apply
            // (`HdrForkConfig::defaults_for`), so no hard default here can
            // silently override them.
            fork: ForkConfig::default(),
            tune: SvtTune::Psnr,
            fast_decode: FastDecode::Normal,
            film_grain: Default::default(),
            metadata: Vec::new(),
            lossless: false,
            color_primaries: 1,           // BT.709
            transfer_characteristics: 13, // sRGB
            matrix_coefficients: 1,       // BT.709
            full_range: false,
            stop: None,
            #[cfg(feature = "__expert")]
            chroma_q_override: None,
        }
    }

    /// `__expert`: replace the derived chroma delta-q with fixed per-plane
    /// qindex deltas for U (Cb) and V (Cr). Each is clamped to `[-64, 63]`
    /// and applied to both the DC and AC quantizer of its plane; positive is
    /// coarser. `u != v` signals `separate_uv_delta_q = 1`.
    ///
    /// For decorrelated-plane research stimuli (chroma much coarser or finer
    /// than luma); not a quality knob, and no C-parity claim. Monochrome
    /// encodes with an override set are refused with an explicit error.
    #[cfg(feature = "__expert")]
    pub fn with_chroma_q_override(mut self, u: i8, v: i8) -> Self {
        self.chroma_q_override = Some(ChromaQOverride::new(u, v));
        self
    }

    /// Attach one raw metadata payload to encoded AV1 streams.
    ///
    /// Repeated calls append entries in call order. HDR CLL and HDR MDCV are
    /// emitted after the sequence header on a key frame; ITU-T T.35 is emitted
    /// before a shown frame header. Payload bytes are carried verbatim.
    /// Validation refuses empty payloads and types without a packetization path.
    pub fn with_metadata(mut self, ty: MetadataType, payload: impl Into<Vec<u8>>) -> Self {
        self.metadata.push(svtav1_encoder::pipeline::OwnedMetadata {
            ty,
            payload: payload.into(),
        });
        self
    }

    #[cfg(feature = "avif-container")]
    pub(crate) fn clear_metadata(&mut self) {
        self.metadata.clear();
    }

    /// Install a cooperative cancellation token, forwarded to every
    /// [`EncodePipeline`](svtav1_encoder::pipeline::EncodePipeline) this
    /// encoder builds — stills and every animation frame. It is checked at
    /// each frame's entry and at the post-filter checkpoints; when it fires
    /// the encode returns [`EncodeError::Cancelled`] carrying the
    /// [`enough::StopReason`].
    ///
    /// This is the caller's DoS bound: an encode over untrusted input that
    /// runs past its budget returns an error instead of spinning. See
    /// [`Self::with_timeout`] for the common deadline case.
    pub fn with_stop(mut self, stop: impl enough::Stop + 'static) -> Self {
        self.stop = Some(almost_enough::StopToken::new(stop));
        self
    }

    /// Bound every encode with a wall-clock deadline measured from this call —
    /// [`Self::with_stop`] pre-loaded with an `almost_enough::WithTimeout`.
    /// Expiry reports [`enough::StopReason::TimedOut`].
    pub fn with_timeout(self, budget: core::time::Duration) -> Self {
        self.with_stop(almost_enough::WithTimeout::new(enough::Unstoppable, budget))
    }

    /// Select the filter policy for raw stills and AVIF stills or animations.
    pub fn with_fast_decode(mut self, fast_decode: FastDecode) -> Self {
        self.fast_decode = fast_decode;
        self
    }

    /// The configured filter policy. Coded-lossless frames bypass in-loop filters.
    pub fn fast_decode(&self) -> FastDecode {
        self.fast_decode
    }

    /// Set CICP color space for wide gamut / HDR encoding.
    ///
    /// # Presets
    /// - P3 sRGB: `(12, 13, 1, false)`
    /// - BT.2020 PQ (HDR10): `(9, 16, 9, false)`
    /// - BT.2020 HLG: `(9, 18, 9, false)`
    pub fn with_color_space(
        mut self,
        primaries: u8,
        transfer: u8,
        matrix: u8,
        full_range: bool,
    ) -> Self {
        self.color_primaries = primaries;
        self.transfer_characteristics = transfer;
        self.matrix_coefficients = matrix;
        self.full_range = full_range;
        self
    }

    /// Set Display P3 color space (wide gamut, sRGB transfer).
    pub fn with_display_p3(self) -> Self {
        self.with_color_space(12, 13, 1, false)
    }

    /// Set sRGB color space (`BT.709` primaries, sRGB transfer, `BT.709` matrix, limited range).
    pub fn with_srgb(self) -> Self {
        self.with_color_space(1, 13, 1, false)
    }

    /// Set BT.709 color space (BT.709 primaries, transfer, and matrix, limited range).
    pub fn with_bt709(self) -> Self {
        self.with_color_space(1, 1, 1, false)
    }

    /// Set BT.2020 with PQ transfer (HDR10).
    pub fn with_bt2020_pq(self) -> Self {
        self.with_color_space(9, 16, 9, false)
    }

    /// Set BT.2020 with HLG transfer.
    pub fn with_bt2020_hlg(self) -> Self {
        self.with_color_space(9, 18, 9, false)
    }

    /// Configure CICP color signaling from a [`zenpixels::Cicp`] tuple.
    pub fn with_cicp(self, cicp: zenpixels::Cicp) -> Self {
        self.with_color_space(
            cicp.color_primaries,
            cicp.transfer_characteristics,
            cicp.matrix_coefficients,
            cicp.full_range,
        )
    }

    /// Return the configured CICP color signaling tuple.
    #[must_use]
    pub fn cicp(&self) -> zenpixels::Cicp {
        zenpixels::Cicp::new(
            self.color_primaries,
            self.transfer_characteristics,
            self.matrix_coefficients,
            self.full_range,
        )
    }

    /// Get the CICP color description.
    fn color_description(&self) -> svtav1_encoder::entropy::obu::ColorDescription {
        svtav1_encoder::entropy::obu::ColorDescription {
            color_primaries: self.color_primaries,
            transfer_characteristics: self.transfer_characteristics,
            matrix_coefficients: self.matrix_coefficients,
            full_range: self.full_range,
        }
    }

    /// Set the quality level (1.0-100.0).
    ///
    /// Higher values produce better quality at the cost of larger files.
    /// Maps internally to AV1 QP 63 (worst) to 0 (best). A value outside
    /// 1.0-100.0 (or NaN) is refused by validation, not clamped.
    pub fn with_quality(mut self, quality: f32) -> Self {
        self.quality = quality;
        self
    }

    /// Return the configured quality level (1.0-100.0).
    pub const fn quality(&self) -> f32 {
        self.quality
    }

    /// Set the encoder speed using any supported [`Speed`] representation:
    ///
    /// - `u8` (`1..=10`; higher = faster: `.with_speed(6)`, default `6`; out-of-range
    ///   values are refused at validation, not clamped)
    /// - [`NativePreset`] (`-3..=13`; lower = slower: `.with_speed(NativePreset::RESEARCH)`,
    ///   all-intra presets `> 9` clamp to `9`)
    /// - [`Effort`] (`0.0..=1.0`; higher = slower: `.with_speed(Effort::new(0.8)?)`)
    /// - [`Speed`] constants (`Speed::FASTEST`, `Speed::BALANCED`, `Speed::SLOWEST`,
    ///   `Speed::RESEARCH`)
    ///
    /// ```
    /// use zenav1_svt::avif::{AvifEncoder, NativePreset, Speed};
    /// let enc = AvifEncoder::new().with_speed(NativePreset::RESEARCH);
    /// assert_eq!(enc.resolved_native_preset().value(), -1);
    /// assert_eq!(enc.with_speed(6).resolved_native_preset().value(), 7);
    /// assert_eq!(AvifEncoder::new().with_speed(Speed::SLOWEST).resolved_native_preset().value(), 0);
    /// ```
    pub fn with_speed(mut self, speed: impl Into<Speed>) -> Self {
        self.speed = speed.into();
        self
    }

    /// Return the configured [`Speed`] selector.
    pub const fn speed(&self) -> Speed {
        self.speed
    }

    /// Apply an explicit policy. Later conflicting reference/experiment setters
    /// are rejected by the same validator used by encoding.
    pub fn with_policy(mut self, policy: EncodingPolicy) -> Self {
        if let EncodingPolicy::SvtParity(reference) = policy {
            self.reference = reference;
        }
        self.policy = Some(policy);
        self
    }

    /// Query effective policy and calibration availability without encoding.
    pub fn resolve_still_policy(&self) -> Result<ResolvedStillPolicy, At<EncodeError>> {
        self.validate_configuration()?;
        Ok(ResolvedStillPolicy {
            version: 1,
            policy: self.policy,
            reference: self.reference,
            requested_speed: self.speed,
            requested_effort: self.speed.requested_effort(),
            native_preset: self.resolved_native_preset(),
            enhancements: self.enhancements,
            suitability: StillSuitability::Uncalibrated,
        })
    }

    /// Select a pinned C source. The default is Mainline431 (pristine v4.3.1).
    /// Mainline431 uses pristine chroma ranking. SVT parity policy is limited to color.
    /// This selects decisions, not a certification of all-setting parity.
    pub fn with_reference(mut self, reference: SvtReference) -> Self {
        self.reference = reference;
        self
    }

    /// The source identity that encoding will use.
    pub fn reference(&self) -> SvtReference {
        self.reference
    }

    /// Enable an explicit experiment beyond native −1. No automatic selection
    /// or quality improvement is implied; other native presets are refused.
    pub fn with_enhancement(mut self, enhancement: ZenEnhancement) -> Self {
        self.enhancements = self.enhancements.with(enhancement);
        self
    }

    /// Inspect the exact experiment set used by encoding.
    pub fn enhancements(&self) -> ZenEnhancements {
        self.enhancements
    }

    /// The effective native preset after still-image canonicalization.
    pub fn resolved_native_preset(&self) -> NativePreset {
        self.speed.resolved_native_preset()
    }

    /// Return the configured bit depth (`8`, `10`, or `12` are encodable).
    pub const fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// Set the bit depth. **8, 10, and 12 are the encodable depths** (12-bit
    /// Profile 2 stills require [`EncodingPolicy::Zen`]); every other value is
    /// recorded verbatim here and refused as a typed
    /// [`EncodeError::UnsupportedConfig`] when the encoder is validated or used.
    ///
    /// This deliberately does NOT coerce. It used to map every depth but
    /// 10/12 to `8` silently, so `with_bit_depth(9)` (a typo) or
    /// `with_bit_depth(src.depth)` where the source was 16-bit both produced a
    /// valid 8-bit encode that the caller believed was deep — and
    /// `EncodedAvif.bit_depth` reported the coerced 8, so even a caller who
    /// checked saw agreement. Refusing loudly is the project's rule for any
    /// path that would otherwise emit plausible-but-wrong output.
    pub fn with_bit_depth(mut self, depth: u8) -> Self {
        self.bit_depth = depth;
        self
    }

    /// Set the number of encoding threads.
    ///
    /// `None` auto-detects based on available cores. Threading is
    /// tile-parallel only: an explicit `Some(n > 1)` derives a tile grid —
    /// `n` rounds up to a power of two and splits as evenly as possible
    /// across columns and rows (4 -> 2x2, 8 -> 4x2), clamped to what the
    /// frame can tile — and the bounded wave executor runs that grid on up
    /// to `n` threads. Tiles are coded independently, so **the output bytes
    /// depend on the grid**: `Some(4)` does not emit the same stream as
    /// `Some(1)`. The grid is a pure function of `n`, so a given count is
    /// byte-reproducible on any machine.
    ///
    /// `None`, `Some(0)` and `Some(1)` keep the default grid — a single
    /// tile unless the frame geometry forces tiling (width > 4096 px or
    /// area above `MAX_TILE_AREA`) — where the auto-detected count still
    /// bounds the parallel wave without changing bytes.
    pub fn with_num_threads(mut self, threads: Option<usize>) -> Self {
        self.threads = threads;
        self
    }

    /// Configure C film-grain estimation or a supplied grain table.
    /// Validated when encoding; supported on 8/10-bit 4:2:0 inputs.
    pub fn with_film_grain(mut self, config: FilmGrainConfig) -> Self {
        self.film_grain = config;
        self
    }

    /// Enable or disable quantization matrices (C `--enable-qm`).
    ///
    /// LIVE: sets `EncodePipeline::hdr.enable_qm`, which drives the frame
    /// header's `using_qmatrix` + qm levels and the quantizer itself. Unset,
    /// the selected reference's default applies (off under mainline,
    /// on under Ratchet). Proven to change the emitted
    /// bytes by `qm_knob_changes_bytes` below. Lossless encoding uses identity
    /// matrices, as required by the decoder's lossless reconstruction.
    pub fn with_qm(mut self, enable: bool) -> Self {
        self.fork.enable_qm = Some(enable);
        self
    }

    /// Enable or disable variance boost — SVT-AV1's still-image adaptive
    /// quantization (C `--enable-variance-boost` / `--variance-boost-strength`).
    ///
    /// LIVE: sets `EncodePipeline::hdr.{enable_variance_boost,
    /// variance_boost_strength}`, which derive a per-superblock qindex plan
    /// and signal delta-q in the frame header. `strength` is C's 1-4 scale
    /// (default 2; `Docs/Appendix-Variance-Boost.md:43` recommends 3 for
    /// still images); a value outside it is refused when the encoder is
    /// validated, as C refuses it, not clamped. Unset, the selected reference's
    /// default applies (off under mainline, on under Ratchet). Proven
    /// to change the emitted bytes by `variance_boost_knob_changes_bytes`
    /// below.
    pub fn with_variance_boost(mut self, enable: bool, strength: u8) -> Self {
        self.fork.enable_variance_boost = Some(enable);
        self.fork.variance_boost_strength = Some(strength);
        self
    }

    /// Override SVT-AV1 sharpness for stills or animation.
    ///
    /// Configuration validation enforces the native range `-7..=7` and
    /// checks whether the selected reference supports the override.
    pub fn with_sharpness(mut self, sharpness: i8) -> Self {
        self.fork.sharpness = Some(sharpness);
        self
    }

    /// Override fork and mainline knobs by their C names. Each field `fork`
    /// sets replaces any earlier setting of it (including by
    /// [`Self::with_qm`], [`Self::with_variance_boost`] and
    /// [`Self::with_sharpness`]); unset fields
    /// keep their current value. Values are passed through unclamped:
    /// [`Self::validate_configuration`] refuses what C's
    /// `svt_av1_verify_settings` refuses, and what the port has not
    /// implemented for the selected reference. `tune` is set with
    /// [`Self::with_tune`].
    pub fn with_fork(mut self, fork: ForkConfig) -> Self {
        self.fork = self.fork.merged(fork);
        self
    }

    /// The knob overrides set so far.
    pub fn fork(&self) -> ForkConfig {
        self.fork
    }

    /// Select C's `--tune` bundle (C `static_config.tune`,
    /// `svt_av1_enc_set_parameter` / `apply_tune_overrides`).
    ///
    /// LIVE: sets `EncodePipeline::hdr.tune`. [`SvtTune::Iq`] is the
    /// still-image tune — QM on, sharpness 7, variance boost strength 3 /
    /// curve 2, `max_tx_size` 32 at qp<=45, screen detection forced on —
    /// and is measured BD-positive vs the default on photographic content
    /// at no encode-time cost. The tune's bundle overrides the individual
    /// `with_qm`/`with_variance_boost` settings where they disagree,
    /// matching C's apply order. Default [`SvtTune::Psnr`] is byte-unchanged.
    ///
    /// Byte-parity vs C is per-variant (see [`SvtTune`]); the
    /// SSIM-rdmult-bearing tunes (`Ssim`, `Iq`, `MsSsim`) carry pinned
    /// decision-level divergences on part of the gate grid while remaining
    /// decoder-valid.
    pub fn with_tune(mut self, tune: SvtTune) -> Self {
        self.tune = tune;
        self
    }

    /// The configured `--tune` bundle.
    pub fn tune(&self) -> SvtTune {
        self.tune
    }

    /// Request lossless encoding.
    ///
    /// Selects QP 0 for exact 8-bit or native 10-bit source reconstruction on
    /// color and monochrome stills and animations, including alpha.
    /// Inter-frame lossless remains unsupported.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }

    /// Whether coded-lossless encoding is requested.
    pub const fn lossless(&self) -> bool {
        self.lossless
    }

    /// Set the chroma subsampling format.
    pub fn with_chroma_subsampling(mut self, cs: ChromaSubsampling) -> Self {
        self.chroma_subsampling = cs;
        self
    }

    /// Get the configured chroma subsampling format.
    pub fn chroma_subsampling(&self) -> ChromaSubsampling {
        self.chroma_subsampling
    }

    /// Map quality (1.0-100.0) to the CLI-domain QP (0-63, C `--qp`
    /// semantics — NOT an AV1 qindex).
    ///
    /// Quality 100 -> QP 0 (best), quality 1 -> QP 63 (worst).
    /// The mapping is linear: QP = 63 - round((quality - 1) * 63 / 99).
    /// Because 99 quality steps compress onto 63 QP values, adjacent
    /// quality values alias to one QP (e.g. q16 and q17 both -> QP 53);
    /// callers clamp to `.max(1)` when lossless QP 0 is unwired.
    /// The pipeline maps the result through `quantizer_to_qindex` once at
    /// frame setup (e.g. quality 75 -> qp 16 -> qindex 64).
    pub fn quality_to_qp_static(quality: f32) -> u8 {
        Self::quality_to_qp(quality)
    }

    fn quality_to_qp(quality: f32) -> u8 {
        let clamped = quality.clamp(1.0, 100.0);
        let qp = 63.0 - (clamped - 1.0) * 63.0 / 99.0;
        (qp.round() as u8).min(63)
    }

    pub(crate) fn resolved_qp(&self) -> u8 {
        if self.lossless {
            0
        } else {
            Self::quality_to_qp(self.quality)
        }
    }

    #[cfg(feature = "zenpsy")]
    pub(crate) fn policy_setting(&self) -> Option<EncodingPolicy> {
        self.policy
    }

    /// Build the `EncodePipeline` every entry point shares, at the image's
    /// TRUE dimensions.
    ///
    /// The pipeline performs its own TRUE -> 64-ALIGNED padding (edge
    /// replication, exactly as C does) and signals the true size in the frame
    /// header, so callers must NOT pre-pad: doing that emitted a stream whose
    /// coded frame was larger than the image the caller asked for.
    ///
    /// Every live builder knob is applied here, once, so the mono and 4:2:0
    /// entry points cannot drift apart in what they honour.
    pub(crate) fn build_pipeline<'stop>(
        &self,
        width: u32,
        height: u32,
    ) -> svtav1_encoder::pipeline::EncodePipeline<'stop> {
        // A still is its own key frame: intra_period 1 makes every submitted
        // picture a KEY frame, which is what a single image and an all-intra
        // sequence both want.
        self.build_pipeline_gop(width, height, 1)
    }

    /// [`Self::build_pipeline`] with an explicit key-frame interval, for the
    /// animation path's inter-coded colour track. `intra_period` is C's
    /// `GopStructure::intra_period`: 1 codes every picture as a key frame,
    /// `n > 1` codes one key frame followed by `n - 1` inter frames, and 0
    /// codes a single key frame followed by inter frames for the rest of
    /// the sequence — the low-delay equivalent of C's `intra_period_length`
    /// beyond the clip end (byte-verified against C on flat-LDP cells).
    ///
    /// Hierarchical levels stay 0 — a flat low-delay-P GOP is the only
    /// structure this port's reference-buffer table fills, and
    /// `gop_config_error` refuses anything else rather than guessing.
    fn build_pipeline_gop<'stop>(
        &self,
        width: u32,
        height: u32,
        intra_period: u32,
    ) -> svtav1_encoder::pipeline::EncodePipeline<'stop> {
        let rc_config = svtav1_encoder::rate_control::RcConfig {
            mode: svtav1_encoder::rate_control::RcMode::Cqp,
            // `with_lossless(true)` IS QP 0 in AV1 (spec 5.9.12
            // `CodedLossless`). Both 8/10-bit color and monochrome paths use
            // WHT transforms and bypass the in-loop filters at this index.
            qp: self.resolved_qp(),
            ..svtav1_encoder::rate_control::RcConfig::default()
        };
        let mut pipeline = svtav1_encoder::pipeline::EncodePipeline::new_with_preset(
            width,
            height,
            self.resolved_native_preset(),
            rc_config,
            0,
            intra_period,
        )
        // Feature 4: route the `threads` knob into the bounded tile-parallel
        // encode (`None`/`Some(0)` = auto-detect). Byte-neutral where the
        // grid is left at its default — see the tile derivation below.
        .with_thread_count(self.threads.unwrap_or(0))
        .with_fast_decode(self.fast_decode);
        // Issue #24: the wave executor only engages when `num_tiles() > 1`,
        // which without a request happens only at forced-tile geometry
        // (width > MAX_TILE_WIDTH or area > MAX_TILE_AREA) — so an explicit
        // thread count was inert for every ordinary AVIF size. `Some(n > 1)`
        // now derives a grid targeting `n` tiles: `n` rounds up to a power
        // of two, split as evenly as possible across columns and rows
        // (4 -> 2x2, 8 -> 4x2), and `TileGrid::resolve` clamps the request
        // to what the frame can tile. The grid is a pure function of `n` —
        // deterministic bytes per count, machine-independent — while `None`,
        // `Some(0)` and `Some(1)` leave the default grid so auto-detection
        // can never make output depend on the host's core count.
        if let Some(n) = self.threads
            && n > 1
        {
            let total_log2 = (usize::BITS - (n - 1).leading_zeros()) as u8;
            let cols_log2 = total_log2.div_ceil(2);
            pipeline = pipeline
                .with_tile_cols_log2(cols_log2)
                .with_tile_rows_log2(total_log2 - cols_log2);
        }
        if let Some(stop) = &self.stop {
            pipeline = pipeline.with_stop(stop.clone());
        }
        pipeline.bit_depth = self.bit_depth;
        pipeline.reference = self.reference;
        pipeline.enhancements = self.enhancements;
        #[cfg(feature = "__expert")]
        {
            pipeline.chroma_q_override = self.chroma_q_override;
        }
        pipeline.color_description = self.color_description();
        // Issue #9 item 7: the two knobs that were recorded-and-ignored are
        // now the real pipeline settings. Unset, the reference's own
        // `svt_av1_set_default_params` defaults apply — off under mainline
        // (byte-neutral), on under Ghost Robot.
        pipeline.hdr = self.resolved_hdr();
        pipeline.film_grain = self.film_grain.clone();
        pipeline.metadata = self.metadata.clone();
        pipeline
    }

    /// The reference's defaults (Ghost Robot is HdrFork-only) with the
    /// caller's overrides and tune applied — what both the encode and
    /// [`Self::validate_configuration`] use.
    fn resolved_hdr(&self) -> svtav1_encoder::hdr_mode::HdrForkConfig {
        let mut hdr = svtav1_encoder::hdr_mode::HdrForkConfig::defaults_for(
            self.reference,
            self.implied_hdr_mode(),
        );
        self.fork.apply(&mut hdr);
        hdr.tune = self.tune.to_raw();
        hdr
    }

    /// The HDR mode this facade's pipeline runs in. Ratchet has no
    /// mainline mode (`SvtReference::validate_hdr_config`), so that
    /// reference implies `HdrFork`; Mainline431 keeps `Mainline`.
    fn implied_hdr_mode(&self) -> svtav1_encoder::hdr_mode::SvtHdrMode {
        match self.reference {
            SvtReference::Ratchet => svtav1_encoder::hdr_mode::SvtHdrMode::HdrFork,
            _ => svtav1_encoder::hdr_mode::SvtHdrMode::Mainline,
        }
    }

    /// Encode a single MONOCHROME (Y-only) still image using the full pipeline.
    ///
    /// **Gray only.** The emitted sequence header sets `mono_chrome = 1`, so
    /// the result is a genuine AV1 grayscale still — correct for a gray image
    /// and for an AVIF alpha auxiliary plane, and NOT a way to encode the luma
    /// of a colour image (a decoder has no chroma to reconstruct). For colour,
    /// use [`Self::encode_yuv420`], which emits one 4:2:0 stream.
    ///
    /// Uses the complete encoding pipeline: partition search with all 10
    /// partition types, intra prediction with mode RDO, transform + quantize,
    /// loop filters (deblock/CDEF/Wiener/sgrproj), and proper AV1 OBU output.
    ///
    /// The output `data` is raw AV1 OBU (temporal_delimiter + sequence_header +
    /// frame), ready to be embedded in an AVIF container by zenavif-serialize.
    pub fn encode_y8(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        self.validate_dimensions(pixels.len(), width, height, stride)?;
        self.validate_configuration_for_input(width, height, StillInputFormat::Monochrome)?;

        // MONOCHROME NO LONGER NEEDS PRE-PADDING. `EncodePipeline`'s
        // TRUE -> ALIGNED replicate-pad is wired on the mono path too
        // (`encode_frame_mono_core`), so this hands the pipeline the TRUE
        // dimensions and the pipeline signals them in the frame header — the
        // same contract `encode_yuv420` has always had.
        //
        // WHAT THIS FIXES, and why it was not cosmetic. This wrapper used to
        // pad the gray plane up to a multiple of 64 and then build the
        // pipeline AT THE PADDED SIZE, while still returning
        // `EncodedAvif::{width, height}` = the caller's TRUE size. For every
        // non-64-multiple gray image the AV1 frame and the size the struct
        // announces therefore DISAGREED — a 100x100 alpha plane came back as
        // a 128x128 AV1 stream labelled 100x100. That is the AVIF alpha case
        // (an alpha plane is a monochrome AV1 image at the picture's own,
        // arbitrary size), and it is the "plausible-but-wrong output" shape
        // `rust/CLAUDE.md` forbids: nothing fails, the bytes decode, and the
        // container is built around a mismatched extent.
        //
        // Both monochrome partition paths now carry a square root through
        // partial superblocks, preserving the true output dimensions.
        let (w, h, st) = (width as usize, height as usize, stride as usize);
        let mut src = vec![0u8; w * h];
        for r in 0..h {
            src[r * w..(r + 1) * w].copy_from_slice(&pixels[r * st..r * st + w]);
        }
        let mut pipeline = self.build_pipeline(width, height);

        // Fallible entry point, NOT the infallible `encode_frame` wrapper: the
        // latter `.expect()`s on every refusal the pipeline can raise
        // (unsupported bit depth, an out-of-envelope superres/bd10 config), turning a caller
        // mistake into a process abort inside a Result-returning API.
        let bitstream = pipeline
            .try_encode_frame(&src, w)
            .map_err(Self::from_pipeline_error)?;

        Ok(EncodedAvif {
            data: bitstream,
            width,
            height,
            bit_depth: self.bit_depth,
        })
    }

    /// Encode a single grayscale image and return raw AV1 OBU data.
    ///
    /// This is the interface compatible with zenavif-serialize:
    /// returns only the AV1 bitstream (OBU packets) without container.
    /// The caller wraps this in an AVIF ISO-BMFF container.
    pub fn encode_to_av1_obu(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let result = self.encode_y8(pixels, width, height, stride)?;
        Ok(result.into_data())
    }

    /// Encode a YUV 4:2:0 image into ONE real AV1 bitstream with tightly packed
    /// chroma planes (`u_stride == v_stride == ceil(width / 2)`).
    ///
    /// Routes through `EncodePipeline::with_chroma_420(true)` +
    /// `try_encode_frame_420_strided` — the same 4:2:0 path every byte-identity gate
    /// in this repo exercises against the C encoder — so the output is a
    /// single `mono_chrome = 0` AV1 stream that any AV1 decoder accepts.
    ///
    /// For strided chroma planes, use [`Self::encode_yuv420_strided`] or
    /// [`Self::encode_planar`].
    pub fn encode_yuv420(
        &self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        width: u32,
        height: u32,
        y_stride: u32,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        let chroma_w = width.div_ceil(2);
        self.encode_yuv420_strided(y, y_stride, u, chroma_w, v, chroma_w, width, height)
    }

    /// Encode a YUV 4:2:0 image where every plane carries its own row stride
    /// in samples (`y` over `width x height`; `u` and `v` over
    /// `ceil(width / 2) x ceil(height / 2)`).
    #[allow(clippy::too_many_arguments)]
    pub fn encode_yuv420_strided(
        &self,
        y: &[u8],
        y_stride: u32,
        u: &[u8],
        u_stride: u32,
        v: &[u8],
        v_stride: u32,
        width: u32,
        height: u32,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        self.validate_dimensions(y.len(), width, height, y_stride)?;

        let chroma_w = width.div_ceil(2);
        let chroma_h = height.div_ceil(2);
        Self::validate_chroma_dimensions(u.len(), chroma_w, chroma_h, u_stride)?;
        Self::validate_chroma_dimensions(v.len(), chroma_w, chroma_h, v_stride)?;

        self.validate_configuration_for_input(width, height, StillInputFormat::Yuv420)?;

        let mut pipeline = self.build_pipeline(width, height).with_chroma_420(true);
        let bitstream = pipeline
            .try_encode_frame_420_strided(
                y,
                y_stride as usize,
                u,
                u_stride as usize,
                v,
                v_stride as usize,
            )
            .map_err(Self::from_pipeline_error)?;

        Ok(EncodedAvif {
            data: bitstream,
            width,
            height,
            bit_depth: self.bit_depth,
        })
    }

    /// Encode full-resolution 8-bit Y/U/V planes to a profile-1 AV1 still.
    ///
    /// Requires `with_chroma_subsampling(ChromaSubsampling::Yuv444)` and
    /// 8-bit planes (for 10-bit Ratchet 4:4:4 stills, use
    /// [`Self::encode_planar`] with [`zenpixels::BitPacking::U10_LSB`]).
    /// Each plane carries its own row stride in bytes.
    pub fn encode_yuv444(
        &self,
        planes: [&[u8]; 3],
        width: u32,
        height: u32,
        strides: [u32; 3],
    ) -> Result<EncodedAvif, At<EncodeError>> {
        for (plane, stride) in planes.iter().zip(strides) {
            self.validate_dimensions(plane.len(), width, height, stride)?;
        }
        self.validate_configuration_for_input(width, height, StillInputFormat::Yuv444)?;
        if self.bit_depth != 8 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encode_yuv444 takes 8-bit &[u8] planes; use encode_planar with BitPacking::U10_LSB or BitPacking::U12_LSB for 10/12-bit 4:4:4",
            )));
        }
        let mut pipeline = self
            .build_pipeline(width, height)
            .with_chroma_format(Some(svtav1_types::chroma::ChromaFormat::Yuv444));
        let data = pipeline
            .try_encode_frame_444_strided(
                planes[0],
                strides[0] as usize,
                planes[1],
                strides[1] as usize,
                planes[2],
                strides[2] as usize,
            )
            .map_err(Self::from_pipeline_error)?;
        Ok(EncodedAvif {
            data,
            width,
            height,
            bit_depth: self.bit_depth,
        })
    }

    #[cfg(any(feature = "avif-container", feature = "zenpsy"))]
    pub(crate) fn packed_stop<'a>(&'a self, stop: &'a dyn enough::Stop) -> impl enough::Stop + 'a {
        almost_enough::OrStop::new(self.stop.as_ref(), stop)
    }

    /// Encode a still image from a borrowed [`zenpixels::PlanarView`].
    ///
    /// Accepts:
    /// - 1 plane (`PlaneRole::Y`) as monochrome;
    /// - 3 planes (`Y`, `Cb`, `Cr`) matching `self.chroma_subsampling()` (`Yuv420` or `Yuv444`);
    /// - 3 planes (`R`, `G`, `B`) when configured with [`ChromaSubsampling::Yuv444`]
    ///   (requiring CICP matrix `0` Identity/RGB).
    ///
    /// Effective CICP precedence: starts from [`Self::cicp`], overrides
    /// `(color_primaries, transfer_characteristics)` when `view.color()` projects
    /// via `to_cicp_lossy()`, overrides `matrix_coefficients` when
    /// `view.matrix_coefficients()` is `Some`, and overrides `full_range` when
    /// `view.effective_range()` is `Some`.
    ///
    /// For 4:2:0, the view's Unknown, Left or TopLeft siting is written to AV1.
    /// Other declared sample positions have no AV1 code.
    ///
    /// Alpha planes (`PlaneRole::Alpha`) are refused cleanly because this returns
    /// a single raw AV1 OBU bitstream without a container (use
    /// `AvifEncoder::encode_animation_planar` when `avif-container` is enabled).
    /// Strided planes are borrowed. Banded planes are packed into contiguous
    /// storage before encoding. Callers that own the container can carry color
    /// metadata that has no AV1 CICP representation in the container.
    pub fn encode_planar(
        &self,
        view: &zenpixels::PlanarView<'_>,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        self.encode_planar_with_stop(view, &enough::Unstoppable)
    }

    /// Encode raw AV1 OBUs with call-scoped cancellation and progress.
    ///
    /// The pulse counts one unit for the encoded still. Its caller owns
    /// completion. An owned stop installed with [`Self::with_stop`] also applies.
    pub fn encode_planar_with_pulse(
        &self,
        view: &zenpixels::PlanarView<'_>,
        pulse: &dyn how_far::Pulse,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        pulse
            .check()
            .map_err(|reason| whereat::at!(EncodeError::Cancelled(reason)))?;
        let encoded = self.encode_planar_with_stop(view, pulse)?;
        Self::step_still_pulse(pulse)?;
        Ok(encoded)
    }

    pub(crate) fn step_still_pulse(pulse: &dyn how_far::Pulse) -> Result<(), At<EncodeError>> {
        use how_far::ProgressExt;
        pulse
            .step(1)
            .map_err(|reason| whereat::at!(EncodeError::Cancelled(reason)))
    }

    /// Encode borrowed planes to raw AV1 OBUs, polling a call-scoped stop.
    ///
    /// Either this stop or an owned stop installed with [`Self::with_stop`]
    /// can end the encode. The stop need only live for this call.
    pub fn encode_planar_with_stop(
        &self,
        view: &zenpixels::PlanarView<'_>,
        stop: &dyn enough::Stop,
    ) -> Result<EncodedAvif, At<EncodeError>> {
        use svtav1_types::chroma::ChromaFormat;
        use zenpixels::PlaneRole;

        let planes = view.planes();
        if planes.iter().any(|p| p.format().role() == PlaneRole::Alpha) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encode_planar emits one raw AV1 bitstream and cannot carry PlaneRole::Alpha \
                 (encode alpha separately with encode_y8/encode_planar or use encode_animation_planar)",
            )));
        }

        let (input_format, chroma_format) = match planes.len() {
            1 if view.plane_by_role(PlaneRole::Y).is_some() => {
                (StillInputFormat::Monochrome, ChromaFormat::Yuv400)
            }
            3 if view.plane_by_role(PlaneRole::Y).is_some()
                && view.plane_by_role(PlaneRole::Cb).is_some()
                && view.plane_by_role(PlaneRole::Cr).is_some() =>
            {
                let cb = view.plane_by_role(PlaneRole::Cb).unwrap();
                match cb.format().subsampling_divisors() {
                    (2, 2) => (StillInputFormat::Yuv420, ChromaFormat::Yuv420),
                    (1, 1) => (StillInputFormat::Yuv444, ChromaFormat::Yuv444),
                    _ => {
                        return Err(whereat::at!(EncodeError::UnsupportedConfig(
                            "AvifEncoder::encode_planar supports 4:2:0 or 4:4:4 chroma subsampling only",
                        )));
                    }
                }
            }
            3 if view.plane_by_role(PlaneRole::R).is_some()
                && view.plane_by_role(PlaneRole::G).is_some()
                && view.plane_by_role(PlaneRole::B).is_some() =>
            {
                (StillInputFormat::Yuv444, ChromaFormat::Yuv444)
            }
            _ => {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "PlanarView must contain [Y], [Y, Cb, Cr], or [R, G, B]",
                )));
            }
        };

        let width = view.width();
        let height = view.height();
        let cicp = self.effective_cicp_for_planar(view);
        self.validate_still_input(width, height, input_format, cicp)?;
        let chroma_sample_position = if chroma_format == ChromaFormat::Yuv420 {
            svtav1_encoder::pipeline::av1_chroma_sample_position(view.chroma_siting())
                .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?
        } else {
            0
        };

        let mut pipeline = self
            .build_pipeline(width, height)
            .with_borrowed_stop(stop)
            .with_chroma_sample_position(chroma_sample_position)
            .with_cicp(cicp)
            .with_chroma_format(match chroma_format {
                ChromaFormat::Yuv400 => None,
                fmt => Some(fmt),
            });
        let bitstream = pipeline
            .try_encode_planar(view)
            .map_err(Self::from_pipeline_error)?;

        Ok(EncodedAvif {
            data: bitstream,
            width,
            height,
            bit_depth: self.bit_depth,
        })
    }

    pub(crate) fn effective_cicp_for_planar(
        &self,
        view: &zenpixels::PlanarView<'_>,
    ) -> zenpixels::Cicp {
        let mut cicp = self.cicp();
        if let Some(color) = view.color() {
            if let Some(projected) = color.to_cicp_lossy() {
                cicp.color_primaries = projected.color_primaries;
                cicp.transfer_characteristics = projected.transfer_characteristics;
            } else if let zenpixels::ColorSpace::Gray { transfer, .. } = color
                && let Some(tc) = transfer.to_cicp()
            {
                cicp.transfer_characteristics = tc;
            }
        }
        if let Some(mc) = view.matrix_coefficients() {
            cicp.matrix_coefficients = mc.code();
        }
        if let Some(range) = view.effective_range() {
            cicp.full_range = range == zenpixels::SignalRange::Full;
        }
        cicp
    }

    /// Validate image dimensions against the pixel buffer.
    fn validate_dimensions(
        &self,
        buf_len: usize,
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<(), At<EncodeError>> {
        if width == 0 || height == 0 {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "width and height must both be non-zero",
            }));
        }
        if !svtav1_encoder::pipeline::av1_frame_size_fits(width, height) {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "AV1 sequence headers support at most 65536 pixels per axis",
            }));
        }
        if stride < width {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "stride is smaller than the width (rows would overlap)",
            }));
        }
        let needed = ((height - 1) as usize)
            .checked_mul(stride as usize)
            .and_then(|n| n.checked_add(width as usize))
            .ok_or(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "strided pixel buffer size overflows usize",
            }))?;
        if buf_len < needed {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "pixel buffer is shorter than (height - 1) * stride + width",
            }));
        }
        Ok(())
    }

    fn validate_chroma_dimensions(
        buf_len: usize,
        chroma_w: u32,
        chroma_h: u32,
        stride: u32,
    ) -> Result<(), At<EncodeError>> {
        if stride < chroma_w {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: chroma_w,
                height: chroma_h,
                reason: "chroma stride is smaller than chroma plane width",
            }));
        }
        let needed = ((chroma_h - 1) as usize)
            .checked_mul(stride as usize)
            .and_then(|n| n.checked_add(chroma_w as usize))
            .ok_or(whereat::at!(EncodeError::InvalidDimensions {
                width: chroma_w,
                height: chroma_h,
                reason: "strided chroma plane size overflows usize",
            }))?;
        if buf_len < needed {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: chroma_w,
                height: chroma_h,
                reason: "chroma plane is shorter than (chroma_h - 1) * stride + chroma_w",
            }));
        }
        Ok(())
    }

    /// Map a pipeline error onto this crate's error enum, PRESERVING the
    /// category.
    pub(crate) fn from_pipeline_error(error: At<svtav1_types::EncodeError>) -> At<EncodeError> {
        use svtav1_types::EncodeError as PipelineError;
        error
            .map_error(|kind| match kind {
                PipelineError::UnsupportedConfig(why) => EncodeError::UnsupportedConfig(why),
                PipelineError::InvalidDimensions {
                    width,
                    height,
                    reason,
                } => EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason,
                },
                PipelineError::Cancelled(reason) => EncodeError::Cancelled(reason),
                PipelineError::Buffer(error) => EncodeError::Buffer(error),
                other => EncodeError::Pipeline(other),
            })
            .at()
            .at_crate(crate::at_crate_info())
    }

    /// Check the requested still format, geometry and encoder color signaling
    /// without allocating image planes. A planar view can supply its own CICP.
    pub fn validate_configuration_for_input(
        &self,
        width: u32,
        height: u32,
        format: StillInputFormat,
    ) -> Result<(), At<EncodeError>> {
        self.validate_still_input(width, height, format, self.cicp())
    }

    pub(crate) fn validate_still_input(
        &self,
        width: u32,
        height: u32,
        format: StillInputFormat,
        cicp: zenpixels::Cicp,
    ) -> Result<(), At<EncodeError>> {
        self.validate_configuration()?;
        self.validate_dimensions(usize::MAX, width, height, width)?;
        self.validate_input_format(format, true)?;
        self.validate_color(format, cicp)
    }

    fn validate_color(
        &self,
        format: StillInputFormat,
        cicp: zenpixels::Cicp,
    ) -> Result<(), At<EncodeError>> {
        let color = svtav1_encoder::entropy::obu::ColorDescription::from(cicp);
        if let Some(why) = color.av1_config_error(format == StillInputFormat::Yuv444) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        Ok(())
    }

    fn validate_input_format(
        &self,
        format: StillInputFormat,
        all_intra: bool,
    ) -> Result<(), At<EncodeError>> {
        let configured = match self.chroma_subsampling {
            ChromaSubsampling::Yuv420 => StillInputFormat::Yuv420,
            ChromaSubsampling::Yuv444 => StillInputFormat::Yuv444,
        };
        if format != StillInputFormat::Monochrome && format != configured {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "raw input format must match the configured chroma subsampling",
            )));
        }
        if format == StillInputFormat::Monochrome {
            if matches!(self.policy, Some(EncodingPolicy::SvtParity(_))) {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity: C SVT supports 4:2:0 only; monochrome is a Rust extension",
                )));
            }
            if self.tune == SvtTune::Vmaf {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "tune 5 (VMAF) still extension requires 8-bit color input (C refuses \
                     monochrome and all-intra tune 5, enc_settings.c:656) [C: rejects]",
                )));
            }
            if self.film_grain.enabled() || self.resolved_hdr().noise_strength > 0 {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "C film grain requires 8/10-bit 4:2:0",
                )));
            }
            #[cfg(feature = "__expert")]
            if self.chroma_q_override.is_some() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "a monochrome still has no chroma quantizer to override",
                )));
            }
        }
        if !all_intra && self.resolved_native_preset().value() < -1 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "native research presets -3/-2 require all-intra encoding",
            )));
        }
        self.enhancements
            .validate(
                self.resolved_native_preset().value(),
                all_intra,
                format == StillInputFormat::Yuv420,
                self.bit_depth,
            )
            .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))
    }

    /// Validate the encoder settings for its configured color format.
    pub fn validate_configuration(&self) -> Result<(), At<EncodeError>> {
        if let Some(EncodingPolicy::SvtParity(reference)) = self.policy {
            if self.reference != reference {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "parity policy conflicts with selected reference",
                )));
            }
            if !self.enhancements.is_empty() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity forbids Zen enhancements",
                )));
            }
            #[cfg(feature = "__expert")]
            if self.chroma_q_override.is_some() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity forbids custom chroma quantizer deltas",
                )));
            }
            if self.tune == SvtTune::Vmaf {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity: C SVT refuses tune 5 (VMAF) on all-intra stills [enc_settings.c:656]",
                )));
            }
            if self.bit_depth == 12 {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity: C SVT refuses 12-bit encoding at encoder init (enc_settings.c:513); select EncodingPolicy::Zen",
                )));
            }
        }
        if self.tune == SvtTune::Vmaf && self.bit_depth != 8 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "tune 5 (VMAF) still extension requires 8-bit input (C refuses \
                 all-intra tune 5 at every depth, enc_settings.c:656) [C: rejects]",
            )));
        }
        self.validate_quality()?;
        svtav1_encoder::film_grain_config::validate_config(&self.film_grain)
            .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?;
        let hdr = self.resolved_hdr();
        self.reference
            .validate_hdr_config(&hdr)
            .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?;
        if self.reference == SvtReference::Mainline431 && self.resolved_native_preset().value() < -1
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "native preset is outside Mainline431's validated range -1..=13 \
                 [C: EncoderMode must be in -1..=13]",
            )));
        }
        self.enhancements
            .validate(
                self.resolved_native_preset().value(),
                true,
                self.chroma_subsampling == ChromaSubsampling::Yuv420,
                self.bit_depth,
            )
            .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?;
        self.validate_avif_tools(&hdr)
    }

    /// Validate quality range.
    /// Quality and speed are range-checked here, not clamped by their
    /// setters, so an out-of-range value is an error the caller sees.
    fn validate_quality(&self) -> Result<(), At<EncodeError>> {
        if !(1.0..=100.0).contains(&self.quality) {
            return Err(whereat::at!(EncodeError::InvalidQuality {
                quality: self.quality,
            }));
        }
        if let Speed::Avif(s) = self.speed
            && !(1..=10).contains(&s)
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "speed must be between 1 and 10 (use Speed::Preset for SVT-AV1's native preset scale)",
            )));
        }
        Ok(())
    }

    fn validate_avif_tools(
        &self,
        hdr: &svtav1_encoder::hdr_mode::HdrForkConfig,
    ) -> Result<(), At<EncodeError>> {
        if !matches!(self.bit_depth, 8 | 10 | 12) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "bit depth must be 8, 10, or 12 (12-bit Profile 2 stills require EncodingPolicy::Zen; C v4.3.1 rejects depths outside 8/10)",
            )));
        }
        if self.bit_depth == 12 && (self.film_grain.enabled() || hdr.noise_strength > 0) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "12-bit Profile 2 stills do not support film grain or photon noise",
            )));
        }
        let defaults = svtav1_encoder::hdr_mode::HdrForkConfig::defaults_for(
            self.reference,
            self.implied_hdr_mode(),
        );
        if hdr.tf_strength != defaults.tf_strength || hdr.kf_tf_strength != defaults.kf_tf_strength
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "temporal filter strength overrides require the random-access pipeline",
            )));
        }
        if self.metadata.iter().any(|md| md.payload.is_empty()) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "AV1 metadata payload must not be empty",
            )));
        }
        if self.metadata.iter().any(|md| {
            !matches!(
                md.ty,
                MetadataType::HdrCll | MetadataType::HdrMdcv | MetadataType::ItutT35
            )
        }) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "AV1 metadata encoding supports HDR CLL, HDR MDCV and ITU-T T.35 only",
            )));
        }
        if self.resolved_qp() == 0 {
            if self.film_grain.enabled() || hdr.noise_strength > 0 || self.tune == SvtTune::Vmaf {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "lossless stills and animations require film grain, photon noise and VMAF preprocessing to be disabled",
                )));
            }
            #[cfg(feature = "__expert")]
            if self.chroma_q_override.is_some_and(|q| q.u != 0 || q.v != 0) {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "lossless stills and animations require zero chroma quantizer deltas",
                )));
            }
        }
        if self.chroma_subsampling == ChromaSubsampling::Yuv444 {
            if matches!(
                self.policy,
                Some(EncodingPolicy::SvtParity(SvtReference::Mainline431))
            ) {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity(Mainline431): Mainline C refuses 4:4:4; select Ratchet or EncodingPolicy::Zen",
                )));
            }
            if matches!(self.bit_depth, 10 | 12)
                && (self.reference != SvtReference::Ratchet || hdr.hbd_mds == 0)
            {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "10/12-bit 4:4:4 stills require SvtReference::Ratchet with hbd_mds != 0",
                )));
            }
            if self.bit_depth == 10
                && self.resolved_qp() != 0
                && self.resolved_native_preset().value() == 9
                && matches!(self.policy, Some(EncodingPolicy::SvtParity(_)))
            {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "SvtParity: native 10-bit 4:4:4 lossy M9 differs from Ratchet C on some inputs even though decoded pixels match encoder reconstruction",
                )));
            }
            if self.film_grain.enabled() || hdr.noise_strength > 0 {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "C film grain requires 8/10-bit 4:2:0",
                )));
            }
        }
        Ok(())
    }
}

#[cfg(feature = "zencodec")]
mod params;
#[cfg(feature = "zencodec")]
pub use params::SvtEncodeParams;

#[cfg(test)]
mod tests;
