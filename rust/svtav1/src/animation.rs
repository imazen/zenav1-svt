//! Animated AVIF encoding.
//!
//! The colour track is inter-coded by default:
//! [`crate::avif::animation::AnimationOptions::with_keyframes`]
//! sets how often a key frame (a sync sample) appears, and every other picture
//! is coded against the one before it. Inter coding is what makes an animation
//! smaller than the same frames as separate stills -- MEASURED on an 8-frame
//! 256x256 clip, see that field's docs.
//!
//! An ALPHA track, when present, stays all-intra; an all-sync alpha track is
//! strictly more seekable than the colour track it accompanies, so nothing a
//! player can do is lost. Monochrome tracks inter-code on the same terms as
//! colour since 2026-09-21 (`mono_inter_gate.sh`).
use super::{
    AvifEncoder, ChromaSubsampling, EncodeError, StillInputFormat, buffer_error, mux_error,
};
use crate::At;
use svtav1_types::chroma::ChromaFormat;
use zenavif_serialize::{
    Av1CBox,
    animated::{AnimFrame, AnimatedImage},
};

pub use zenavif_serialize::{
    AmveBox, CclvBox, ClliBox, MdcvBox, PaspBox,
    animated::{CropRect, RepetitionCount},
};

/// How often an animation's colour track carries a key frame.
///
/// A key frame is a sync sample: a player can start or seek there without
/// having decoded anything earlier. Every other picture is coded against its
/// predecessor, which is where the compression comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Keyframes {
    /// Every picture is a key frame. The largest files, and the only
    /// behaviour this path had before 2026-09-11.
    EveryFrame,
    /// One key frame every `n` pictures. `n` is clamped to at least 1, and
    /// `Every(1)` is [`Self::EveryFrame`].
    Every(u32),
}

/// Whether `why` is the pipeline's refusal of a monochrome inter frame it
/// cannot reconstruct as the decoder does: coded-lossless inter
/// (`lossless_config_error` — the mono lossless arm has no inter WHT
/// residual path). A monochrome animation that hits it is coded all-intra
/// instead. The monochrome animation test fails if the pipeline's wording
/// drifts from this.
fn is_mono_inter_refusal(why: &str) -> bool {
    why.starts_with("QP 0 (coded-lossless) inter frames are not implemented")
}

impl Keyframes {
    /// C's `GopStructure::intra_period`.
    fn intra_period(self) -> u32 {
        match self {
            Self::EveryFrame => 1,
            Self::Every(n) => n.max(1),
        }
    }
    /// Whether the picture at `index` is coded as a key frame, matching
    /// `GopStructure::is_key_frame`.
    fn is_key(self, index: usize) -> bool {
        let n = self.intra_period() as usize;
        index.is_multiple_of(n)
    }
}

impl Default for Keyframes {
    /// `Every(120)` — at a typical 24-30 fps that is a key frame every four to
    /// five seconds, the usual trade for seekable playback, and it makes any
    /// animation of 120 pictures or fewer a single closed GOP.
    fn default() -> Self {
        Self::Every(120)
    }
}

/// Container metadata and playback policy. Metadata applies to the color
/// track and its poster item. ICC bytes take display-color precedence over
/// CICP; CICP still describes the encoded YUV samples.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AnimationOptions {
    repetition: RepetitionCount,
    icc: Option<Vec<u8>>,
    /// Raw TIFF bytes or an already-framed HEIF Exif item.
    exif: Option<Vec<u8>>,
    xmp: Option<Vec<u8>>,
    clli: Option<ClliBox>,
    mdcv: Option<MdcvBox>,
    amve: Option<AmveBox>,
    cclv: Option<CclvBox>,
    /// Explicit square-pixel spacing. AVIF requires positive, equal values.
    pixel_aspect_ratio: Option<PaspBox>,
    /// Crop in unrotated image coordinates, before rotation and mirroring.
    crop: Option<CropRect>,
    /// Counter-clockwise quarter-turn code (0..=3), before mirroring.
    rotation: Option<u8>,
    /// Mirror after rotation: 0 swaps top/bottom, 1 swaps left/right.
    mirror: Option<u8>,
    /// The input color planes have already been premultiplied by alpha.
    premultiplied_alpha: bool,
    keyframes: Keyframes,
}

impl Default for AnimationOptions {
    fn default() -> Self {
        Self {
            repetition: RepetitionCount::Infinite,
            icc: None,
            exif: None,
            xmp: None,
            clli: None,
            mdcv: None,
            amve: None,
            cclv: None,
            pixel_aspect_ratio: None,
            crop: None,
            rotation: None,
            mirror: None,
            premultiplied_alpha: false,
            keyframes: Keyframes::default(),
        }
    }
}

impl AnimationOptions {
    /// Start with default metadata and playback options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Play the sequence this many times in total, including the first play.
    /// Counts of zero and one both play once. Use [`Self::with_infinite_loop`]
    /// for unbounded looping.
    pub fn with_loop_count(self, total_plays: u32) -> Self {
        self.with_repetition(RepetitionCount::Finite(total_plays.saturating_sub(1)))
    }

    /// Repeat the sequence indefinitely.
    pub fn with_infinite_loop(self) -> Self {
        self.with_repetition(RepetitionCount::Infinite)
    }

    /// Set the number of repeats after the initial presentation.
    pub fn with_repetition(mut self, value: RepetitionCount) -> Self {
        self.repetition = value;
        self
    }

    /// Set the color track and poster ICC profile.
    pub fn with_icc(mut self, value: Vec<u8>) -> Self {
        self.icc = Some(value);
        self
    }

    /// Set raw TIFF bytes or an already-framed HEIF Exif item.
    pub fn with_exif(mut self, value: Vec<u8>) -> Self {
        self.exif = Some(value);
        self
    }

    /// Set the XMP packet bytes.
    pub fn with_xmp(mut self, value: Vec<u8>) -> Self {
        self.xmp = Some(value);
        self
    }

