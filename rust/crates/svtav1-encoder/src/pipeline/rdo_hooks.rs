//! Caller-injectable perceptual RDO hooks for `EncodePipeline`.
//!
//! These hooks let external callers (such as the `zenpsy` DI layer in
//! `zenav1-svt`) steer AV1's native spatial RDO levers without coupling
//! `svtav1-encoder` to any perceptual metric crate:
//!
//! 1. **Per-64x64 SB `delta_q` override** ([`EncodePipeline::with_sb_qindex_override`])
//!    — replaces or refines variance-boost `SbQindexPlan`, automatically
//!    snapping onto `base_qindex (mod delta_q_res)` so decoder parity is
//!    guaranteed.
//! 2. **Per-16x16 lambda multiplier override** ([`RdmultFactorsOverride`])
//!    — scales `SsimRdmult::factors` across 16x16 blocks (optionally
//!    multiplying the active tune's SSIM factors) across 8-, 10-, and 12-bit.
//! 3. **Recon-only probe mode** ([`EncodePipeline::with_recon_only_probe`])
//!    — skips the final bit-producing entropy walk and OBU packetization on
//!    outer-loop probe passes while still publishing exact post-DLF/CDEF/LR
//!    `last_recon` / `last_recon10_final`.
//! 4. **Post-filter perceptual refinement** ([`PostFilterRdoRefiner`])
//!    — optional callback invoked after CDEF search and Wiener LR search
//!    (before filter application and final entropy coding), allowing an
//!    incremental `PatchSession` or frame metric to refine per-64x64 CDEF
//!    strength indices and restoration-unit decisions with 100% normative
//!    bitstream compliance.

use alloc::vec::Vec;
use enough::Stop;

use crate::EncodeResult;
use crate::cdef::CdefPick;
use crate::deblock::DeblockGeom;
use crate::entropy::obu::ColorDescription;
use crate::restoration::FrameRestInfo;
use svtav1_types::chroma::ChromaFormat;

/// Caller-supplied per-16x16 lambda scaling grid (`SsimRdmult::factors`).
#[derive(Debug, Clone)]
pub struct RdmultFactorsOverride {
    /// Positive per-16x16 lambda scale factors in raster order
    /// (`num_rows * num_cols`). Values `< 1.0` spend more bits (higher
    /// quality) in that 16x16 cell; values `> 1.0` relax bit allocation.
    pub factors: Vec<f64>,
    /// Grid width in 16x16 cells (`aligned_w.div_ceil(16)`).
    pub num_cols: usize,
    /// Grid height in 16x16 cells (`aligned_h.div_ceil(16)`).
    pub num_rows: usize,
    /// When `true` and the active tune also produces SSIM rdmult factors
    /// (`Ssim`, `Iq`, `MsSsim`), multiply `tune_factor[i] * factors[i]`.
    /// When `false`, replace the tune's factors directly.
    pub multiply_tune: bool,
}

/// Read-only frame context passed to [`PostFilterRdoRefiner::refine_cdef`].
///
/// The planes are post-deblock / pre-CDEF reconstructions at aligned stride
/// (`w` for luma, `acw` for chroma).
pub struct CdefRefineCtx<'a> {
    pub y8: &'a [u8],
    pub u8: &'a [u8],
    pub v8: &'a [u8],
    pub hbd: Option<(&'a [u16], &'a [u16], &'a [u16])>,
    pub deblock_geom: &'a DeblockGeom,
    pub filter_chroma: bool,
    pub w: usize,
    pub h: usize,
    pub acw: usize,
    pub ach: usize,
    pub true_width: usize,
    pub true_height: usize,
    pub bit_depth: u8,
    pub chroma_format: Option<ChromaFormat>,
    pub color_description: ColorDescription,
    pub base_qindex: u8,
    pub stop: &'a dyn Stop,
}

/// Read-only frame context passed to [`PostFilterRdoRefiner::refine_restoration`].
///
/// `y8`/`u8`/`v8`/`hbd` are post-CDEF (pre-restoration) reconstructions;
/// `pre_cdef_*` hold the post-deblock (pre-CDEF) planes needed for AV1
/// stripe-boundary restoration filtering.
pub struct LrRefineCtx<'a> {
    pub y8: &'a [u8],
    pub u8: &'a [u8],
    pub v8: &'a [u8],
    pub pre_cdef_y8: &'a [u8],
    pub pre_cdef_u8: &'a [u8],
    pub pre_cdef_v8: &'a [u8],
    pub hbd: Option<(&'a [u16], &'a [u16], &'a [u16])>,
    pub pre_cdef_hbd: Option<(&'a [u16], &'a [u16], &'a [u16])>,
    pub filter_chroma: bool,
    pub w: usize,
    pub h: usize,
    pub cw: usize,
    pub lr_true_w: usize,
    pub lr_true_h: usize,
    pub bit_depth: u8,
    pub chroma_format: Option<ChromaFormat>,
    pub color_description: ColorDescription,
    pub base_qindex: u8,
    pub stop: &'a dyn Stop,
}

/// Optional perceptual post-filter refinement callback invoked during
/// `pack_phase` before filter application and final entropy coding.
pub trait PostFilterRdoRefiner {
    /// Refine `cdef` (for example per-64x64 `cdef.fb_idx` strength indices)
    /// against pre-CDEF reconstruction planes.
    fn refine_cdef(&mut self, _ctx: &CdefRefineCtx<'_>, _cdef: &mut CdefPick) -> EncodeResult<()> {
        Ok(())
    }

    /// Refine `rest` (for example toggling restoration units between Wiener
    /// and `RESTORE_NONE`) against post-CDEF reconstruction planes.
    fn refine_restoration(
        &mut self,
        _ctx: &LrRefineCtx<'_>,
        _rest: &mut FrameRestInfo,
    ) -> EncodeResult<()> {
        Ok(())
    }
}
