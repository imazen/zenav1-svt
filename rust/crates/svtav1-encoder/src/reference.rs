//! Explicit C source identity, separate from the HDR build mode and policy.
//!
//! Legacy hybrid references are retired; constructors default to
//! [`SvtReference::Mainline431`] (pristine SVT-AV1 v4.3.1), and
//! [`SvtReference::Ratchet`] targets SVT-AV1-HDR v4.3.1 "Ratchet".
//! Selecting a source controls reference-specific decisions; it does not certify
//! parity for untested settings or replace the policy's full support checks.

use crate::hdr_mode::{HdrForkConfig, SvtHdrMode};

/// Pinned C source whose decisions the encoder follows.
///
/// Each variant pairs with one row of `rust/oracles/oracles.tsv`
/// (`rust/docs/ORACLES.md`); the C harness builds that oracle when
/// `SVT_ORACLE` names it, so both sides of a byte comparison agree on the
/// target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SvtReference {
    /// Pristine SVT-AV1 v4.3.1 (`462771f8`), without the HDR fork's added behavior.
    #[default]
    Mainline431,
    /// SVT-AV1-HDR v4.3.1 "Ratchet" (`421c6590`). Fork semantics always apply
    /// (the fork has no mainline mode), so it requires [`SvtHdrMode::HdrFork`].
    Ratchet,
}

impl SvtReference {
    /// Stable source identifier for configuration records and fingerprints.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Mainline431 => "svt-mainline-4.3.1-462771f87694e959cc1d3f9addde23d7015662e3",
            Self::Ratchet => "svt-av1-hdr-ratchet-421c65909eeb3703d5e8a7fda21a38374dc7565d",
        }
    }

    /// The oracle registry name (`rust/oracles/oracles.tsv`) this reference
    /// pairs with.
    pub const fn oracle_name(self, _mode: SvtHdrMode) -> &'static str {
        match self {
            Self::Mainline431 => "mainline-4.3.1",
            Self::Ratchet => "ratchet",
        }
    }

    /// The reference paired with an `oracles.tsv` registry name — the inverse
    /// of [`Self::oracle_name`]'s target half. `c_parity_*` tests call this on
    /// `svtav1_cref::ORACLE_NAME` so the port arm and the linked C library can
    /// never silently disagree about the target. Anything unrecognized resolves
    /// to [`Self::Mainline431`].
    pub fn for_oracle_name(name: &str) -> Self {
        match name {
            "ratchet" => Self::Ratchet,
            _ => Self::Mainline431,
        }
    }

    /// Validate a signed native preset against this reference's own C validator.
    ///
    /// Ratchet accepts `ENC_MRS..ENC_M13` (-3..=13) after `0d5f33645`.
    /// Mainline v4.3.1's header comment still says "Min value is -2", but its
    /// compiled validator uses `MIN_ENC_PRESET == ENC_MR` and rejects -2:
    /// measured with `capture_c_trace.bin` on 2026-11-27 (`EncoderMode must be
    /// in the range of [-1-13]`). The validator, not the stale comment, is the
    /// oracle.
    pub(crate) fn validate_native_preset(
        self,
        preset: crate::speed_config::NativePreset,
    ) -> Result<(), &'static str> {
        let floor = match self {
            Self::Mainline431 => crate::speed_config::NativePreset::RESEARCH.value(),
            Self::Ratchet => crate::speed_config::NativePreset::RESEARCH_MRS.value(),
        };
        if preset.value() < floor {
            return Err(match self {
                Self::Mainline431 => {
                    "native preset is outside Mainline431's validated range -1..=13                      [C: EncoderMode must be in the range of [-1-13]]"
                }
                Self::Ratchet => {
                    "native preset is outside Ratchet's validated range -3..=13                      [C: EncoderMode must be in the range of [-3-13]]"
                }
            });
        }
        Ok(())
    }

    /// Reject controls that cannot belong to the selected source.
    /// Mainline-owned tuning, QM, variance boost and grain remain available.
    pub fn validate_hdr_config(self, hdr: &HdrForkConfig) -> Result<(), &'static str> {
        hdr.validate_ranges()?;
        if hdr.tune > crate::tune::TUNE_FILM_GRAIN {
            return Err("tune must be 0 through 6");
        }
        // C options the port runs only at their defaults. A different value
        // would be silently ignored, so it is refused instead.
        if hdr.max_hierarchical_levels != 0 {
            return Err(
                "max_hierarchical_levels > 0 (RTC CBR low-delay mini-GOP resizing) is not \
                 ported [C: accepts]",
            );
        }
        match self {
            Self::Ratchet => {
                if hdr.enable_qmpsnr == 1 {
                    return Err("enable_qmpsnr = 1 (QM-weighted PSNR) is not ported [C: accepts]");
                }
                if hdr.mode != SvtHdrMode::HdrFork {
                    return Err(
                        "Ratchet has no mainline mode: select SvtHdrMode::HdrFork, or \
                         SvtReference::Mainline431 for pristine mainline",
                    );
                }
                return Ok(());
            }
            Self::Mainline431 => {
                if hdr.enable_qmpsnr != -1 {
                    return Err("enable_qmpsnr is a Ratchet option");
                }
            }
        }
        if hdr.mode != SvtHdrMode::Mainline {
            return Err("pristine mainline reference cannot use hybrid HDR mode");
        }
        if hdr.sharp_tx != 0
            || hdr.kf_tf_strength != 3
            || hdr.alt_lambda_factors
            || hdr.alt_ssim_tuning
            || hdr.tx_bias != 0
            || hdr.complex_hvs != 0
            || hdr.noise_norm_strength != 0
            || hdr.noise_adaptive_filtering != 2
            || hdr.cdef_scaling != 15
            || hdr.noise_strength != 0
            || hdr.noise_strength_chroma != -1
            || hdr.noise_chroma_from_luma != 0
            || hdr.noise_size != -1
        {
            return Err("pristine mainline reference cannot use hybrid-only controls");
        }
        if hdr.tune > 5 {
            return Err("pristine mainline reference supports tune values 0 through 5");
        }
        if hdr.variance_boost_curve > 2 {
            return Err("pristine mainline reference supports variance boost curves 0 through 2");
        }
        let compress = hdr.qp_scale_compress_strength;
        if !compress.is_finite() || !(0.0..=3.0).contains(&compress) || compress.fract() != 0.0 {
            return Err(
                "pristine mainline QP scale compression must be an integer from 0 through 3",
            );
        }
        Ok(())
    }
}

