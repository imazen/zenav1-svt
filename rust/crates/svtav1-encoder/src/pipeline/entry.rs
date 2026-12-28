use super::*;

/// Checked minimum slice length required to read a `width x height` plane at `stride`
/// without overlapping rows (`stride >= width`) or arithmetic overflow.
pub(crate) fn checked_strided_plane_len(
    width: usize,
    height: usize,
    stride: usize,
) -> Option<usize> {
    if width == 0 || height == 0 || stride < width {
        return None;
    }
    (height - 1).checked_mul(stride)?.checked_add(width)
}

/// Validate a strided plane's dims, minimum stride (`stride >= width`), and slice length.
pub(crate) fn validate_strided_plane(
    plane_len: usize,
    width: usize,
    height: usize,
    stride: usize,
) -> bool {
    checked_strided_plane_len(width, height, stride).is_some_and(|req| plane_len >= req)
}

fn validate_hbd_strided_samples(
    plane: &[u16],
    width: usize,
    height: usize,
    stride: usize,
    max: u16,
    stop: &dyn Stop,
) -> EncodeResult<()> {
    for r in 0..height {
        if (r & 255) == 0 {
            crate::stop_check(stop)?;
        }
        let row = &plane[r * stride..r * stride + width];
        if row.iter().any(|&s| s >= max) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "hbd source carries a sample above the configured bit depth",
            )));
        }
    }
    Ok(())
}