    /// Set content light level information.
    pub fn with_clli(mut self, value: ClliBox) -> Self {
        self.clli = Some(value);
        self
    }

    /// Set mastering display color volume.
    pub fn with_mdcv(mut self, value: MdcvBox) -> Self {
        self.mdcv = Some(value);
        self
    }

    /// Set ambient viewing environment.
    pub fn with_amve(mut self, value: AmveBox) -> Self {
        self.amve = Some(value);
        self
    }

    /// Set content color volume.
    pub fn with_cclv(mut self, value: CclvBox) -> Self {
        self.cclv = Some(value);
        self
    }

    /// Set explicit pixel spacing. Use equal, positive values for AVIF.
    pub fn with_pixel_aspect_ratio(mut self, value: PaspBox) -> Self {
        self.pixel_aspect_ratio = Some(value);
        self
    }

    /// Crop in unrotated image coordinates, before rotation and mirroring.
    pub fn with_crop(mut self, value: CropRect) -> Self {
        self.crop = Some(value);
        self
    }

    /// Rotate counter-clockwise by 0–3 quarter turns, before mirroring.
    pub fn with_rotation(mut self, value: u8) -> Self {
        self.rotation = Some(value);
        self
    }

    /// Mirror after rotation. 0 swaps top and bottom, 1 swaps left and right.
    pub fn with_mirror(mut self, value: u8) -> Self {
        self.mirror = Some(value);
        self
    }

    /// Signal that the supplied color planes have premultiplied alpha.
    pub fn with_premultiplied_alpha(mut self, value: bool) -> Self {
        self.premultiplied_alpha = value;
        self
    }

    /// How often the COLOUR track carries a key frame. Defaults to
    /// [`Keyframes::Every`]`(120)`; [`Keyframes::EveryFrame`] restores the
    /// all-intra behaviour this path had before 2026-09-11.
    ///
    /// MEASURED 2026-09-11, eight 256x256 frames of the public-domain derf
    /// clip `fourpeople` at quality 70: 58,823 B all-intra against 21,104 B
    /// as one closed GOP — 2.8x smaller for the same pixels in.
    ///
    /// Inter coding here is verified against a DECODER, not against C's
    /// bytes: `tools/video_selfcheck_gate.sh` requires the encoder's own
    /// reconstruction to equal `aomdec`'s on every frame. The alpha track is
    /// unaffected and stays all-intra.
    pub fn with_keyframes(mut self, value: Keyframes) -> Self {
        self.keyframes = value;
        self
    }
}

/// One planar 4:2:0 image with an optional full-resolution alpha plane.
/// Use `u8` for 8-bit samples or `u16` for native 10-bit samples.
/// Chroma and alpha are tightly packed; luma may have a larger stride.
#[derive(Debug)]
pub struct AnimationFrame<'a, T = u8> {
    pub y: &'a [T],
    pub u: &'a [T],
    pub v: &'a [T],
    pub y_stride: usize,
    pub alpha: Option<&'a [T]>,
    /// Duration in the animation's timescale ticks, strictly positive.
    pub duration: u32,
}

/// One grayscale image with optional full-resolution alpha. Use `u8` for
/// 8-bit samples or `u16` for native 10-bit samples. Alpha is tightly packed;
/// luma may have a larger stride. No chroma planes are required or encoded.
#[derive(Debug)]
pub struct MonochromeAnimationFrame<'a, T = u8> {
    pub y: &'a [T],
    pub y_stride: usize,
    pub alpha: Option<&'a [T]>,
    /// Duration in the animation's timescale ticks, strictly positive.
    pub duration: u32,
}

/// Timing of an animated AVIF stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationTiming {
    /// Ticks per second, strictly positive.
    pub timescale: u32,
}

/// One planar animation frame backed by a borrowed [`zenpixels::PlanarView`].
///
/// Accepts monochrome (`[Y]`), 4:2:0 or 4:4:4 (`[Y, Cb, Cr]`), or 4:4:4
/// identity (`[R, G, B]`), optionally paired with a full-resolution
/// `PlaneRole::Alpha` plane, at 8-bit (`U8` + `Full`) or 10-bit
/// (`U16` + `U10_LSB`), with arbitrary per-plane strides.
#[derive(Debug)]
pub struct PlanarAnimationFrame<'a> {
    pub view: zenpixels::PlanarView<'a>,
    /// Duration in the animation's timescale ticks, strictly positive.
    pub duration: u32,
}

trait PlanarAnimationSample: zenpixels::StorageSample {
    const PACKING: zenpixels::BitPacking;
}
impl PlanarAnimationSample for u8 {
    const PACKING: zenpixels::BitPacking = zenpixels::BitPacking::Full;
}
impl PlanarAnimationSample for u16 {
    const PACKING: zenpixels::BitPacking = zenpixels::BitPacking::U10_LSB;
}

fn build_plane_view<'a, S: PlanarAnimationSample>(
    samples: &'a [S],
    role: zenpixels::PlaneRole,
    width: u32,
    height: u32,
    stride: usize,
    sub_420: bool,
) -> Result<zenpixels::PlaneView<'a>, At<EncodeError>> {
    let mut fmt = zenpixels::PlaneFormat::new(role, S::SAMPLE_TYPE)
        .try_with_packing(S::PACKING)
        .expect("static packing matches StorageSample");
    if sub_420 {
        fmt = fmt.with_subsampling_420();
    }
    zenpixels::PlaneView::from_samples_strided(
        samples,
        width,
        height,
        zenpixels::SampleStride(stride),
        fmt,
    )
    .map_err(buffer_error)
}

impl<'a> AnimationFrame<'a, u8> {
    /// Borrow the luma, chroma, and optional alpha planes as a validated
    /// [`zenpixels::PlanarView`] (8-bit, 4:2:0, unknown chroma siting).
    pub fn as_planar_view(
        &self,
        width: u32,
        height: u32,
    ) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
        animation_frame_to_planar(self, width, height)
    }
}

