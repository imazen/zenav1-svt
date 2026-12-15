//! Public C film-grain controls and parameter validation.
use crate::entropy::obu::FilmGrainParams;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FilmGrainConfig {
    /// C film_grain_denoise_strength, 0..=50; zero disables estimation.
    denoise_strength: u8,
    /// Replace source pixels with the Wiener result when model fitting succeeds.
    denoise_apply: bool,
    /// C adaptive_film_grain: choose 8/16/32 blocks by input resolution.
    adaptive: bool,
    /// C fgs_table. Takes precedence over photon noise and denoising. The
    /// encoder assigns the per-picture seed and forces apply_grain, as C does.
    table: Option<FilmGrainParams>,
    /// C ignore_ref: force INTER update_parameters even for equal tables.
    ignore_ref: bool,
}
impl Default for FilmGrainConfig {
    fn default() -> Self {
        Self {
            denoise_strength: 0,
            denoise_apply: false,
            adaptive: true,
            table: None,
            ignore_ref: false,
        }
    }
}
impl FilmGrainConfig {
    /// Start with grain disabled and adaptive block sizes enabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Estimate and signal grain with the given strength (0–50).
    pub fn denoise(strength: u8) -> Self {
        Self::new().with_strength(strength)
    }

    /// Set estimation strength. Zero disables estimation.
    pub fn with_strength(mut self, strength: u8) -> Self {
        self.denoise_strength = strength;
        self
    }

    /// Replace the input with its denoised version when model fitting succeeds.
    pub fn with_denoise_apply(mut self, apply: bool) -> Self {
        self.denoise_apply = apply;
        self
    }

    /// Choose estimation block size based on the image resolution.
    pub fn with_adaptive(mut self, adaptive: bool) -> Self {
        self.adaptive = adaptive;
        self
    }

    /// Signal an inter-frame parameter update even when tables match.
    pub fn with_ignore_ref(mut self, ignore_ref: bool) -> Self {
        self.ignore_ref = ignore_ref;
        self
    }

    /// Use a supplied AV1 grain model in place of grain estimation.
    #[cfg(feature = "__expert")]
    pub fn with_table(mut self, table: FilmGrainParams) -> Self {
        self.table = Some(table);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_supplied_table(mut self, table: FilmGrainParams) -> Self {
        self.table = Some(table);
        self
    }

    /// The configured estimation strength.
    pub fn strength(&self) -> u8 {
        self.denoise_strength
    }

    pub fn denoise_apply(&self) -> bool {
        self.denoise_apply
    }

    pub fn adaptive(&self) -> bool {
        self.adaptive
    }

    pub fn ignore_ref(&self) -> bool {
        self.ignore_ref
    }

    /// Borrow an explicitly supplied AV1 grain model for replay or fingerprinting.
    #[cfg(feature = "__expert")]
    pub fn table(&self) -> Option<&FilmGrainParams> {
        self.supplied_table()
    }

    pub(crate) fn supplied_table(&self) -> Option<&FilmGrainParams> {
        self.table.as_ref()
    }

    pub fn enabled(&self) -> bool {
        self.denoise_strength > 0 || self.table.is_some()
    }
}

/// Validate the internal film-grain settings before encoding.
#[doc(hidden)]
pub fn validate_config(config: &FilmGrainConfig) -> Result<(), &'static str> {
    if config.denoise_strength > 50 {
        return Err("film grain denoise strength must be in 0..=50");
    }
    if let Some(p) = &config.table {
        validate_parameters(p)?;
    }
    Ok(())
}

fn validate_parameters(p: &FilmGrainParams) -> Result<(), &'static str> {
    if p.num_y_points > 14 || p.num_cb_points > 10 || p.num_cr_points > 10 {
        return Err("film grain scaling point count exceeds the AV1 limit");
    }
    for points in [
        &p.scaling_points_y[..p.num_y_points],
        &p.scaling_points_cb[..p.num_cb_points],
        &p.scaling_points_cr[..p.num_cr_points],
    ] {
        if points.windows(2).any(|w| w[0][0] >= w[1][0]) {
            return Err("film grain scaling point intensities must strictly increase");
        }
    }
    if !(8..=11).contains(&p.scaling_shift)
        || !(6..=9).contains(&p.ar_coeff_shift)
        || p.ar_coeff_lag > 3
        || p.grain_scale_shift > 3
    {
        return Err("film grain shift or AR lag is outside the AV1 range");
    }
    if p.cb_offset > 511 || p.cr_offset > 511 {
        return Err("film grain chroma offsets must fit nine bits");
    }
    if p.ar_coeffs_y
        .iter()
        .chain(&p.ar_coeffs_cb)
        .chain(&p.ar_coeffs_cr)
        .any(|&v| !(-128..=127).contains(&v))
    {
        return Err("film grain AR coefficients must fit signed eight bits");
    }
    Ok(())
}
/// C compares entire arrays, including inactive entries, and ignores the seed.
pub(crate) fn parameters_equal(a: &FilmGrainParams, b: &FilmGrainParams) -> bool {
    let mut a = a.clone();
    let mut b = b.clone();
    a.random_seed = 0;
    b.random_seed = 0;
    a == b
}