impl core::str::FromStr for SvtReference {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Mainline431, Self::Ratchet]
            .into_iter()
            .find(|reference| reference.id() == value)
            .ok_or("unrecognized pinned SVT reference identity")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_identity_roundtrip_and_mainline_envelope() {
        for reference in [SvtReference::Mainline431, SvtReference::Ratchet] {
            assert_eq!(reference.id().parse(), Ok(reference));
        }
        assert!("mainline".parse::<SvtReference>().is_err());
        let mut hdr = HdrForkConfig::mainline();
        hdr.enable_qm = true;
        hdr.enable_variance_boost = true;
        hdr.ac_bias = 1.0;
        hdr.variance_boost_curve = 2;
        hdr.qp_scale_compress_strength = 3.0;
        assert!(SvtReference::Mainline431.validate_hdr_config(&hdr).is_ok());
        for value in [0.5, 4.0, f64::NAN, f64::INFINITY] {
            hdr.qp_scale_compress_strength = value;
            assert!(SvtReference::Mainline431.validate_hdr_config(&hdr).is_err());
        }
        hdr.qp_scale_compress_strength = 0.0;
        hdr.tx_bias = 1;
        assert!(SvtReference::Mainline431.validate_hdr_config(&hdr).is_err());
        assert!(
            SvtReference::Mainline431
                .validate_hdr_config(&HdrForkConfig::hdr_fork_c_mode1())
                .is_err()
        );
    }

    /// The C options the port runs only at their defaults are refused at any
    /// other value, never silently ignored, and the defaults pass for every
    /// reference.
    #[test]
    fn unported_c_options_are_refused_not_ignored() {
        let base = HdrForkConfig::ratchet();
        assert!(SvtReference::Ratchet.validate_hdr_config(&base).is_ok());
        let mut h = base.clone();
        h.luminance_qp_bias = 10;
        assert!(SvtReference::Ratchet.validate_hdr_config(&h).is_ok());
        for v in [-128i8, -2, -1, 0, 1, 2, 3, 127] {
            let expected_ok = (-1..=2).contains(&v);
            let mut h_ratchet = base.clone();
            h_ratchet.hbd_mds = v;
            assert_eq!(
                SvtReference::Ratchet
                    .validate_hdr_config(&h_ratchet)
                    .is_ok(),
                expected_ok,
                "Ratchet hbd_mds {v}"
            );
            let mut h_mainline = HdrForkConfig::mainline();
            h_mainline.hbd_mds = v;
            assert_eq!(
                SvtReference::Mainline431
                    .validate_hdr_config(&h_mainline)
                    .is_ok(),
                expected_ok,
                "Mainline431 hbd_mds {v}"
            );
        }
        assert!(
            SvtReference::Mainline431
                .validate_hdr_config(&HdrForkConfig::mainline())
                .is_ok()
        );
        // Ratchet: QM-PSNR on and mini-GOP resizing are refused; PSNR
        // (0) and auto (-1) are accepted.
        let mut h = base.clone();
        h.enable_qmpsnr = 1;
        assert!(SvtReference::Ratchet.validate_hdr_config(&h).is_err());
        h.enable_qmpsnr = 0;
        assert!(SvtReference::Ratchet.validate_hdr_config(&h).is_ok());
        let mut h = base.clone();
        h.max_hierarchical_levels = 1;
        assert!(SvtReference::Ratchet.validate_hdr_config(&h).is_err());
        // enable_qmpsnr is Ratchet-only; max_hierarchical_levels is refused on Mainline431 too.
        let mut h = HdrForkConfig::mainline();
        h.enable_qmpsnr = 0;
        assert!(SvtReference::Mainline431.validate_hdr_config(&h).is_err());
        let mut h = HdrForkConfig::mainline();
        h.max_hierarchical_levels = 1;
        assert!(SvtReference::Mainline431.validate_hdr_config(&h).is_err());

        for valid in [0u8, 100u8] {
            let mut hr = base.clone();
            hr.luminance_qp_bias = valid;
            assert!(SvtReference::Ratchet.validate_hdr_config(&hr).is_ok());
            let mut hm = HdrForkConfig::mainline();
            hm.luminance_qp_bias = valid;
            assert!(SvtReference::Mainline431.validate_hdr_config(&hm).is_ok());
        }
        for invalid in [101u8, 255u8] {
            let mut hr = base.clone();
            hr.luminance_qp_bias = invalid;
            assert!(SvtReference::Ratchet.validate_hdr_config(&hr).is_err());
            let mut hm = HdrForkConfig::mainline();
            hm.luminance_qp_bias = invalid;
            assert!(SvtReference::Mainline431.validate_hdr_config(&hm).is_err());
        }
    }

    #[test]
    fn native_preset_floor_is_reference_specific() {
        for (reference, floor) in [(SvtReference::Mainline431, -1), (SvtReference::Ratchet, -3)] {
            assert!(
                reference
                    .validate_native_preset(crate::speed_config::NativePreset::new(floor).unwrap())
                    .is_ok()
            );
            if let Some(below) = crate::speed_config::NativePreset::new(floor - 1) {
                assert!(reference.validate_native_preset(below).is_err());
            }
        }
        assert!(
            SvtReference::Mainline431
                .validate_native_preset(crate::speed_config::NativePreset::new(-2).unwrap())
                .is_err()
        );
        assert!(
            SvtReference::Ratchet
                .validate_native_preset(crate::speed_config::NativePreset::new(-2).unwrap())
                .is_ok()
        );
    }

    #[test]
    fn ratchet_requires_fork_mode_and_tunes_follow_c_numbering() {
        use crate::tune::{TUNE_FILM_GRAIN, TUNE_VMAF};
        let fork = HdrForkConfig::ratchet();
        assert!(SvtReference::Ratchet.validate_hdr_config(&fork).is_ok());
        assert!(
            SvtReference::Ratchet
                .validate_hdr_config(&HdrForkConfig::mainline())
                .is_err()
        );
        let mut grain = fork.clone();
        grain.tune = TUNE_FILM_GRAIN;
        assert!(SvtReference::Ratchet.validate_hdr_config(&grain).is_ok());
        let mut vmaf_ml = HdrForkConfig::mainline();
        vmaf_ml.tune = TUNE_VMAF;
        assert!(
            SvtReference::Mainline431
                .validate_hdr_config(&vmaf_ml)
                .is_ok(),
            "Mainline431 accepts tune 5 once the VMAF chain is wired"
        );
        let mut vmaf_rat = fork;
        vmaf_rat.tune = TUNE_VMAF;
        assert!(
            SvtReference::Ratchet.validate_hdr_config(&vmaf_rat).is_ok(),
            "Ratchet accepts tune 5 once the VMAF chain is wired"
        );
        assert!(
            SvtReference::Mainline431
                .validate_hdr_config(&vmaf_rat)
                .is_err(),
            "Mainline431 must still reject a Ratchet fork config even with tune 5"
        );
        assert_eq!(
            SvtReference::Ratchet.oracle_name(SvtHdrMode::HdrFork),
            "ratchet"
        );
        assert_eq!(
            SvtReference::Mainline431.oracle_name(SvtHdrMode::Mainline),
            "mainline-4.3.1"
        );
    }
}