impl<'a> AnimationFrame<'a, u16> {
    /// Borrow the 10-bit luma, chroma, and optional alpha planes as a
    /// validated [`zenpixels::PlanarView`] ([`zenpixels::BitPacking::U10_LSB`],
    /// 4:2:0, unknown chroma siting).
    pub fn as_planar_view(
        &self,
        width: u32,
        height: u32,
    ) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
        animation_frame_to_planar(self, width, height)
    }
}

fn animation_frame_to_planar<'a, T: PlanarAnimationSample>(
    frame: &AnimationFrame<'a, T>,
    width: u32,
    height: u32,
) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
    use zenpixels::{PlanarView, PlaneRole};
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let y = build_plane_view(frame.y, PlaneRole::Y, width, height, frame.y_stride, false)?;
    let cb = build_plane_view(frame.u, PlaneRole::Cb, cw, ch, cw as usize, true)?;
    let cr = build_plane_view(frame.v, PlaneRole::Cr, cw, ch, cw as usize, true)?;
    match frame.alpha {
        Some(alpha) => {
            let a = build_plane_view(
                alpha,
                PlaneRole::Alpha,
                width,
                height,
                width as usize,
                false,
            )?;
            PlanarView::new(width, height, &[y, cb, cr, a]).map_err(buffer_error)
        }
        None => PlanarView::new(width, height, &[y, cb, cr]).map_err(buffer_error),
    }
}

impl<'a> MonochromeAnimationFrame<'a, u8> {
    /// Borrow the grayscale and optional alpha planes as a validated
    /// [`zenpixels::PlanarView`] (8-bit).
    pub fn as_planar_view(
        &self,
        width: u32,
        height: u32,
    ) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
        mono_frame_to_planar(self, width, height)
    }
}

impl<'a> MonochromeAnimationFrame<'a, u16> {
    /// Borrow the 10-bit grayscale and optional alpha planes as a validated
    /// [`zenpixels::PlanarView`] ([`zenpixels::BitPacking::U10_LSB`]).
    pub fn as_planar_view(
        &self,
        width: u32,
        height: u32,
    ) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
        mono_frame_to_planar(self, width, height)
    }
}

fn mono_frame_to_planar<'a, T: PlanarAnimationSample>(
    frame: &MonochromeAnimationFrame<'a, T>,
    width: u32,
    height: u32,
) -> Result<zenpixels::PlanarView<'a>, At<EncodeError>> {
    use zenpixels::{PlanarView, PlaneRole};
    let y = build_plane_view(frame.y, PlaneRole::Y, width, height, frame.y_stride, false)?;
    match frame.alpha {
        Some(alpha) => {
            let a = build_plane_view(
                alpha,
                PlaneRole::Alpha,
                width,
                height,
                width as usize,
                false,
            )?;
            PlanarView::new(width, height, &[y, a]).map_err(buffer_error)
        }
        None => PlanarView::new(width, height, &[y]).map_err(buffer_error),
    }
}

fn animation_input_format(chroma_420: bool) -> super::StillInputFormat {
    if chroma_420 {
        super::StillInputFormat::Yuv420
    } else {
        super::StillInputFormat::Monochrome
    }
}

impl AvifEncoder {
    /// The key-frame interval this encoder will actually use for a colour
    /// track, which is not always the one the caller asked for.
    ///
    /// A MONOCHROME track is always all-intra: `encode_frame_impl` refuses an
    /// inter frame on that arm, because every inter gate in this repo is
    /// 4:2:0.
    ///
    /// AT ANY DEPTH ABOVE 8, a colour track is all-intra too:
    /// `encode_frame_impl` refuses an inter frame there, because the port's
    /// reconstruction disagrees with a decoder's on some 10-bit content.
    /// Coding key frames instead is the honest fallback -- a larger file,
    /// never a wrong one, and the same shape `bd10_tree_supported` uses for
    /// 10-bit OBMC. The refusal's own text carries the measurement. (The
    /// preset-6 floor this check used to mirror came off on 2026-09-15, when
    /// the OBMC neighbour-prediction stale-cache fix swept the whole preset
    /// ladder clean against aomdec.)
    ///
    /// LOSSLESS is all-intra as a product choice: a lossless animation is a
    /// sequence of lossless stills, which is what a caller asking for
    /// lossless wants anyway. (QP 0 inter frames are implemented at 8-bit
    /// since 2026-09-21 — `qp0_inter_gate.sh` — so this is pacing policy,
    /// not a refusal.)
    ///
    /// MONOCHROME is inter-eligible at 8 bits since 2026-09-21 —
    /// `mono_inter_gate.sh` pins encoder-recon == aomdec == dav1d with real
    /// nonzero MVs. The chroma-free inter path is the same funnel; mono
    /// simply has no chroma planes to predict, code or filter.
    fn animation_keyframes(&self, options: &AnimationOptions) -> Keyframes {
        if self.resolved_qp() != 0 && self.bit_depth <= 8 {
            options.keyframes
        } else {
            Keyframes::EveryFrame
        }
    }

    /// Encode an animated AVIF container from planar images. Dimensions and
    /// alpha presence must agree across frames. This initial path accepts
    /// 8-bit input and writes all-intra sequences with full AV1 headers.
    pub fn encode_animation_yuv420(
        &self,
        frames: &[AnimationFrame<'_>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_yuv420_with_options(
            frames,
            width,
            height,
            timing,
            &AnimationOptions::default(),
        )
    }

