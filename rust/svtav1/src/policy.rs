//! Explicit still-encoding policy and algebraic speed/effort resolution.
//!
//! Version 1 resolves effort and compatibility speed to native search buckets.
//! It does not claim fractional adaptive search or calibrated runtime/quality estimates.
use crate::avif::{NativePreset, SvtReference, ZenEnhancements};

/// Checked ordinal work preference (`0.0..=1.0`). Higher permits more work, not more seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effort(f32);
impl Effort {
    pub fn new(value: f32) -> Result<Self, &'static str> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err("effort must be finite and in 0..=1");
        }
        Ok(Self(if value == 0.0 { 0.0 } else { value }))
    }
    pub const fn value(self) -> f32 {
        self.0
    }
    /// Native buckets, not interpolation of C settings. Research -1 is the tip.
    pub fn native_preset(self) -> NativePreset {
        const PRESETS: [i8; 11] = [9, 8, 7, 6, 5, 4, 3, 2, 1, 0, -1];
        NativePreset::new(PRESETS[(self.0 * 10.0).floor() as usize]).unwrap()
    }
}

/// Algebraic speed / preset selector accepted by [`AvifEncoder::with_speed`](crate::avif::AvifEncoder::with_speed).
///
/// Unifies all three speed scales through one builder method without precedence
/// or stale-range traps:
/// - [`Speed::Avif`] (`1..=10`; higher = faster; `AvifEncoder::with_speed(6)` infers `u8`)
/// - [`Speed::Preset`] (`-3..=13`; lower = slower; includes [`NativePreset::RESEARCH`])
/// - [`Speed::Effort`] (`0.0..=1.0`; higher = slower)
///
/// Marked `#[non_exhaustive]` so future `zencodec` algebraic speed/effort
/// bridge variants can be added without breaking callers.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Speed {
    /// SVT-AV1 native C preset (`-3..=13`; lower = slower; all-intra presets `> 9` clamp to `9`).
    Preset(NativePreset),
    /// Checked ordinal work preference (`0.0..=1.0`; higher = slower).
    Effort(Effort),
    /// AVIF / rav1e compatibility speed (`1..=10`; higher = faster: `1` -> M0, `10` -> M9).
    Avif(u8),
}

impl Speed {
    /// Default encoder speed (`Speed::Avif(6)`).
    pub const DEFAULT: Self = Self::Avif(6);
    /// Fastest still-image search preset (`NativePreset::FASTEST_STILL`, M9).
    pub const FASTEST: Self = Self::Preset(NativePreset::FASTEST_STILL);
    /// Balanced still-image speed (`Speed::Avif(6)`).
    pub const BALANCED: Self = Self::Avif(6);
    /// Slowest mainline preset (`NativePreset::SLOWEST`, M0).
    pub const SLOWEST: Self = Self::Preset(NativePreset::SLOWEST);
    /// Mainline research mode (`NativePreset::RESEARCH`, -1).
    pub const RESEARCH: Self = Self::Preset(NativePreset::RESEARCH);

    /// Construct from a native SVT-AV1 preset (`-3..=13`), returning `None` if out of range.
    pub const fn preset(value: i8) -> Option<Self> {
        match NativePreset::new(value) {
            Some(p) => Some(Self::Preset(p)),
            None => None,
        }
    }

    /// Construct from a checked normalized work preference (`0.0..=1.0`).
    pub fn effort(value: f32) -> Result<Self, &'static str> {
        Effort::new(value).map(Self::Effort)
    }

    /// Construct from an AVIF compatibility speed (`1..=10`, validated by `AvifEncoder`).
    pub const fn avif(speed: u8) -> Self {
        Self::Avif(speed)
    }

    /// Map AVIF speed (`1..=10`) to still-image SVT-AV1 preset (`0..=9`).
    ///
    /// Speed 1 -> preset 0 (slowest/best), speed 10 -> preset 9 (fastest).
    /// Clamped to M9 because C remaps every all-intra preset above M9 down to
    /// M9 (`enc_handle.c:4416-4419`).
    pub(crate) fn avif_speed_to_preset(speed: u8) -> u8 {
        let clamped = speed.clamp(1, 10);
        let preset = ((clamped as u32 - 1) * 13 + 4) / 9;
        (preset as u8).min(9)
    }

    /// Resolve to the effective still-image native preset (`-3..=9`).
    pub fn resolved_native_preset(self) -> NativePreset {
        match self {
            Self::Preset(p) => NativePreset::new(p.value().min(9)).expect("checked preset <= 9"),
            Self::Effort(e) => e.native_preset(),
            Self::Avif(s) => NativePreset::new(Self::avif_speed_to_preset(s) as i8)
                .expect("clamped avif preset in 0..=9"),
        }
    }

    /// Return the normalized [`Effort`] if this speed was constructed from one.
    pub const fn requested_effort(self) -> Option<Effort> {
        match self {
            Self::Effort(e) => Some(e),
            _ => None,
        }
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl From<NativePreset> for Speed {
    #[inline]
    fn from(preset: NativePreset) -> Self {
        Self::Preset(preset)
    }
}

impl From<Effort> for Speed {
    #[inline]
    fn from(effort: Effort) -> Self {
        Self::Effort(effort)
    }
}

impl From<u8> for Speed {
    #[inline]
    fn from(speed: u8) -> Self {
        Self::Avif(speed)
    }
}

/// A decision constraint, not certification that every input is byte-exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodingPolicy {
    /// Reference-supported decisions only; no Zen extensions or backend routing.
    SvtParity(SvtReference),
    /// Existing extensions may be selected explicitly; no unmeasured auto-bundle.
    Zen,
}
impl EncodingPolicy {
    /// New parity requests default to the explicitly pinned pristine source.
    pub const fn svt_parity() -> Self {
        Self::SvtParity(SvtReference::Mainline431)
    }
}

/// Backend-owned statement about measurement availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum StillSuitability {
    /// No representative calibrated RD/time estimate is available for routing.
    Uncalibrated,
}

/// Resolved search policy. Full pixel/config identity is the wrapper's concern.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ResolvedStillPolicy {
    pub version: u32,
    /// None preserves the legacy constructor contract.
    pub policy: Option<EncodingPolicy>,
    pub reference: SvtReference,
    pub requested_speed: Speed,
    pub requested_effort: Option<Effort>,
    pub native_preset: NativePreset,
    pub enhancements: ZenEnhancements,
    pub suitability: StillSuitability,
}