impl EncodePipeline<'_> {
    /// Encode a single frame through the full pipeline (monochrome).
    ///
    /// Returns the encoded bitstream data and updates internal state.
    ///
    /// `y_plane` is (true_w x true_h) at `y_stride`, where the TRUE dims are
    /// what the caller passed to [`Self::new`]. When those differ from the
    /// ALIGNED encode dims the plane is edge-replicated up to the aligned grid
    /// here, exactly as [`Self::encode_frame_420`] does it (C
    /// `pad_input_picture`, pic_operators.c:561); for 8-aligned inputs this is
    /// a zero-copy pass-through and the emitted bytes are unchanged.
    pub fn encode_frame(&mut self, y_plane: &[u8], y_stride: usize) -> Vec<u8> {
        // The non-PD0 search now carries a square root through partial SBs
        // and codes the same forced-edge syntax as the entropy walk.
        // Additive fallible core (Feature 1+3). This wrapper KEEPS its exact
        // signature and panicking contract: with the default `Unstoppable`
        // token and the infallible-alloc feature default, the core cannot
        // return `Err` on the trusted path, so `.expect()` never fires and the
        // emitted bytes are unchanged. Callers wanting graceful OOM /
        // cancellation use `try_encode_frame`.
        //
        // "Trusted path" EXCLUDES an unsupported configuration. The config
        // choke point refuses `RcMode::Vbr` (first-pass statistics are not
        // ported) and `RcMode::Cbr` outside LOW_DELAY (C's own envelope),
        // so a caller that builds the pipeline with one and then uses this
        // infallible wrapper panics HERE instead of silently receiving a
        // stream the port never meant to emit. That is the intended trade —
        // a panic is loud, a mislabeled bitstream is not — but the message
        // must say so rather than claim infallibility.
        self.encode_frame_mono_core(y_plane, y_stride, None).expect(
            "encode_frame is infallible on the default/trusted path; an \
                 UnsupportedConfig here means the pipeline was built with a \
                 configuration this port refuses (e.g. RcMode::Vbr or \
                 non-LOW_DELAY Cbr, issue #22) — use try_encode_frame to \
                 handle it as an error",
        )
    }

    /// Fallible core of the MONOCHROME path: the same TRUE -> ALIGNED edge
    /// replication [`Self::encode_frame_420_core`] performs, then the shared
    /// `encode_frame_impl`. Shared by [`Self::encode_frame`] and
    /// [`Self::try_encode_frame`], which both validate before calling in.
    ///
    /// # Why this exists (and what it replaced)
    ///
    /// Until now the mono entry points REFUSED `width != true_width` outright
    /// — "arbitrary-dims padding is wired on the 4:2:0 path only". The padding
    /// is not 4:2:0-specific: `encode_frame_impl` already takes the padded
    /// plane at the ALIGNED stride and signals `true_width`/`true_height` in
    /// the frame header, and the mono arm differs from the 4:2:0 arm only in
    /// plane count. The refusal cost the AVIF alpha case: an alpha plane is a
    /// MONOCHROME AV1 image at the picture's own, arbitrary size, and
    /// `AvifEncoder::encode_y8` worked around the refusal by pre-padding to a
    /// multiple of 64 while still reporting the caller's true size — so the
    /// coded frame and the size the container would announce DISAGREED for
    /// every non-64-multiple gray image.
    ///
    /// # Evidence tier
    ///
    /// TIER 3, and it can never be better: C v4.2.0 has no monochrome mode at
    /// all (`verify_settings` rejects any `encoder_color_format` other than
    /// `EB_YUV420`, `Globals/enc_settings.c:473`), so there is no byte oracle
    /// for ANY mono cell. The oracle used here is the one the repo already
    /// uses for mono geometry bugs (`tools/regression_spotcheck.sh`'s
    /// `monoReconEq`): the encoder's FINAL reconstruction must equal the
    /// reference decoder's output, plus decodability under aomdec and dav1d.
    pub(super) fn encode_frame_mono_core(
        &mut self,
        y: &[u8],
        y_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> crate::EncodeResult<Vec<u8>> {
        if let Some(why) = self.color_config_error(true) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        if let Some(why) = self.vmaf_config_error(false) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let (aw, ah) = (self.width as usize, self.height as usize);
        if aw == tw && ah == th {
            // Natively 8-aligned: pass through unchanged (byte-identical to
            // every mono stream this encoder has ever emitted).
            return self.encode_frame_impl(y, y_stride, None, None, filter_refiner);
        }
        let y_pad = pad_plane_replicate(y, y_stride, tw, th, aw, ah)?;
        self.encode_frame_impl(&y_pad, aw, None, None, filter_refiner)
    }

    /// Encode a single 4:2:0 still/key frame (NumPlanes=3).
    ///
    /// `u`/`v` are (true_w/2 x true_h/2) planes at stride `true_w/2`, and
    /// `y` is (true_w x true_h) at `y_stride`, where the TRUE dims are what
    /// the caller passed to [`Self::new`]. When those differ from the
    /// ALIGNED encode dims (task #95), the planes are edge-replicated up to
    /// the aligned grid here (C `pad_input_picture`, pic_operators.c:561);
    /// for 8-aligned inputs this is a zero-copy pass-through.
    /// Requires `chroma_420` to be enabled via [`Self::with_chroma_420`].
    pub fn encode_frame_420(&mut self, y: &[u8], u: &[u8], v: &[u8], y_stride: usize) -> Vec<u8> {
        assert!(
            self.chroma_420,
            "encode_frame_420 requires the pipeline to be built with with_chroma_420(true)"
        );
        let iw = if self.superres_denom.is_some() {
            self.upscaled_width as usize
        } else {
            self.true_width as usize
        };
        let th = self.true_height as usize;
        // Input chroma dims (4:2:0 ceiling at the input width — upscaled under superres).
        let (icw, ich) = (iw.div_ceil(2), th.div_ceil(2));
        let cn_true = icw * ich;
        assert!(
            u.len() >= cn_true && v.len() >= cn_true,
            "u/v planes must be (input_w/2 x true_h/2)"
        );
        // Delegate through the strided core so tight and strided share one code path.
        self.try_encode_frame_420_strided(y, y_stride, u, icw, v, icw)
            .expect(
                "encode_frame_420 is infallible on the default/trusted path; an \
                 UnsupportedConfig here means the pipeline was built with a \
                 configuration this port refuses (e.g. RcMode::Vbr or \
                 non-LOW_DELAY Cbr, issue #22) — use try_encode_frame_420 to \
                 handle it as an error",
            )
    }

    /// Fallible core of the 4:2:0 path (TRUE->ALIGNED padding + the shared
    /// `encode_frame_impl`). Shared by the panicking [`Self::encode_frame_420`]
    /// wrapper and the fallible [`Self::try_encode_frame_420`] /
    /// [`Self::try_encode_frame_420_strided`]; callers validate the chroma flag
    /// and plane sizes before calling in.
    pub(super) fn encode_frame_420_core(
        &mut self,
        y: &[u8],
        y_stride: usize,
        chroma: StridedChroma<'_>,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        let result = self.encode_frame_420_prepared(y, y_stride, chroma, filter_refiner);
        // Also clear on errors before encode_frame_impl takes these fields.
        self.prepared_grain = None;
        self.hbd_source = None;
        self.hbd_superres_src = None;
        result
    }

    pub(super) fn encode_frame_420_prepared(
        &mut self,
        y: &[u8],
        y_stride: usize,
        chroma: StridedChroma<'_>,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> crate::EncodeResult<Vec<u8>> {
        if let Some(why) = self.chroma_format_support_error() {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        if let Some(why) = self.color_config_error(false) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        if let Some(why) = self.vmaf_config_error(true) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        self.validate_film_grain()?;
        self.prepared_grain = None;
        let _y_vmaf;
        let (y_ref, y_stride_ref) = if self.hdr.tune == crate::tune::TUNE_VMAF {
            // Preprocess at the caller's full upscaled width so both film grain
            // and superres downscaling see the sharpened full-resolution plane.
            let (uw, th) = (self.upscaled_width as usize, self.true_height as usize);
            let mut buf = crate::vecpool::try_zeroed_vec::<u8>(uw * th)?;
            for r in 0..th {
                buf[r * uw..(r + 1) * uw].copy_from_slice(&y[r * y_stride..r * y_stride + uw]);
            }
            self.vmaf_sharpening_amount = crate::port_tune_vmaf::preprocess_frame(
                &mut buf,
                uw,
                uw,
                th,
                u32::from(self.rc_config.qp),
            )
            .sharpening_amount;
            _y_vmaf = buf;
            (_y_vmaf.as_slice(), uw)
        } else {
            self.vmaf_sharpening_amount = 0;
            (y, y_stride)
        };
        let prepared = self.prepare_film_grain(y_ref, y_stride_ref, chroma)?;
        if self.superres_denom.is_none()
            && let Some((planes, stride)) = prepared.as_ref()
        {
            return self.encode_frame_impl(
                &planes[0],
                *stride,
                Some(StridedChroma::tight(
                    &planes[1],
                    &planes[2],
                    stride.div_ceil(2),
                )),
                None,
                filter_refiner,
            );
        }
        let prepared_chroma;
        let (y, y_stride, chroma) = match prepared.as_ref() {
            Some((planes, stride)) => {
                prepared_chroma = StridedChroma::tight(&planes[1], &planes[2], stride.div_ceil(2));
                (planes[0].as_slice(), *stride, prepared_chroma)
            }
            None => (y_ref, y_stride_ref, chroma),
        };
        let downscaled = self.superres_downscale_420(y, y_stride, chroma)?;
        let downscaled_chroma;
        let (y, y_stride, chroma) = match downscaled.as_ref() {
            Some((yd, ud, vd)) => {
                let cw = (self.true_width as usize).div_ceil(2);
                downscaled_chroma = StridedChroma::tight(ud, vd, cw);
                (yd.as_slice(), self.true_width as usize, downscaled_chroma)
            }
            None => (y, y_stride, chroma),
        };
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let (aw, ah) = (self.width as usize, self.height as usize);
        debug_assert!(
            aw % crate::frame_geom::MIN_BLOCK_SIZE == 0
                && ah % crate::frame_geom::MIN_BLOCK_SIZE == 0,
            "aligned dims must be 8-aligned; got {aw}x{ah} for true {tw}x{th}"
        );
        // TRUE chroma dims — format-derived (ChromaFormat's ceiling);
        // at Yuv420 this is exactly `div_ceil(2)`, byte-identical.
        let fmt = self
            .chroma_format
            .unwrap_or(svtav1_types::chroma::ChromaFormat::Yuv420);
        let (tcw, tch) = (fmt.chroma_width(tw), fmt.chroma_height(th));
        if aw == tw && ah == th {
            // Natively 8-aligned: pass through unchanged (byte-identical to
            // the pre-#95 path on tight inputs).
            return self.encode_frame_impl(y, y_stride, Some(chroma), None, filter_refiner);
        }
        // Pad TRUE -> ALIGNED. C replicates the last valid column, then the
        // last valid row (incl. the new right pad); the per-pixel min-clamp
        // in `pad_plane_replicate` is equivalent for a rectangular region.
        let (acw, ach) = (fmt.chroma_width(aw), fmt.chroma_height(ah));
        let y_pad = pad_plane_replicate(y, y_stride, tw, th, aw, ah)?;
        let u_pad = pad_plane_replicate(chroma.u, chroma.u_stride, tcw, tch, acw, ach)?;
        let v_pad = pad_plane_replicate(chroma.v, chroma.v_stride, tcw, tch, acw, ach)?;
        self.encode_frame_impl(
            &y_pad,
            aw,
            Some(StridedChroma::tight(&u_pad, &v_pad, acw)),
            None,
            filter_refiner,
        )
    }

    /// Fallible twin of [`Self::encode_frame`] (Feature 1 + 2).
    ///
    /// Byte-identical to [`Self::encode_frame`] on success. The difference is
    /// purely at the boundary: the legacy `assert!`s become typed
    /// [`EncodeError`]s, and the cooperative cancellation token
    /// ([`Self::stop`]) is checked once at entry. The legacy method is left
    /// untouched. Internally this calls the same fallible `encode_frame_impl`;
    /// its configuration, allocation and cancellation errors propagate.
    pub fn try_encode_frame(&mut self, y_plane: &[u8], y_stride: usize) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_with_refiner(y_plane, y_stride, None)
    }

    pub(super) fn try_encode_frame_with_refiner(
        &mut self,
        y_plane: &[u8],
        y_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if let Some(e) = self.ra_entry_error("try_encode_frame") {
            return Err(e);
        }
        // (a) Validate the true input extent. Padding is performed in
        // encode_frame_mono_core; both partition paths handle partial SBs.
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        if !validate_strided_plane(y_plane.len(), tw, th, y_stride) {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "monochrome luma plane must cover the true dims at y_stride",
            }));
        }
        // (b) Feature 1 entry stop-check (frame-granular).
        self.stop_ref()
            .check()
            .map_err(EncodeError::from)
            .map_err(whereat::at)?;
        // (c) The fallible core (asserts above pre-satisfied). Its own in-loop
        // stop-checks + fallible allocations propagate here as `Err` instead of
        // panicking/aborting; on success the bytes match `encode_frame`.
        self.encode_frame_mono_core(y_plane, y_stride, filter_refiner)
    }

    /// Fallible twin of [`Self::encode_frame_420`] (Feature 1 + 2), with tightly
    /// packed chroma planes (`u_stride == v_stride == ceil(true_w / 2)`).
    ///
    /// Under [`crate::port_picstruct::PredStructure::RandomAccess`], a
    /// pre-commit failure (such as cancellation during lookahead/TPL before a
    /// window commits) rolls back the submitted frame so retrying the same call
    /// produces an identical bitstream; a post-commit failure during frame
    /// submission marks the pipeline terminal so subsequent submissions or
    /// [`Self::try_flush`] return [`EncodeError::UnsupportedConfig`].
    ///
    /// For strided chroma planes, use [`Self::try_encode_frame_420_strided`].
    pub fn try_encode_frame_420(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        y_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        let iw = if self.superres_denom.is_some() {
            self.upscaled_width as usize
        } else {
            self.true_width as usize
        };
        let icw = iw.div_ceil(2);
        self.try_encode_frame_420_strided(y, y_stride, u, icw, v, icw)
    }

    /// Encode a single 8-bit 4:2:0 frame where each plane carries its own row
    /// stride in samples. Slack padding beyond the active width is never read.
    ///
    /// See [`Self::try_encode_frame_420`] for random-access rollback and
    /// post-commit failure guarantees on cancellation.
    pub fn try_encode_frame_420_strided(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_420_strided_with_refiner(y, y_stride, u, u_stride, v, v_stride, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_encode_frame_420_strided_with_refiner(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if !self.chroma_420 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "encode_frame_420 requires the pipeline to be built with with_chroma_420(true)",
            )));
        }
        let chroma = StridedChroma {
            u,
            u_stride,
            v,
            v_stride,
        };
        if self.pred_structure == crate::port_picstruct::PredStructure::RandomAccess {
            if filter_refiner.is_some() {
                return Err(whereat::at!(EncodeError::UnsupportedConfig(
                    "post-filter RDO refiner is not supported with PredStructure::RandomAccess",
                )));
            }
            return self.try_encode_frame_420_ra(y, y_stride, chroma);
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let iw = if self.superres_denom.is_some() {
            self.upscaled_width as usize
        } else {
            tw
        };
        let (icw, ich) = (iw.div_ceil(2), th.div_ceil(2));
        if !validate_strided_plane(y.len(), iw, th, y_stride) {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: iw as u32,
                height: self.true_height,
                reason: "4:2:0 luma plane must cover the input dims at y_stride",
            }));
        }
        if !validate_strided_plane(u.len(), icw, ich, u_stride)
            || !validate_strided_plane(v.len(), icw, ich, v_stride)
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "u/v planes must each cover ceil(w/2) x ceil(h/2) at u_stride/v_stride",
            }));
        }
        self.stop_ref()
            .check()
            .map_err(EncodeError::from)
            .map_err(whereat::at)?;
        self.encode_frame_420_core(y, y_stride, chroma, filter_refiner)
    }

    /// Native 10-bit (u16) 4:2:0 entry point with tightly packed chroma.
    ///
    /// For strided chroma planes, use [`Self::try_encode_frame_420_hbd_strided`].
    pub fn try_encode_frame_420_hbd(
        &mut self,
        y: &[u16],
        u: &[u16],
        v: &[u16],
        y_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        let iw = if self.superres_denom.is_some() {
            self.upscaled_width as usize
        } else {
            self.true_width as usize
        };
        let icw = iw.div_ceil(2);
        self.try_encode_frame_420_hbd_strided(y, y_stride, u, icw, v, icw)
    }

    /// Native 10-bit (u16) 4:2:0 entry point where each plane carries its own
    /// row stride in `u16` samples. Slack padding beyond active widths is never read.
    pub fn try_encode_frame_420_hbd_strided(
        &mut self,
        y: &[u16],
        y_stride: usize,
        u: &[u16],
        u_stride: usize,
        v: &[u16],
        v_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_420_hbd_strided_with_refiner(
            y, y_stride, u, u_stride, v, v_stride, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_encode_frame_420_hbd_strided_with_refiner(
        &mut self,
        y: &[u16],
        y_stride: usize,
        u: &[u16],
        u_stride: usize,
        v: &[u16],
        v_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if !self.chroma_420 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_420_hbd requires the pipeline to be built with \
                 with_chroma_420(true)",
            )));
        }
        if let Some(e) = self.ra_entry_error("try_encode_frame_420_hbd") {
            return Err(e);
        }
        if !matches!(self.bit_depth, 10 | 12) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_420_hbd requires with_bit_depth(10) or with_bit_depth(12) \
                 (8-bit sources use encode_frame_420)",
            )));
        }
        if !self.hbd_source_consumed(true) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "native 10-bit input needs a bd10 consumer: either preset \
                 >= 9 or a full-RD-capable preset <= 8 (non-screen content) — see \
                 docs/hbd-input-port-map.md chunk 2",
            )));
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let (iw, icw) = if self.superres_denom.is_some() {
            let uw = self.upscaled_width as usize;
            (uw, uw.div_ceil(2))
        } else {
            (tw, tw.div_ceil(2))
        };
        let ich = th.div_ceil(2);
        if !validate_strided_plane(y.len(), iw, th, y_stride)
            || !validate_strided_plane(u.len(), icw, ich, u_stride)
            || !validate_strided_plane(v.len(), icw, ich, v_stride)
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: iw as u32,
                height: self.true_height,
                reason: "hbd planes must cover the input dims (y at y_stride, u/v at u_stride/v_stride over w/2; \
                         FULL width under superres)",
            }));
        }
        let max = 1u16 << self.bit_depth;
        validate_hbd_strided_samples(y, iw, th, y_stride, max, &self.stop_ref())?;
        validate_hbd_strided_samples(u, icw, ich, u_stride, max, &self.stop_ref())?;
        validate_hbd_strided_samples(v, icw, ich, v_stride, max, &self.stop_ref())?;
        crate::stop_check(&self.stop_ref())?;
        if self.superres_denom.is_some() {
            let copy_strided_u16 = |src: &[u16],
                                    w: usize,
                                    h: usize,
                                    st: usize,
                                    stop: &dyn Stop|
             -> EncodeResult<Vec<u16>> {
                let mut out = crate::vecpool::try_zeroed_vec::<u16>(w * h)?;
                for r in 0..h {
                    if (r & 255) == 0 {
                        crate::stop_check(stop)?;
                    }
                    out[r * w..(r + 1) * w].copy_from_slice(&src[r * st..r * st + w]);
                }
                Ok(out)
            };
            let sy = copy_strided_u16(y, iw, th, y_stride, &self.stop_ref())?;
            crate::stop_check(&self.stop_ref())?;
            let su = copy_strided_u16(u, icw, ich, u_stride, &self.stop_ref())?;
            crate::stop_check(&self.stop_ref())?;
            let sv = copy_strided_u16(v, icw, ich, v_stride, &self.stop_ref())?;
            self.hbd_superres_src = Some(HbdSuperresSrc {
                y: sy,
                u: su,
                v: sv,
            });
            return self.encode_frame_420_core(
                &[],
                0,
                StridedChroma::tight(&[], &[], 0),
                filter_refiner,
            );
        }
        let (aw, ah) = (self.width as usize, self.height as usize);
        self.stage_hbd_and_encode_core(
            y,
            y_stride,
            u,
            u_stride,
            v,
            v_stride,
            icw,
            ich,
            aw / 2,
            ah / 2,
            filter_refiner,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_hbd_and_encode_core(
        &mut self,
        y: &[u16],
        y_stride: usize,
        u: &[u16],
        u_stride: usize,
        v: &[u16],
        v_stride: usize,
        tcw: usize,
        tch: usize,
        acw: usize,
        ach: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        let shift = u32::from(self.bit_depth - 8);
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let (aw, ah) = (self.width as usize, self.height as usize);
        let hbd_y = pad_plane_replicate_u16(y, y_stride, tw, th, aw, ah)?;
        crate::stop_check(&self.stop_ref())?;
        let hbd_u = pad_plane_replicate_u16(u, u_stride, tcw, tch, acw, ach)?;
        crate::stop_check(&self.stop_ref())?;
        let hbd_v = pad_plane_replicate_u16(v, v_stride, tcw, tch, acw, ach)?;
        let hbd = HbdSource {
            y: hbd_y,
            u: hbd_u,
            v: hbd_v,
        };
        crate::stop_check(&self.stop_ref())?;
        let mut y8 = crate::vecpool::try_zeroed_vec::<u8>(tw * th)?;
        for r in 0..th {
            if (r & 255) == 0 {
                crate::stop_check(&self.stop_ref())?;
            }
            for c in 0..tw {
                y8[r * tw + c] = (y[r * y_stride + c] >> shift) as u8;
            }
        }
        let mut u8p = crate::vecpool::try_zeroed_vec::<u8>(tcw * tch)?;
        let mut v8p = crate::vecpool::try_zeroed_vec::<u8>(tcw * tch)?;
        for r in 0..tch {
            if (r & 255) == 0 {
                crate::stop_check(&self.stop_ref())?;
            }
            let dst = r * tcw;
            let ur = &u[r * u_stride..r * u_stride + tcw];
            let vr = &v[r * v_stride..r * v_stride + tcw];
            for c in 0..tcw {
                u8p[dst + c] = (ur[c] >> shift) as u8;
                v8p[dst + c] = (vr[c] >> shift) as u8;
            }
        }
        self.hbd_source = Some(hbd);
        let out = self.encode_frame_420_core(
            &y8,
            tw,
            StridedChroma::tight(&u8p, &v8p, tcw),
            filter_refiner,
        );
        // Never leave a stale source behind for the next frame (the happy
        // path already took it; this covers the early-error paths).
        self.hbd_source = None;
        out
    }

    /// 4:4:4 chroma entry point with tightly packed chroma planes.
    ///
    /// For strided chroma planes, use [`Self::try_encode_frame_444_strided`].
    pub fn try_encode_frame_444(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        y_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        let tw = self.true_width as usize;
        self.try_encode_frame_444_strided(y, y_stride, u, tw, v, tw)
    }

    /// 4:4:4 chroma entry point where each plane carries its own row stride
    /// in samples.
    pub fn try_encode_frame_444_strided(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_444_strided_with_refiner(y, y_stride, u, u_stride, v, v_stride, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_encode_frame_444_strided_with_refiner(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if self.chroma_format != Some(svtav1_types::chroma::ChromaFormat::Yuv444) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_444 requires the pipeline to be built with \
                 with_chroma_format(Some(ChromaFormat::Yuv444))",
            )));
        }
        if let Some(e) = self.ra_entry_error("try_encode_frame_444") {
            return Err(e);
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        if !validate_strided_plane(y.len(), tw, th, y_stride)
            || !validate_strided_plane(u.len(), tw, th, u_stride)
            || !validate_strided_plane(v.len(), tw, th, v_stride)
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "4:4:4 planes must each cover the true dims at their own strides",
            }));
        }
        self.stop_ref()
            .check()
            .map_err(EncodeError::from)
            .map_err(whereat::at)?;
        self.encode_frame_420_core(
            y,
            y_stride,
            StridedChroma {
                u,
                u_stride,
                v,
                v_stride,
            },
            filter_refiner,
        )
    }

    /// Native 10-bit (u16) 4:4:4 entry point with tightly packed chroma planes.
    ///
    /// For strided chroma planes, use [`Self::try_encode_frame_444_hbd_strided`].
    pub fn try_encode_frame_444_hbd(
        &mut self,
        y: &[u16],
        u: &[u16],
        v: &[u16],
        y_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        let tw = self.true_width as usize;
        self.try_encode_frame_444_hbd_strided(y, y_stride, u, tw, v, tw)
    }

    /// Native 10-bit (u16) 4:4:4 entry point where each plane carries its own
    /// row stride in `u16` samples.
    pub fn try_encode_frame_444_hbd_strided(
        &mut self,
        y: &[u16],
        y_stride: usize,
        u: &[u16],
        u_stride: usize,
        v: &[u16],
        v_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_444_hbd_strided_with_refiner(
            y, y_stride, u, u_stride, v, v_stride, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_encode_frame_444_hbd_strided_with_refiner(
        &mut self,
        y: &[u16],
        y_stride: usize,
        u: &[u16],
        u_stride: usize,
        v: &[u16],
        v_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if self.chroma_format != Some(svtav1_types::chroma::ChromaFormat::Yuv444) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_444_hbd requires the pipeline to be built with \
                 with_chroma_format(Some(ChromaFormat::Yuv444))",
            )));
        }
        if let Some(e) = self.ra_entry_error("try_encode_frame_444_hbd") {
            return Err(e);
        }
        if !matches!(self.bit_depth, 10 | 12) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_444_hbd requires with_bit_depth(10) or with_bit_depth(12)",
            )));
        }
        if self.reference != crate::reference::SvtReference::Ratchet
            || self.gop.intra_period != 1
            || self.sb_size != 64
            || self.superres_denom.is_some()
            || self.hdr.hbd_mds == 0
            || !self.hbd_source_consumed(false)
        {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "ChromaFormat::Yuv444 native 10/12-bit input is decoder-verified only \
                 for Ratchet stills (hbd_mds != 0, sb_size 64, no superres)",
            )));
        }
        if self.speed_config.preset > 9 && self.rc_config.qp != 0 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "ChromaFormat::Yuv444 native 10/12-bit lossy stills are not implemented above native preset 9 [C: accepts]",
            )));
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        if !validate_strided_plane(y.len(), tw, th, y_stride)
            || !validate_strided_plane(u.len(), tw, th, u_stride)
            || !validate_strided_plane(v.len(), tw, th, v_stride)
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "4:4:4 hbd planes must each cover the true dims at their own strides",
            }));
        }
        let max = 1u16 << self.bit_depth;
        validate_hbd_strided_samples(y, tw, th, y_stride, max, &self.stop_ref())?;
        validate_hbd_strided_samples(u, tw, th, u_stride, max, &self.stop_ref())?;
        validate_hbd_strided_samples(v, tw, th, v_stride, max, &self.stop_ref())?;
        crate::stop_check(&self.stop_ref())?;
        let (aw, ah) = (self.width as usize, self.height as usize);
        self.stage_hbd_and_encode_core(
            y,
            y_stride,
            u,
            u_stride,
            v,
            v_stride,
            tw,
            th,
            aw,
            ah,
            filter_refiner,
        )
    }

    /// 4:2:2 chroma entry point with tightly packed chroma planes.
    ///
    /// For strided chroma planes, use [`Self::try_encode_frame_422_strided`].
    pub fn try_encode_frame_422(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        y_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        let tcw = (self.true_width as usize).div_ceil(2);
        self.try_encode_frame_422_strided(y, y_stride, u, tcw, v, tcw)
    }

    /// 4:2:2 chroma entry point where each plane carries its own row stride
    /// in samples.
    pub fn try_encode_frame_422_strided(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
    ) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_422_strided_with_refiner(y, y_stride, u, u_stride, v, v_stride, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_encode_frame_422_strided_with_refiner(
        &mut self,
        y: &[u8],
        y_stride: usize,
        u: &[u8],
        u_stride: usize,
        v: &[u8],
        v_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if self.chroma_format != Some(svtav1_types::chroma::ChromaFormat::Yuv422) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_422 requires the pipeline to be built with \
                 with_chroma_format(Some(ChromaFormat::Yuv422))",
            )));
        }
        if let Some(e) = self.ra_entry_error("try_encode_frame_422") {
            return Err(e);
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        let tcw = tw.div_ceil(2);
        if !validate_strided_plane(y.len(), tw, th, y_stride)
            || !validate_strided_plane(u.len(), tcw, th, u_stride)
            || !validate_strided_plane(v.len(), tcw, th, v_stride)
        {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "4:2:2 planes: y over true dims and u/v over (true_w+1)/2 x true_h at their own strides",
            }));
        }
        self.stop_ref()
            .check()
            .map_err(EncodeError::from)
            .map_err(whereat::at)?;
        self.encode_frame_420_core(
            y,
            y_stride,
            StridedChroma {
                u,
                u_stride,
                v,
                v_stride,
            },
            filter_refiner,
        )
    }

    /// Native 10-bit (u16) monochrome entry point — the mono twin of
    /// [`Self::try_encode_frame_420_hbd`] (task #6 chunk 1).
    ///
    /// Monochrome builds no MD funnel, so the only consumer of the real u16
    /// samples is the bd10 level re-encode post-pass (every preset): the coded
    /// LEVELS are computed at true 10 bits, while the mode decision itself
    /// still runs on the MSB-truncated plane. Rejects any config where even
    /// that consumer is absent.
    ///
    /// # Errors
    ///
    /// As [`Self::try_encode_frame_420_hbd`], plus the monochrome dimension
    /// rules of [`Self::try_encode_frame`].
    pub fn try_encode_frame_hbd(&mut self, y: &[u16], y_stride: usize) -> EncodeResult<Vec<u8>> {
        self.try_encode_frame_hbd_with_refiner(y, y_stride, None)
    }

    pub(super) fn try_encode_frame_hbd_with_refiner(
        &mut self,
        y: &[u16],
        y_stride: usize,
        filter_refiner: Option<&mut (dyn crate::pipeline::PostFilterRdoRefiner + '_)>,
    ) -> EncodeResult<Vec<u8>> {
        self.check_not_ra_poisoned()?;
        if self.chroma_420 {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_hbd is the monochrome entry point; use \
                 try_encode_frame_420_hbd on a 4:2:0 pipeline",
            )));
        }
        if let Some(e) = self.ra_entry_error("try_encode_frame_hbd") {
            return Err(e);
        }
        if let Some(why) = self.color_config_error(true) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(why)));
        }
        if !matches!(self.bit_depth, 10 | 12) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "try_encode_frame_hbd requires with_bit_depth(10) or with_bit_depth(12)",
            )));
        }
        if !self.hbd_source_consumed(false) {
            return Err(whereat::at!(EncodeError::UnsupportedConfig(
                "native 10-bit monochrome input requires a native level producer (defensive check; all current presets are supported)",
            )));
        }
        let (tw, th) = (self.true_width as usize, self.true_height as usize);
        if !validate_strided_plane(y.len(), tw, th, y_stride) {
            return Err(whereat::at!(EncodeError::InvalidDimensions {
                width: self.true_width,
                height: self.true_height,
                reason: "hbd luma plane must cover the true dims at y_stride",
            }));
        }
        let max = 1u16 << self.bit_depth;
        validate_hbd_strided_samples(y, tw, th, y_stride, max, &self.stop_ref())?;
        self.stop_ref()
            .check()
            .map_err(EncodeError::from)
            .map_err(whereat::at)?;
        let shift = u32::from(self.bit_depth - 8);
        let mut y8 = crate::vecpool::try_zeroed_vec::<u8>(tw * th)?;
        for r in 0..th {
            for c in 0..tw {
                y8[r * tw + c] = (y[r * y_stride + c] >> shift) as u8;
            }
        }
        // Match the u8 mono core's TRUE -> ALIGNED padding on both source
        // representations; the native level producer consumes the u16 plane.
        self.hbd_source = Some(HbdSource {
            y: pad_plane_replicate_u16(
                y,
                y_stride,
                tw,
                th,
                self.width as usize,
                self.height as usize,
            )?,
            u: alloc::vec::Vec::new(),
            v: alloc::vec::Vec::new(),
        });
        let out = self.encode_frame_mono_core(&y8, tw, filter_refiner);
        self.hbd_source = None;
        out
    }
}