    /// Encode timed color and alpha samples with metadata and repetition.
    pub fn encode_animation_yuv420_with_options(
        &self,
        frames: &[AnimationFrame<'_>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_samples(frames, width, height, timing, options, true)
    }

    /// Encode native 10-bit color and alpha samples. Configure bit depth 10
    /// on the encoder. Samples are right-aligned values in `0..=1023`.
    pub fn encode_animation_yuv420_hbd(
        &self,
        frames: &[AnimationFrame<'_, u16>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_yuv420_hbd_with_options(
            frames,
            width,
            height,
            timing,
            &AnimationOptions::default(),
        )
    }

    /// Encode native 10-bit animation with container metadata and repetition.
    /// Partial frame edges are padded
    /// internally; the container and decoded frames retain the requested dimensions.
    pub fn encode_animation_yuv420_hbd_with_options(
        &self,
        frames: &[AnimationFrame<'_, u16>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_samples(frames, width, height, timing, options, true)
    }

    /// Encode 8-bit grayscale frames with optional alpha as a monochrome
    /// animated AVIF. Each frame is an independently decodable sync sample.
    pub fn encode_animation_mono(
        &self,
        frames: &[MonochromeAnimationFrame<'_>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_mono_with_options(
            frames,
            width,
            height,
            timing,
            &AnimationOptions::default(),
        )
    }

    /// Encode grayscale animation with metadata, spatial properties and repetition.
    pub fn encode_animation_mono_with_options(
        &self,
        frames: &[MonochromeAnimationFrame<'_>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_monochrome_animation_samples(frames, width, height, timing, options)
    }

    /// Encode native 10-bit grayscale and optional alpha. Configure bit depth
    /// 10 on the encoder. Coded levels retain all ten bits at every speed;
    /// mode decisions currently use the upper eight bits.
    pub fn encode_animation_mono_hbd(
        &self,
        frames: &[MonochromeAnimationFrame<'_, u16>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_animation_mono_hbd_with_options(
            frames,
            width,
            height,
            timing,
            &AnimationOptions::default(),
        )
    }

    /// Native 10-bit grayscale animation with metadata and repetition.
    pub fn encode_animation_mono_hbd_with_options(
        &self,
        frames: &[MonochromeAnimationFrame<'_, u16>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        self.encode_monochrome_animation_samples(frames, width, height, timing, options)
    }

    fn encode_monochrome_animation_samples<T: AnimationSample>(
        &self,
        frames: &[MonochromeAnimationFrame<'_, T>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let planes: Vec<_> = frames
            .iter()
            .map(|frame| AnimationFrame {
                y: frame.y,
                u: &[],
                v: &[],
                y_stride: frame.y_stride,
                alpha: frame.alpha,
                duration: frame.duration,
            })
            .collect();
        match self.encode_animation_samples(&planes, width, height, timing, options, false) {
            // The pipeline refuses one kind of monochrome inter frame
            // (`is_mono_inter_refusal`): coded-lossless ones, which a
            // near-lossless setting produces because the video-mode QP scaling
            // lowers inter frames below the key frame by a content-dependent
            // amount (measured 2026-09-25: cli qp <= 2, quality >= 97).
            // Monochrome is a Rust extension with no C reference; such an
            // animation is coded all-intra, which is what every monochrome
            // animation was before inter frames were enabled for it
            // (561267534).
            Err(error)
                if matches!(error.error(), EncodeError::UnsupportedConfig(why) if is_mono_inter_refusal(why))
                    && options.keyframes != Keyframes::EveryFrame =>
            {
                let mut all_key = options.clone();
                all_key.keyframes = Keyframes::EveryFrame;
                self.encode_animation_samples(&planes, width, height, timing, &all_key, false)
            }
            other => other,
        }
    }

    /// Encode an animated AVIF container from [`PlanarAnimationFrame`]s
    /// (monochrome `[Y]`, 4:2:0 or 4:4:4 `[Y, Cb, Cr]`, or 4:4:4
    /// identity `[R, G, B]`, with optional `PlaneRole::Alpha`).
    /// 4:4:4 uses independent sync samples. Native 10-bit 4:4:4 requires Ratchet.
    ///
    /// Supports 8-bit (`U8` + `Full`) and 10-bit (`U16` + `U10_LSB`) planes
    /// with arbitrary per-plane strides across all planes, including alpha.
    /// For 4:2:0, all frames must share Unknown, Left or TopLeft chroma siting.
    /// Effective CICP metadata (`color()`, `matrix_coefficients()`,
    /// `effective_range()`) must agree across frames; when an alpha plane is
    /// present, [`zenpixels::PlanarView::effective_alpha`] must agree across
    /// frames, [`zenpixels::AlphaMode::Opaque`] omits the alpha track without reading
    /// stored alpha samples, and non-opaque alpha must match
    /// [`AnimationOptions::with_premultiplied_alpha`].
    pub fn encode_animation_planar(
        &self,
        frames: &[PlanarAnimationFrame<'_>],
        timing: AnimationTiming,
        options: &AnimationOptions,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        use zenpixels::{AlphaMode, BitPacking, PlaneRole, SampleType};

        if frames.is_empty() || timing.timescale == 0 {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: 0,
                height: 0,
                reason: "animation needs at least one frame and a non-zero timescale",
            }));
        }
        let width = frames[0].view.width();
        let height = frames[0].view.height();
        let durations: Vec<u32> = frames.iter().map(|f| f.duration).collect();
        let raw_alpha = frames[0].view.plane_by_role(PlaneRole::Alpha).is_some();
        let first_alpha = frames[0].view.effective_alpha();
        let encode_alpha = raw_alpha && first_alpha != Some(AlphaMode::Opaque);
        self.validate_animation_common(width, height, &durations, encode_alpha, options)?;

        let first = &frames[0].view;
        let expected_color_count = first.planes().len() - usize::from(raw_alpha);
        let color_roles: &[PlaneRole] = if expected_color_count == 1
            && first.plane_by_role(PlaneRole::Y).is_some()
        {
            &[PlaneRole::Y]
        } else if expected_color_count == 3
            && first.plane_by_role(PlaneRole::Y).is_some()
            && first.plane_by_role(PlaneRole::Cb).is_some()
            && first.plane_by_role(PlaneRole::Cr).is_some()
        {
            &[PlaneRole::Y, PlaneRole::Cb, PlaneRole::Cr]
        } else if expected_color_count == 3
            && first.plane_by_role(PlaneRole::R).is_some()
            && first.plane_by_role(PlaneRole::G).is_some()
            && first.plane_by_role(PlaneRole::B).is_some()
        {
            &[PlaneRole::R, PlaneRole::G, PlaneRole::B]
        } else {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encode_animation_planar accepts [Y], [Y, Cb, Cr], or identity [R, G, B] with optional Alpha",
            )));
        };
        let input_format = match (expected_color_count, self.chroma_subsampling) {
            (1, _) => StillInputFormat::Monochrome,
            (_, ChromaSubsampling::Yuv420) => StillInputFormat::Yuv420,
            (_, ChromaSubsampling::Yuv444) => StillInputFormat::Yuv444,
        };
        let chroma_420 = input_format == StillInputFormat::Yuv420;
        let keyframes = if input_format == StillInputFormat::Yuv444 {
            Keyframes::EveryFrame
        } else {
            self.animation_keyframes(options)
        };
        self.validate_animation_input(input_format, keyframes)?;
        let chroma_sample_position = if chroma_420 {
            svtav1_encoder::pipeline::av1_chroma_sample_position(first.chroma_siting())
                .map_err(|why| whereat::at!(EncodeError::UnsupportedConfig(why)))?
        } else {
            0
        };

        let effective_cicp = self.effective_cicp_for_planar(first);
        if color_roles[0] == PlaneRole::R
            && (input_format != StillInputFormat::Yuv444 || effective_cicp.matrix_coefficients != 0)
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "planar RGB animation requires 4:4:4 and CICP matrix_coefficients == 0 (Identity/RGB)",
            )));
        }
        self.validate_color(input_format, effective_cicp)?;

        if raw_alpha {
            match (first_alpha, options.premultiplied_alpha) {
                (Some(AlphaMode::Premultiplied), false) => {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "PlanarView carries AlphaMode::Premultiplied; set AnimationOptions::premultiplied_alpha = true or convert to straight alpha",
                    )));
                }
                (Some(AlphaMode::Straight | AlphaMode::Opaque), true) => {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "AnimationOptions::premultiplied_alpha conflicts with non-premultiplied PlanarView alpha association",
                    )));
                }
                _ => {}
            }
        }

        for frame in frames {
            let v = &frame.view;
            if self.effective_cicp_for_planar(v) != effective_cicp {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "all animation frames must resolve to the same CICP color description",
                )));
            }
            if chroma_420 && v.chroma_siting() != frames[0].view.chroma_siting() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "all animation frames must declare the same 4:2:0 chroma siting",
                )));
            }
            if raw_alpha && v.effective_alpha() != first_alpha {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "all animation frames must agree on alpha association mode",
                )));
            }
            if v.width() != width || v.height() != height {
                return Err(whereat::at!(EncodeError::InvalidDimensions {
                    width: v.width(),
                    height: v.height(),
                    reason: "all animation frames must have the same dimensions",
                }));
            }
            let frame_has_alpha = v.plane_by_role(PlaneRole::Alpha).is_some();
            if frame_has_alpha != raw_alpha {
                return Err(whereat::at!(EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason: "animation frames must agree on alpha plane presence",
                }));
            }
            let color_count = v.planes().len() - usize::from(frame_has_alpha);
            if color_count != expected_color_count
                || color_roles
                    .iter()
                    .any(|&role| v.plane_by_role(role).is_none())
            {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "all animation frames must use the same color plane roles",
                )));
            }
            for p in v.planes() {
                let role = p.format().role();
                let expected_divisors =
                    if chroma_420 && matches!(role, PlaneRole::Cb | PlaneRole::Cr) {
                        (2, 2)
                    } else {
                        (1, 1)
                    };
                if p.format().subsampling_divisors() != expected_divisors {
                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                        "animation plane subsampling must match the configured color layout and alpha must be full-resolution",
                    )));
                }
                let sample = p.format().sample();
                let packing = p.format().packing().canonicalize(sample);
                match self.bit_depth {
                    8 if sample == SampleType::U8 && packing == BitPacking::Full => {}
                    10 if sample == SampleType::U16 && packing == BitPacking::U10_LSB => {
                        if role != PlaneRole::Alpha || encode_alpha {
                            for r in 0..p.height() {
                                let row = p.row_as::<u16>(r).map_err(buffer_error)?;
                                if row.iter().any(|&s| s >= 1024) {
                                    return Err(whereat::at!(EncodeError::UnsupportedConfig(
                                        "animation sample exceeds the configured bit depth",
                                    )));
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(whereat::at!(EncodeError::UnsupportedConfig(
                            "animation planar input sample type/packing must match configured bit depth (U8+Full or U16+U10_LSB)",
                        )));
                    }
                }
            }
        }

        let enc = self.clone().with_cicp(effective_cicp);
        let encode_with_keyframes = |keyframes: Keyframes| -> Result<Vec<u8>, At<EncodeError>> {
            let (mut color, mut alpha) = enc.build_animation_pipelines(
                width,
                height,
                timing,
                &durations,
                input_format,
                chroma_sample_position,
                keyframes,
            );
            let mut colors = Vec::with_capacity(frames.len());
            let mut alphas = Vec::with_capacity(if encode_alpha { frames.len() } else { 0 });
            for frame in frames {
                let v = &frame.view;
                let mut planes = [v.planes()[0]; 3];
                for (plane, &role) in planes.iter_mut().zip(color_roles) {
                    *plane = v
                        .plane_by_role(role)
                        .expect("color plane presence validated");
                }
                let color_view =
                    zenpixels::PlanarView::new(width, height, &planes[..color_roles.len()])
                        .map_err(buffer_error)?;

                colors.push(
                    color
                        .try_encode_planar(&color_view)
                        .map_err(Self::from_pipeline_error)?,
                );
                if encode_alpha && let Some(a) = v.plane_by_role(PlaneRole::Alpha) {
                    let y_fmt = zenpixels::PlaneFormat::new(PlaneRole::Y, a.format().sample())
                        .try_with_packing(a.format().packing())
                        .map_err(|error| whereat::at!(EncodeError::Layout(error)))?;
                    let (alpha_bytes, alpha_stride) = a.to_strided_bytes().map_err(buffer_error)?;
                    let alpha_as_y = zenpixels::PlaneView::new(
                        &alpha_bytes,
                        a.width(),
                        a.height(),
                        alpha_stride,
                        y_fmt,
                    )
                    .map_err(buffer_error)?;
                    let alpha_view = zenpixels::PlanarView::new(width, height, &[alpha_as_y])
                        .map_err(buffer_error)?;
                    let encoded_alpha = alpha
                        .try_encode_planar(&alpha_view)
                        .map_err(Self::from_pipeline_error)?;
                    alphas.push(encoded_alpha);
                }
            }
            enc.mux_animation(
                width,
                height,
                timing,
                &durations,
                options,
                input_format,
                encode_alpha,
                keyframes,
                color.chroma_sample_position,
                color.rc_config.framerate,
                alpha.rc_config.framerate,
                &colors,
                &alphas,
            )
        };

        match encode_with_keyframes(keyframes) {
            Err(error)
                if input_format == StillInputFormat::Monochrome
                    && matches!(error.error(), EncodeError::UnsupportedConfig(why) if is_mono_inter_refusal(why))
                    && keyframes != Keyframes::EveryFrame =>
            {
                encode_with_keyframes(Keyframes::EveryFrame)
            }
            other => other,
        }
    }

    fn validate_animation_input(
        &self,
        input_format: StillInputFormat,
        keyframes: Keyframes,
    ) -> Result<(), At<EncodeError>> {
        self.validate_input_format(input_format, keyframes.intra_period() == 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_animation_common(
        &self,
        width: u32,
        height: u32,
        durations: &[u32],
        has_alpha: bool,
        options: &AnimationOptions,
    ) -> Result<(), At<EncodeError>> {
        self.validate_configuration()?;
        if width == 0 || height == 0 || width > 65535 || height > 65535 {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "animation needs frames, a non-zero timescale and dimensions in 1..=65535",
            }));
        }
        let duration = durations
            .iter()
            .try_fold(0u64, |sum, &d| {
                if d == 0 {
                    None
                } else {
                    sum.checked_add(u64::from(d))
                }
            })
            .ok_or(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "animation frame needs non-zero duration and valid total duration",
            }))?;
        if let RepetitionCount::Finite(count) = options.repetition {
            duration
                .checked_mul(u64::from(count) + 1)
                .filter(|&value| value != u64::MAX)
                .ok_or(whereat::at!(EncodeError::UnsupportedConfig(
                    "repeated animation duration overflow",
                )))?;
        }
        if options
            .crop
            .is_some_and(|crop| crop.to_clean_aperture(width, height).is_none())
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "crop rectangle must be nonempty and within the image",
            )));
        }
        if options.rotation.is_some_and(|r| r > 3) || options.mirror.is_some_and(|m| m > 1) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "rotation must be 0..=3 and mirror axis must be 0..=1",
            )));
        }
        if options
            .pixel_aspect_ratio
            .is_some_and(|p| p.h_spacing == 0 || p.h_spacing != p.v_spacing)
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "AVIF pixel aspect ratio must be positive and 1:1",
            )));
        }
        if options.amve.is_some_and(|v| !v.is_valid()) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "amve needs nonzero illuminance and chromaticities in 0..=50000",
            )));
        }
        if options.cclv.is_some_and(|v| !v.is_valid()) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "cclv needs a field, primaries in -5000000..=5000000, and min <= avg <= max",
            )));
        }
        if options.premultiplied_alpha && !has_alpha {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "premultiplied animation requires alpha",
            )));
        }
        if !matches!(self.bit_depth, 8 | 10) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "animation supports 8- or 10-bit only (12-bit Profile 2 is supported for stills)",
            )));
        }
        for bytes in [&options.icc, &options.exif, &options.xmp]
            .into_iter()
            .flatten()
        {
            if bytes.is_empty() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "metadata payload must not be empty"
                )));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_animation_pipelines(
        &self,
        width: u32,
        height: u32,
        timing: AnimationTiming,
        durations: &[u32],
        input_format: StillInputFormat,
        chroma_sample_position: u8,
        keyframes: Keyframes,
    ) -> (
        svtav1_encoder::pipeline::EncodePipeline<'static>,
        svtav1_encoder::pipeline::EncodePipeline<'static>,
    ) {
        let chroma_format = match input_format {
            StillInputFormat::Monochrome => None,
            StillInputFormat::Yuv420 => Some(ChromaFormat::Yuv420),
            StillInputFormat::Yuv444 => Some(ChromaFormat::Yuv444),
        };
        let mut color = self
            .build_pipeline_gop(width, height, keyframes.intra_period())
            .with_chroma_format(chroma_format)
            .with_chroma_sample_position(chroma_sample_position)
            .with_image_sequence();
        // Alpha values are full-range monochrome coverage, without color
        // matrix/primaries/transfer tags, grain, or HDR metadata.
        let mut alpha_settings = self.clone();
        alpha_settings.film_grain = Default::default();
        alpha_settings.clear_metadata();
        alpha_settings.color_primaries = 2;
        alpha_settings.transfer_characteristics = 2;
        alpha_settings.matrix_coefficients = 2;
        alpha_settings.full_range = true;
        alpha_settings.enhancements = Default::default();
        if alpha_settings.tune == super::SvtTune::Vmaf {
            alpha_settings.tune = super::SvtTune::Psnr;
        }
        #[cfg(feature = "__expert")]
        {
            alpha_settings.chroma_q_override = None;
        }
        let mut alpha = alpha_settings
            .build_pipeline(width, height)
            .with_image_sequence();
        alpha.hdr.noise_strength = 0;
        let fps = f64::from(timing.timescale) / f64::from(*durations.iter().min().unwrap());
        color.rc_config.framerate = fps;
        alpha.rc_config.framerate = fps;
        (color, alpha)
    }

    #[allow(clippy::too_many_arguments)]
    fn mux_animation(
        &self,
        width: u32,
        height: u32,
        timing: AnimationTiming,
        durations: &[u32],
        options: &AnimationOptions,
        input_format: StillInputFormat,
        has_alpha: bool,
        keyframes: Keyframes,
        chroma_sample_position: u8,
        color_fps: f64,
        alpha_fps: f64,
        colors: &[Vec<u8>],
        alphas: &[Vec<u8>],
    ) -> Result<Vec<u8>, At<EncodeError>> {
        let color_seq = sequence_header(&colors[0])?;
        let alpha_seq = if has_alpha {
            Some(sequence_header(&alphas[0])?)
        } else {
            None
        };
        let mut cfg = Av1CBox::default();
        cfg.high_bitdepth = self.bit_depth > 8;
        cfg.monochrome = input_format == StillInputFormat::Monochrome;
        let high_profile = input_format == StillInputFormat::Yuv444;
        cfg.seq_profile = u8::from(high_profile);
        cfg.chroma_subsampling_x = !high_profile;
        cfg.chroma_subsampling_y = !high_profile;
        cfg.chroma_sample_position = chroma_sample_position;
        cfg.seq_level_idx_0 =
            svtav1_encoder::entropy::obu::compute_seq_level_idx(width, height, color_fps);
        let mut mux = AnimatedImage::new();
        mux.set_timescale(timing.timescale).set_color_config(cfg);
        mux.set_repetition_count(options.repetition)
            .set_color_description(
                u16::from(self.color_primaries),
                u16::from(self.transfer_characteristics),
                u16::from(self.matrix_coefficients),
                self.full_range,
            )
            .set_premultiplied_alpha(options.premultiplied_alpha);
        if let Some(icc) = options.icc.as_ref() {
            mux.set_icc_profile(icc.clone());
        }
        if let Some(exif) = options.exif.as_ref() {
            mux.set_exif(exif.clone());
        }
        if let Some(xmp) = options.xmp.as_ref() {
            mux.set_xmp(xmp.clone());
        }
        if let Some(crop) = options.crop {
            mux.set_crop(crop);
        }
        if let Some(rotation) = options.rotation {
            mux.set_rotation(rotation);
        }
        if let Some(mirror) = options.mirror {
            mux.set_mirror(mirror);
        }
        if let Some(pasp) = options.pixel_aspect_ratio {
            mux.set_pixel_aspect_ratio(pasp.h_spacing, pasp.v_spacing);
        }
        if let Some(clli) = options.clli {
            mux.set_clli(clli);
        }
        if let Some(mdcv) = options.mdcv {
            mux.set_mdcv(mdcv);
        }
        if let Some(amve) = options.amve {
            mux.set_amve(amve);
        }
        if let Some(cclv) = options.cclv {
            mux.set_cclv(cclv);
        }

        if has_alpha {
            let mut cfg = Av1CBox::default();
            cfg.high_bitdepth = self.bit_depth > 8;
            cfg.monochrome = true;
            cfg.seq_level_idx_0 =
                svtav1_encoder::entropy::obu::compute_seq_level_idx(width, height, alpha_fps);
            mux.set_alpha_config(cfg);
        }
        let delimiter = svtav1_encoder::entropy::obu::write_temporal_delimiter();
        let samples: Vec<_> = durations
            .iter()
            .enumerate()
            .map(|(i, &duration)| {
                let sample = AnimFrame::new(
                    colors[i]
                        .strip_prefix(delimiter.as_slice())
                        .unwrap_or(&colors[i]),
                    duration,
                )
                .with_sync(keyframes.is_key(i));
                if has_alpha {
                    sample.with_alpha(
                        alphas[i]
                            .strip_prefix(delimiter.as_slice())
                            .unwrap_or(&alphas[i]),
                    )
                } else {
                    sample
                }
            })
            .collect();
        mux.try_serialize(width, height, &samples, &color_seq, alpha_seq.as_deref())
            .map_err(mux_error)
    }

    fn encode_animation_samples<T: AnimationSample>(
        &self,
        frames: &[AnimationFrame<'_, T>],
        width: u32,
        height: u32,
        timing: AnimationTiming,
        options: &AnimationOptions,
        chroma_420: bool,
    ) -> Result<Vec<u8>, At<EncodeError>> {
        if self.chroma_subsampling == super::ChromaSubsampling::Yuv444 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "4:4:4 animation requires encode_animation_planar",
            )));
        }
        if self.bit_depth != T::BIT_DEPTH {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "animation input sample type must match the configured bit depth",
            )));
        }
        if frames.is_empty()
            || timing.timescale == 0
            || width == 0
            || height == 0
            || width > 65535
            || height > 65535
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width,
                height,
                reason: "animation needs frames, a non-zero timescale and dimensions in 1..=65535",
            }));
        }
        let duration = frames
            .iter()
            .try_fold(0u64, |sum, frame| {
                sum.checked_add(u64::from(frame.duration))
            })
            .ok_or(whereat::at!(EncodeError::UnsupportedConfig(
                "animation duration overflow",
            )))?;
        if let RepetitionCount::Finite(count) = options.repetition {
            duration
                .checked_mul(u64::from(count) + 1)
                .filter(|&value| value != u64::MAX)
                .ok_or(whereat::at!(EncodeError::UnsupportedConfig(
                    "repeated animation duration overflow",
                )))?;
        }
        let has_alpha = frames[0].alpha.is_some();
        let durations: Vec<u32> = frames.iter().map(|f| f.duration).collect();
        self.validate_animation_common(width, height, &durations, has_alpha, options)?;

        let keyframes = self.animation_keyframes(options);
        let input_format = animation_input_format(chroma_420);
        self.validate_animation_input(input_format, keyframes)?;
        self.validate_color(input_format, self.cicp())?;

        let n = width as usize * height as usize;
        let cn = if chroma_420 {
            (width as usize).div_ceil(2) * (height as usize).div_ceil(2)
        } else {
            0
        };
        // Validate the entire submission before encoding any picture.
        for frame in frames {
            if frame
                .y
                .iter()
                .chain(frame.u)
                .chain(frame.v)
                .chain(frame.alpha.unwrap_or(&[]))
                .any(|&sample| !T::in_range(sample))
            {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "animation sample exceeds the configured bit depth",
                )));
            }
            let stride = u32::try_from(frame.y_stride).map_err(|_| {
                whereat::at!(EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason: "animation luma stride exceeds u32",
                })
            })?;
            self.validate_dimensions(frame.y.len(), width, height, stride)?;
            if frame.duration == 0
                || frame.u.len() < cn
                || frame.v.len() < cn
                || frame.alpha.is_some() != has_alpha
                || frame.alpha.is_some_and(|a| a.len() < n)
            {
                return Err(whereat::at!(EncodeError::InvalidDimensions {
                    width,
                    height,
                    reason: "animation frame needs non-zero duration, complete chroma and alpha planes, and consistent alpha presence",
                }));
            }
        }
        let (mut color, mut alpha) = self.build_animation_pipelines(
            width,
            height,
            timing,
            &durations,
            input_format,
            0,
            keyframes,
        );
        let mut colors = Vec::with_capacity(frames.len());
        let mut alphas = Vec::with_capacity(frames.len());
        for frame in frames {
            colors.push(if chroma_420 {
                T::encode_color(&mut color, frame)?
            } else {
                T::encode_mono(&mut color, frame.y, frame.y_stride)?
            });
            if let Some(a) = frame.alpha {
                alphas.push(T::encode_mono(&mut alpha, a, width as usize)?);
            }
        }
        self.mux_animation(
            width,
            height,
            timing,
            &durations,
            options,
            input_format,
            has_alpha,
            keyframes,
            color.chroma_sample_position,
            color.rc_config.framerate,
            alpha.rc_config.framerate,
            &colors,
            &alphas,
        )
    }
}

// These are trusted encoder-produced OBUs. Still check their bounds so a
// future writer change cannot turn a missing header into malformed av1C data.
trait AnimationSample: Copy {
    const BIT_DEPTH: u8;
    fn in_range(value: Self) -> bool;
    fn encode_color(
        pipe: &mut svtav1_encoder::pipeline::EncodePipeline,
        frame: &AnimationFrame<'_, Self>,
    ) -> Result<Vec<u8>, At<EncodeError>>;
    fn encode_mono(
        pipe: &mut svtav1_encoder::pipeline::EncodePipeline,
        alpha: &[Self],
        stride: usize,
    ) -> Result<Vec<u8>, At<EncodeError>>;
}

macro_rules! animation_sample {
    ($sample:ty, $depth:expr, $color:ident, $alpha:ident) => {
        impl AnimationSample for $sample {
            const BIT_DEPTH: u8 = $depth;
            fn in_range(value: Self) -> bool {
                u32::from(value) < (1u32 << $depth)
            }
            fn encode_color(
                pipe: &mut svtav1_encoder::pipeline::EncodePipeline,
                frame: &AnimationFrame<'_, Self>,
            ) -> Result<Vec<u8>, At<EncodeError>> {
                pipe.$color(frame.y, frame.u, frame.v, frame.y_stride)
                    .map_err(AvifEncoder::from_pipeline_error)
            }
            fn encode_mono(
                pipe: &mut svtav1_encoder::pipeline::EncodePipeline,
                alpha: &[Self],
                stride: usize,
            ) -> Result<Vec<u8>, At<EncodeError>> {
                pipe.$alpha(alpha, stride)
                    .map_err(AvifEncoder::from_pipeline_error)
            }
        }
    };
}
animation_sample!(u8, 8, try_encode_frame_420, try_encode_frame);
animation_sample!(u16, 10, try_encode_frame_420_hbd, try_encode_frame_hbd);

fn sequence_header(data: &[u8]) -> Result<Vec<u8>, At<EncodeError>> {
    let mut pos = 0;
    while pos < data.len() {
        let start = pos;
        let header = data[pos];
        pos += 1;
        if header & 4 != 0 {
            pos += 1;
        }
        if header & 2 == 0 {
            break;
        }
        let mut len = 0usize;
        let mut complete = false;
        for shift in (0..56).step_by(7) {
            let Some(&b) = data.get(pos) else {
                break;
            };
            pos += 1;
            len |= usize::from(b & 127)
                .checked_shl(shift)
                .unwrap_or(usize::MAX);
            if b & 128 == 0 {
                complete = true;
                break;
            }
        }
        let Some(end) = pos
            .checked_add(len)
            .filter(|&v| complete && v <= data.len())
        else {
            break;
        };
        if (header >> 3) & 15 == 1 {
            return Ok(data[start..end].to_vec());
        }
        pos = end;
    }
    Err(whereat::at!(EncodeError::MissingSequenceHeader))
}

#[cfg(test)]
// Explicit path: this file is itself loaded by `#[path]` from avif.rs, and
// rustfmt resolves a bare `mod tests;` here to src/tests.rs.
#[path = "animation/tests.rs"]
mod tests;
