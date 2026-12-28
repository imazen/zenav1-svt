use svtav1_dsp::restoration::{
    RESTORE_NONE, RESTORE_WIENER, RestUnitParams, WIENER_FILT_TAP0_MAXV, WIENER_FILT_TAP0_MINV,
    WIENER_FILT_TAP1_MAXV, WIENER_FILT_TAP1_MINV, WIENER_FILT_TAP2_MAXV, WIENER_FILT_TAP2_MINV,
    WIENER_WIN, WienerInfo, extend_frame, loop_restoration_filter_unit,
    loop_restoration_filter_unit_hbd,
};
use svtav1_encoder::pipeline::{
    CdefFbPrep, CdefPick, CdefRefineCtx, FrameRestInfo, LrRefineCtx, PostFilterRdoRefiner,
    apply_cdef_frame, apply_cdef_frame_hbd, apply_restoration_frame, apply_restoration_frame_bd,
    save_lr_boundaries, save_lr_boundaries_bd,
};
use svtav1_types::chroma::ChromaFormat;
use zenpixels::{PixelRect, PlanarView, PlaneRole};
use zenpsy_api::{
    MetricResult, PatchSession, PreparePatchSession, PreparedPatchSession, PreparedReference,
};

use super::config::PsyRdoConfig;
use super::recon_buf::{ReconFrameBuf, fill_buf_from_planes, fill_rect_from_planes};
use super::{ValidatedPsyInput, build_base_eval_opts, select_score};
use crate::At;
use crate::avif::EncodeError;

// ============================================================================
// Tier 3: PatchSession-backed PostFilterRdoRefiner (CDEF + Wiener/SGR LR)
// ============================================================================

pub(super) struct PatchPostFilterRefiner<'a, P: PreparePatchSession> {
    prepared: &'a PreparedReference<P>,
    view: &'a PlanarView<'a>,
    input: &'a ValidatedPsyInput,
    bit_depth: u8,
    config: &'a PsyRdoConfig,
    pulse: &'a dyn how_far::Pulse,
    /// Reused across CDEF and loop-restoration refinement via `reset_candidate`.
    session: Option<PreparedPatchSession<P::Session<'a>>>,
    /// Reused full-frame conversion buffer across CDEF and LR refinement.
    base_buf: Option<ReconFrameBuf>,
    pub(super) cdef_blocks_changed: usize,
    pub(super) lr_units_changed: usize,
    pub(super) first_baseline_loss: Option<f64>,
    pub(super) metric_err: Option<At<zenpsy_api::MetricError>>,
}

impl<'a, P: PreparePatchSession> PatchPostFilterRefiner<'a, P> {
    pub(super) fn new(
        prepared: &'a PreparedReference<P>,
        view: &'a PlanarView<'a>,
        input: &'a ValidatedPsyInput,
        bit_depth: u8,
        config: &'a PsyRdoConfig,
        pulse: &'a dyn how_far::Pulse,
    ) -> Self {
        Self {
            prepared,
            view,
            input,
            bit_depth,
            config,
            pulse,
            session: None,
            base_buf: None,
            cdef_blocks_changed: 0,
            lr_units_changed: 0,
            first_baseline_loss: None,
            metric_err: None,
        }
    }

    fn stash_metric_err(
        &mut self,
        err: At<zenpsy_api::MetricError>,
    ) -> At<svtav1_types::EncodeError> {
        if let Some(reason) = zenpsy_api::stop_reason(&err) {
            return err.map_error(|_| svtav1_types::EncodeError::Cancelled(reason));
        }
        self.metric_err = Some(err);
        whereat::at!(svtav1_types::EncodeError::UnsupportedConfig(
            "zenpsy metric evaluation failed during post-filter RDO",
        ))
    }

    /// Populate `self.base_buf` from the baseline planes and either initialize
    /// or reset `self.session` to that baseline, returning its baseline loss.
    #[allow(clippy::too_many_arguments)]
    fn reset_or_prepare_session(
        &mut self,
        hbd: Option<(&[u16], &[u16], &[u16])>,
        u8_planes: (&[u8], &[u8], &[u8]),
        stride_y: usize,
        stride_uv: usize,
        opts: zenpsy_api::EvalOpts<'_>,
        update_baseline: bool,
    ) -> svtav1_types::EncodeResult<f64> {
        let base_buf = self.base_buf.get_or_insert_with(|| {
            ReconFrameBuf::new(
                self.config.recon_format(),
                self.input.width,
                self.input.height,
                self.input.chroma_format,
                self.input.chroma_siting,
                self.bit_depth,
                self.input.cicp,
                self.input.is_rgb_identity,
            )
        });
        fill_buf_from_planes(
            hbd,
            u8_planes,
            stride_y,
            stride_uv,
            self.input,
            self.bit_depth,
            base_buf,
        )
        .map_err(encode_err_to_pipeline)?;

        let res = {
            let base_frame = base_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
            if let Some(session) = self.session.as_mut() {
                session.reset_candidate(&base_frame, opts).map(|_| ())
            } else {
                match self.prepared.prepare_patch_session(&base_frame, opts) {
                    Ok(s) => {
                        self.session = Some(s);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
        };
        if let Err(e) = res {
            return Err(self.stash_metric_err(e));
        }

        let loss = match current_session_loss(
            self.session.as_ref().expect("session initialized above"),
            self.config.score_key(),
        ) {
            Ok(v) => v,
            Err(e) => return Err(self.stash_metric_err(e)),
        };
        if update_baseline || self.first_baseline_loss.is_none() {
            self.first_baseline_loss = Some(loss);
        }
        Ok(loss)
    }

    /// Compute exact luma MSE (normalized to 8-bit squared error) on `rect`
    /// between the source plane and the candidate reconstruction plane.
    fn rect_luma_mse(
        &self,
        rect: PixelRect,
        hbd_y: Option<&[u16]>,
        u8_y: &[u8],
        stride_y: usize,
    ) -> f64 {
        let p0 = if self.input.is_rgb_identity {
            self.view.plane_by_role(PlaneRole::G)
        } else {
            self.view.plane_by_role(PlaneRole::Y)
        };
        let Some(src_plane) = p0 else {
            return 0.0;
        };
        let x0 = rect.x as usize;
        let y0 = rect.y as usize;
        let bw = rect.width as usize;
        let bh = rect.height as usize;
        if bw == 0 || bh == 0 {
            return 0.0;
        }
        let inv_bd_sq = 1.0 / f64::from(1u32 << (2 * self.bit_depth.saturating_sub(8)));
        let mut sum = 0.0f64;
        if self.bit_depth > 8
            && let Some(ry16) = hbd_y
        {
            for r in 0..bh {
                let py = y0 + r;
                let srow = src_plane.row(py as u32);
                let rrow = &ry16[py * stride_y + x0..py * stride_y + x0 + bw];
                for c in 0..bw {
                    let s = u16::from_ne_bytes([srow[(x0 + c) * 2], srow[(x0 + c) * 2 + 1]]);
                    let d = f64::from(s) - f64::from(rrow[c]);
                    sum += d * d * inv_bd_sq;
                }
            }
        } else {
            for r in 0..bh {
                let py = y0 + r;
                let srow = &src_plane.row(py as u32)[x0..x0 + bw];
                let rrow = &u8_y[py * stride_y + x0..py * stride_y + x0 + bw];
                for c in 0..bw {
                    let d = i32::from(srow[c]) - i32::from(rrow[c]);
                    sum += f64::from(d * d);
                }
            }
        }
        sum / ((bw * bh) as f64)
    }
}

impl<P: PreparePatchSession> PostFilterRdoRefiner for PatchPostFilterRefiner<'_, P> {
    fn refine_cdef(
        &mut self,
        ctx: &CdefRefineCtx<'_>,
        cdef: &mut CdefPick,
    ) -> svtav1_types::EncodeResult<()> {
        if !self.config.enable_patch_cdef_rdo() || !cdef.any(!ctx.filter_chroma) {
            return Ok(());
        }
        let nvfb = ctx.h.div_ceil(64);
        let nhfb = ctx.w.div_ceil(64);

        // If the preset picked a single non-zero strength (cdef_bits == 0),
        // evaluate a gentler half-strength candidate (falling back to (0,0)
        // when half == cur) in a provisional 2-entry table, and only commit
        // the bits 0 -> 1 upgrade if whole-frame perceptual gain pays for the
        // extra per-SB cdef_idx + header bits.
        let was_single = cdef.bits == 0;
        let orig_cdef = cdef.clone();
        if was_single {
            let (base_y, base_uv) = cdef.strengths[0];
            let alt = (half_cdef_strength(base_y), half_cdef_strength(base_uv));
            let alt_pair = if alt == (base_y, base_uv) {
                (0, 0)
            } else {
                alt
            };
            cdef.bits = 1;
            cdef.strengths.push(alt_pair);
            cdef.fb_idx = vec![0u8; nvfb * nhfb];
            cdef.nhfb = nhfb;
        }
        if cdef.strengths.len() < 2 || cdef.fb_idx.len() < nvfb * nhfb {
            *cdef = orig_cdef;
            return Ok(());
        }

        let opts = build_base_eval_opts(self.pulse, self.config);
        let (mut cand_y8, mut cand_u8, mut cand_v8) = if ctx.hbd.is_none() {
            (ctx.y8.to_vec(), ctx.u8.to_vec(), ctx.v8.to_vec())
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        let mut cand_hbd = ctx
            .hbd
            .map(|(y, u, v)| (y.to_vec(), u.to_vec(), v.to_vec()));

        // Apply baseline CDEF to working buffers.
        if let Some((y16, u16_p, v16_p)) = cand_hbd.as_mut() {
            apply_cdef_frame_hbd(
                y16,
                u16_p,
                v16_p,
                ctx.w,
                ctx.h,
                ctx.filter_chroma,
                ctx.deblock_geom,
                cdef,
                ctx.bit_depth,
            );
        } else {
            apply_cdef_frame(
                &mut cand_y8,
                &mut cand_u8,
                &mut cand_v8,
                ctx.w,
                ctx.h,
                ctx.filter_chroma,
                ctx.deblock_geom,
                cdef,
            );
        }

        let start_loss = self.reset_or_prepare_session(
            cand_hbd
                .as_ref()
                .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
            (&cand_y8, &cand_u8, &cand_v8),
            ctx.w,
            ctx.acw,
            opts,
            false,
        )?;
        let mut current_loss = start_loss;

        let mut patch_buf = ReconFrameBuf::new(
            self.config.recon_format(),
            64.min(self.input.width),
            64.min(self.input.height),
            self.input.chroma_format,
            self.input.chroma_siting,
            self.bit_depth,
            self.input.cicp,
            self.input.is_rgb_identity,
        );
        let mut prep = CdefFbPrep::new();
        let total_fbs = (nvfb * nhfb).max(1) as f64;
        let mut non_skip_fbs = 0usize;
        let mut changed_here = 0usize;

        for fbr in 0..nvfb {
            for fbc in 0..nhfb {
                ctx.stop
                    .check()
                    .map_err(|r| whereat::at!(svtav1_types::EncodeError::Cancelled(r)))?;
                let x0 = (fbc * 64) as u32;
                let y0 = (fbr * 64) as u32;
                if x0 >= self.input.width || y0 >= self.input.height {
                    continue;
                }
                let bw = 64u32.min(self.input.width - x0);
                let bh = 64u32.min(self.input.height - y0);
                let rect = PixelRect::new(x0, y0, bw, bh);

                let non_skip = if let Some((py, _, _)) = ctx.hbd {
                    prep.prepare_hbd(py, ctx.w, ctx.h, ctx.deblock_geom, ctx.bit_depth, fbr, fbc)
                } else {
                    prep.prepare_8(ctx.y8, ctx.w, ctx.h, ctx.deblock_geom, fbr, fbc)
                };
                if !non_skip {
                    continue;
                }
                non_skip_fbs += 1;

                let cur_mse = self.rect_luma_mse(
                    rect,
                    cand_hbd.as_ref().map(|(y, _, _)| y.as_slice()),
                    &cand_y8,
                    ctx.w,
                );

                let fb = fbr * nhfb + fbc;
                let cur_idx = cdef.fb_idx[fb] as usize;
                let mut best_idx = cur_idx;
                let mut best_loss = current_loss;
                let mut best_score_gain = 0.0f64;

                for (cand_idx, &(fy, fuv)) in cdef.strengths.iter().enumerate() {
                    if cand_idx == cur_idx {
                        continue;
                    }
                    if let (Some((py, pu, pv)), Some((cy, cu, cv))) = (ctx.hbd, cand_hbd.as_mut()) {
                        prep.apply_hbd(
                            py,
                            pu,
                            pv,
                            cy,
                            cu,
                            cv,
                            ctx.w,
                            ctx.h,
                            ctx.filter_chroma,
                            cdef.damping,
                            ctx.bit_depth,
                            fy,
                            fuv,
                        );
                    } else {
                        prep.apply_8(
                            ctx.y8,
                            ctx.u8,
                            ctx.v8,
                            &mut cand_y8,
                            &mut cand_u8,
                            &mut cand_v8,
                            ctx.w,
                            ctx.h,
                            ctx.filter_chroma,
                            cdef.damping,
                            fy,
                            fuv,
                        );
                    }

                    let cand_mse = self.rect_luma_mse(
                        rect,
                        cand_hbd.as_ref().map(|(y, _, _)| y.as_slice()),
                        &cand_y8,
                        ctx.w,
                    );

                    patch_buf.resize(bw, bh);
                    fill_rect_from_planes(
                        cand_hbd
                            .as_ref()
                            .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
                        (&cand_y8, &cand_u8, &cand_v8),
                        ctx.w,
                        ctx.acw,
                        rect,
                        self.input,
                        self.bit_depth,
                        &mut patch_buf,
                    )
                    .map_err(encode_err_to_pipeline)?;
                    let patch_frame = patch_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
                    let mut cand_loss = f64::INFINITY;
                    let score_key = self.config.score_key();
                    let probe_res = self
                        .session
                        .as_mut()
                        .expect("session active")
                        .with_probe_patch(rect, &patch_frame, opts, &mut |eval| {
                            let sc = select_score(*eval, score_key)?;
                            cand_loss = sc.loss().unwrap_or(f64::INFINITY);
                            Ok(())
                        });
                    if let Err(e) = probe_res {
                        return Err(self.stash_metric_err(e));
                    }

                    // Resolution- and scale-invariant MSE-regularized acceptance:
                    // CDEF runs before Wiener LR, so switching blocks away from
                    // SVT's SSE pick on tiny pre-LR jitter degrades PSNR/VMAF/BA
                    // and Wiener's input. Require local perceptual gain to beat
                    // hysteresis + any local MSE degradation when rate_weight > 0.
                    if cand_loss + 1e-9 < current_loss {
                        if self.config.rate_weight() > 0.0 && current_loss > 0.0 {
                            let local_psy_gain =
                                total_fbs * (current_loss - cand_loss) / current_loss;
                            let local_mse_cost = ((cand_mse - cur_mse) / cur_mse.max(1.0)).max(0.0);
                            let net_gain = local_psy_gain - (0.005 + 0.50 * local_mse_cost);
                            let mse_ok = local_mse_cost <= 0.12 || local_psy_gain > 0.15;
                            if mse_ok && net_gain > best_score_gain {
                                best_score_gain = net_gain;
                                best_loss = cand_loss;
                                best_idx = cand_idx;
                            }
                        } else if cand_loss + 1e-9 < best_loss {
                            best_loss = cand_loss;
                            best_idx = cand_idx;
                        }
                    }
                }

                // Restore winning strength into cand_* planes, and commit if changed.
                let (wy, wuv) = cdef.strengths[best_idx];
                if let (Some((py, pu, pv)), Some((cy, cu, cv))) = (ctx.hbd, cand_hbd.as_mut()) {
                    prep.apply_hbd(
                        py,
                        pu,
                        pv,
                        cy,
                        cu,
                        cv,
                        ctx.w,
                        ctx.h,
                        ctx.filter_chroma,
                        cdef.damping,
                        ctx.bit_depth,
                        wy,
                        wuv,
                    );
                } else {
                    prep.apply_8(
                        ctx.y8,
                        ctx.u8,
                        ctx.v8,
                        &mut cand_y8,
                        &mut cand_u8,
                        &mut cand_v8,
                        ctx.w,
                        ctx.h,
                        ctx.filter_chroma,
                        cdef.damping,
                        wy,
                        wuv,
                    );
                }

                if best_idx != cur_idx {
                    patch_buf.resize(bw, bh);
                    fill_rect_from_planes(
                        cand_hbd
                            .as_ref()
                            .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
                        (&cand_y8, &cand_u8, &cand_v8),
                        ctx.w,
                        ctx.acw,
                        rect,
                        self.input,
                        self.bit_depth,
                        &mut patch_buf,
                    )
                    .map_err(encode_err_to_pipeline)?;
                    let patch_frame = patch_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
                    let apply_res = self
                        .session
                        .as_mut()
                        .expect("session active")
                        .with_apply_patch(rect, &patch_frame, opts, &mut |_| Ok(()));
                    if let Err(e) = apply_res {
                        return Err(self.stash_metric_err(e));
                    }
                    cdef.fb_idx[fb] = best_idx as u8;
                    current_loss = best_loss;
                    changed_here += 1;
                }
            }
        }

        if was_single {
            // Upgrading cdef_bits 0 -> 1 adds 12 header bits + 1 bit per non-skip
            // 64x64 block. Only commit when whole-frame perceptual loss drop pays
            // for those extra bits with conservative margin.
            let extra_bytes = (12.0 + non_skip_fbs as f64) / 8.0;
            let px = f64::from(self.input.width) * f64::from(self.input.height);
            // Conservative low-bitrate bpp estimate so small/coarse frames need
            // a real perceptual gain before paying cdef_bits = 1 overhead.
            let est_bpp = (0.45 * (1.0 - f64::from(ctx.base_qindex) / 280.0)).max(0.06);
            let est_bytes = (px * est_bpp / 8.0).max(256.0);
            let rel_gain = if start_loss > 0.0 {
                (start_loss - current_loss) / start_loss
            } else {
                0.0
            };
            let min_gain = if self.config.rate_weight() > 0.0 {
                (2.0 * extra_bytes / est_bytes).max(0.004)
            } else {
                0.0
            };
            if changed_here == 0 || rel_gain <= min_gain {
                *cdef = orig_cdef;
            } else {
                self.cdef_blocks_changed += changed_here;
            }
        } else {
            self.cdef_blocks_changed += changed_here;
        }
        Ok(())
    }

    fn refine_restoration(
        &mut self,
        ctx: &LrRefineCtx<'_>,
        rest: &mut FrameRestInfo,
    ) -> svtav1_types::EncodeResult<()> {
        if !self.config.enable_patch_lr_rdo() || !rest.any_non_none() {
            return Ok(());
        }
        let opts = build_base_eval_opts(self.pulse, self.config);
        let has_chroma = ctx.filter_chroma;

        // Materialize baseline post-LR planes only for the active bit depth.
        let (mut lr_y8, mut lr_u8, mut lr_v8) = if ctx.hbd.is_none() {
            (ctx.y8.to_vec(), ctx.u8.to_vec(), ctx.v8.to_vec())
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        let mut lr_hbd = ctx
            .hbd
            .map(|(y, u, v)| (y.to_vec(), u.to_vec(), v.to_vec()));

        let bounds_u8;
        let bounds_u16;
        if let (Some((py, pu, pv)), Some((pre_y, pre_u, pre_v)), Some((post_y, post_u, post_v))) =
            (lr_hbd.as_mut(), ctx.pre_cdef_hbd, ctx.hbd)
        {
            bounds_u8 = None;
            bounds_u16 = Some(save_lr_boundaries_bd::<u16>(
                pre_y,
                pre_u,
                pre_v,
                post_y,
                post_u,
                post_v,
                ctx.lr_true_w,
                ctx.lr_true_h,
                ctx.w,
                ctx.cw,
                has_chroma,
            ));
            apply_restoration_frame_bd::<u16>(
                py,
                pu,
                pv,
                ctx.lr_true_w,
                ctx.lr_true_h,
                ctx.w,
                ctx.cw,
                has_chroma,
                rest,
                bounds_u16.as_ref().unwrap(),
                ctx.bit_depth,
            );
        } else {
            bounds_u16 = None;
            bounds_u8 = Some(save_lr_boundaries(
                ctx.pre_cdef_y8,
                ctx.pre_cdef_u8,
                ctx.pre_cdef_v8,
                ctx.y8,
                ctx.u8,
                ctx.v8,
                ctx.lr_true_w,
                ctx.lr_true_h,
                ctx.w,
                ctx.cw,
                has_chroma,
            ));
            apply_restoration_frame(
                &mut lr_y8,
                &mut lr_u8,
                &mut lr_v8,
                ctx.lr_true_w,
                ctx.lr_true_h,
                ctx.w,
                ctx.cw,
                has_chroma,
                rest,
                bounds_u8.as_ref().unwrap(),
            );
        }

        // Reuses `self.base_buf` and `self.session` via `reset_candidate` when
        // CDEF refinement already built the metric session, and updates
        // baseline_loss to the post-LR baseline.
        let mut current_loss = self.reset_or_prepare_session(
            lr_hbd
                .as_ref()
                .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
            (&lr_y8, &lr_u8, &lr_v8),
            ctx.w,
            ctx.cw,
            opts,
            true,
        )?;

        let mut patch_buf = ReconFrameBuf::new(
            self.config.recon_format(),
            self.input.width.min(256),
            self.input.height.min(256),
            self.input.chroma_format,
            self.input.chroma_siting,
            self.bit_depth,
            self.input.cicp,
            self.input.is_rgb_identity,
        );

        let ss_chroma = usize::from(self.input.chroma_format == ChromaFormat::Yuv420);
        let num_planes = if has_chroma { 3 } else { 1 };

        for plane in 0..num_planes {
            let pr = &mut rest.planes[plane];
            if pr.frame_rtype == RESTORE_NONE {
                continue;
            }
            let ss = if plane > 0 { ss_chroma } else { 0 };
            let pw = if plane > 0 {
                ctx.lr_true_w.div_ceil(1usize << ss)
            } else {
                ctx.lr_true_w
            };
            let ph = if plane > 0 {
                ctx.lr_true_h.div_ceil(1usize << ss)
            } else {
                ctx.lr_true_h
            };
            let stride = if plane == 0 { ctx.w } else { ctx.cw };
            let tile_rect = svtav1_dsp::restoration::PixelRect {
                left: 0,
                right: pw as i32,
                top: 0,
                bottom: ph as i32,
            };

            let mut unit_rects: Vec<(usize, svtav1_dsp::restoration::TileLimits)> = Vec::new();
            svtav1_dsp::restoration::foreach_rest_unit_in_tile(
                &tile_rect,
                pr.hunits,
                pr.unit_size,
                ss as i32,
                |limits, unit_idx| {
                    unit_rects.push((unit_idx as usize, *limits));
                },
            );
            if unit_rects.is_empty() {
                continue;
            }

            // Prepare padded pre-LR source and destination planes once per plane
            // for damped Wiener trials. `wiener_filter_stripe` rounds each stripe
            // width up to a multiple of 16 (`+15`) and reads up to `+4` taps right,
            // so a 20-px border on `pad_src` and 16-px border on `dst_pad` keeps
            // every odd / non-16-aligned resolution strictly in bounds.
            let pad = 20usize;
            let p_stride = pw + 2 * pad;
            let p_origin = pad * p_stride + pad;
            let mut pad_src_u8 = if ctx.hbd.is_none() {
                let src = match plane {
                    0 => ctx.y8,
                    1 => ctx.u8,
                    _ => ctx.v8,
                };
                let mut buf = vec![0u8; (ph + 2 * pad) * p_stride];
                for r in 0..ph {
                    buf[p_origin + r * p_stride..p_origin + r * p_stride + pw]
                        .copy_from_slice(&src[r * stride..r * stride + pw]);
                }
                extend_frame(&mut buf, p_origin, pw, ph, p_stride, pad, pad);
                buf
            } else {
                Vec::new()
            };
            let mut pad_src_u16 = if let Some((py, pu, pv)) = ctx.hbd {
                let src = match plane {
                    0 => py,
                    1 => pu,
                    _ => pv,
                };
                let mut buf = vec![0u16; (ph + 2 * pad) * p_stride];
                for r in 0..ph {
                    buf[p_origin + r * p_stride..p_origin + r * p_stride + pw]
                        .copy_from_slice(&src[r * stride..r * stride + pw]);
                }
                extend_frame(&mut buf, p_origin, pw, ph, p_stride, pad, pad);
                buf
            } else {
                Vec::new()
            };
            let mut dst_pad_u8 = if ctx.hbd.is_none() {
                vec![0u8; (ph + 2 * pad) * p_stride]
            } else {
                Vec::new()
            };
            let mut dst_pad_u16 = if ctx.hbd.is_some() {
                vec![0u16; (ph + 2 * pad) * p_stride]
            } else {
                Vec::new()
            };
            let mut tmp_plane_u8 = if ctx.hbd.is_none() {
                vec![0u8; ph * stride]
            } else {
                Vec::new()
            };
            let mut tmp_plane_u16 = if ctx.hbd.is_some() {
                vec![0u16; ph * stride]
            } else {
                Vec::new()
            };

            let total_units = unit_rects.len().max(1) as f64;
            for (unit_idx, limits) in unit_rects {
                ctx.stop
                    .check()
                    .map_err(|r| whereat::at!(svtav1_types::EncodeError::Cancelled(r)))?;
                if pr.units[unit_idx].rtype == RESTORE_NONE {
                    continue;
                }
                let x0 = ((limits.h_start.max(0) as usize) << ss) as u32;
                let y0 = ((limits.v_start.max(0) as usize) << ss) as u32;
                let x1 = (((limits.h_end.max(0) as usize) << ss) as u32).min(self.input.width);
                let y1 = (((limits.v_end.max(0) as usize) << ss) as u32).min(self.input.height);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let rect = PixelRect::new(x0, y0, x1 - x0, y1 - y0);
                let rx0 = limits.h_start.max(0) as usize;
                let ry0 = limits.v_start.max(0) as usize;
                let rx1 = (limits.h_end.max(0) as usize).min(pw);
                let ry1 = (limits.v_end.max(0) as usize).min(ph);

                let cur_mse = if plane == 0 {
                    self.rect_luma_mse(
                        rect,
                        lr_hbd.as_ref().map(|(y, _, _)| y.as_slice()),
                        &lr_y8,
                        ctx.w,
                    )
                } else {
                    0.0
                };

                let mut best_choice: Option<(u8, Option<WienerInfo>, f64)> = None;
                let mut best_score_gain = 0.0f64;
                let score_key = self.config.score_key();

                // Candidate 1: RESTORE_NONE (saves Wiener tap bits and removes ringing).
                let none_mse = if plane == 0 {
                    self.rect_luma_mse(rect, ctx.hbd.map(|(y, _, _)| y), ctx.y8, ctx.w)
                } else {
                    0.0
                };
                patch_buf.resize(rect.width, rect.height);
                if let (Some((py, pu, pv)), Some((pre_y, pre_u, pre_v))) =
                    (lr_hbd.as_ref(), ctx.hbd)
                {
                    let (sy, su, sv) = match plane {
                        0 => (pre_y, pu.as_slice(), pv.as_slice()),
                        1 => (py.as_slice(), pre_u, pv.as_slice()),
                        _ => (py.as_slice(), pu.as_slice(), pre_v),
                    };
                    fill_rect_from_planes(
                        Some((sy, su, sv)),
                        (&lr_y8, &lr_u8, &lr_v8),
                        ctx.w,
                        ctx.cw,
                        rect,
                        self.input,
                        self.bit_depth,
                        &mut patch_buf,
                    )
                    .map_err(encode_err_to_pipeline)?;
                } else {
                    let (sy, su, sv) = match plane {
                        0 => (ctx.y8, lr_u8.as_slice(), lr_v8.as_slice()),
                        1 => (lr_y8.as_slice(), ctx.u8, lr_v8.as_slice()),
                        _ => (lr_y8.as_slice(), lr_u8.as_slice(), ctx.v8),
                    };
                    fill_rect_from_planes(
                        None,
                        (sy, su, sv),
                        ctx.w,
                        ctx.cw,
                        rect,
                        self.input,
                        self.bit_depth,
                        &mut patch_buf,
                    )
                    .map_err(encode_err_to_pipeline)?;
                }
                let patch_frame = patch_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
                let mut none_loss = f64::INFINITY;
                let probe_res = self
                    .session
                    .as_mut()
                    .expect("session active")
                    .with_probe_patch(rect, &patch_frame, opts, &mut |eval| {
                        let sc = select_score(*eval, score_key)?;
                        none_loss = sc.loss().unwrap_or(f64::INFINITY);
                        Ok(())
                    });
                if let Err(e) = probe_res {
                    return Err(self.stash_metric_err(e));
                }
                if none_loss + 1e-9 < current_loss {
                    if self.config.rate_weight() > 0.0 && current_loss > 0.0 {
                        let local_psy_gain =
                            total_units * (current_loss - none_loss) / current_loss;
                        let local_mse_cost = if plane == 0 {
                            ((none_mse - cur_mse) / cur_mse.max(1.0)).max(0.0)
                        } else {
                            0.0
                        };
                        let net_gain = local_psy_gain - (0.002 + 0.45 * local_mse_cost);
                        let mse_ok = local_mse_cost <= 0.06 || local_psy_gain > 0.12;
                        if mse_ok && net_gain > best_score_gain {
                            best_score_gain = net_gain;
                            best_choice = Some((RESTORE_NONE, None, none_loss));
                        }
                    } else {
                        best_score_gain = current_loss - none_loss;
                        best_choice = Some((RESTORE_NONE, None, none_loss));
                    }
                }

                // Candidate 2: Damped Wiener (0.5x taps toward identity) — reduces
                // Wiener ringing on sharp edges while preserving deblurring!
                if pr.units[unit_idx].rtype == RESTORE_WIENER {
                    let damped = damp_wiener_info(&pr.units[unit_idx].wiener, plane > 0);
                    if damped != pr.units[unit_idx].wiener && !wiener_is_identity(&damped) {
                        let rui = RestUnitParams::wiener(damped);
                        if let (Some((py, pu, pv)), Some(b16)) =
                            (lr_hbd.as_ref(), bounds_u16.as_ref())
                        {
                            loop_restoration_filter_unit_hbd(
                                true,
                                &limits,
                                &rui,
                                &b16[plane],
                                &tile_rect,
                                0,
                                ss as i32,
                                ss as i32,
                                &mut pad_src_u16,
                                p_origin,
                                p_stride,
                                &mut dst_pad_u16,
                                p_origin,
                                p_stride,
                                i32::from(ctx.bit_depth),
                            );
                            for r in ry0..ry1 {
                                let src_off = p_origin + r * p_stride + rx0;
                                let dst_off = r * stride + rx0;
                                tmp_plane_u16[dst_off..dst_off + (rx1 - rx0)]
                                    .copy_from_slice(&dst_pad_u16[src_off..src_off + (rx1 - rx0)]);
                            }
                            let (sy, su, sv) = match plane {
                                0 => (tmp_plane_u16.as_slice(), pu.as_slice(), pv.as_slice()),
                                1 => (py.as_slice(), tmp_plane_u16.as_slice(), pv.as_slice()),
                                _ => (py.as_slice(), pu.as_slice(), tmp_plane_u16.as_slice()),
                            };
                            fill_rect_from_planes(
                                Some((sy, su, sv)),
                                (&lr_y8, &lr_u8, &lr_v8),
                                ctx.w,
                                ctx.cw,
                                rect,
                                self.input,
                                self.bit_depth,
                                &mut patch_buf,
                            )
                            .map_err(encode_err_to_pipeline)?;
                        } else if let Some(b8) = bounds_u8.as_ref() {
                            loop_restoration_filter_unit(
                                true,
                                &limits,
                                &rui,
                                &b8[plane],
                                &tile_rect,
                                0,
                                ss as i32,
                                ss as i32,
                                &mut pad_src_u8,
                                p_origin,
                                p_stride,
                                &mut dst_pad_u8,
                                p_origin,
                                p_stride,
                            );
                            for r in ry0..ry1 {
                                let src_off = p_origin + r * p_stride + rx0;
                                let dst_off = r * stride + rx0;
                                tmp_plane_u8[dst_off..dst_off + (rx1 - rx0)]
                                    .copy_from_slice(&dst_pad_u8[src_off..src_off + (rx1 - rx0)]);
                            }
                            let (sy, su, sv) = match plane {
                                0 => (tmp_plane_u8.as_slice(), lr_u8.as_slice(), lr_v8.as_slice()),
                                1 => (lr_y8.as_slice(), tmp_plane_u8.as_slice(), lr_v8.as_slice()),
                                _ => (lr_y8.as_slice(), lr_u8.as_slice(), tmp_plane_u8.as_slice()),
                            };
                            fill_rect_from_planes(
                                None,
                                (sy, su, sv),
                                ctx.w,
                                ctx.cw,
                                rect,
                                self.input,
                                self.bit_depth,
                                &mut patch_buf,
                            )
                            .map_err(encode_err_to_pipeline)?;
                        }

                        let damp_mse = if plane == 0 {
                            self.rect_luma_mse(
                                rect,
                                if ctx.hbd.is_some() {
                                    Some(tmp_plane_u16.as_slice())
                                } else {
                                    None
                                },
                                &tmp_plane_u8,
                                ctx.w,
                            )
                        } else {
                            0.0
                        };

                        let damp_frame =
                            patch_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
                        let mut damp_loss = f64::INFINITY;
                        let probe_res = self
                            .session
                            .as_mut()
                            .expect("session active")
                            .with_probe_patch(rect, &damp_frame, opts, &mut |eval| {
                                let sc = select_score(*eval, score_key)?;
                                damp_loss = sc.loss().unwrap_or(f64::INFINITY);
                                Ok(())
                            });
                        if let Err(e) = probe_res {
                            return Err(self.stash_metric_err(e));
                        }
                        if damp_loss + 1e-9 < current_loss {
                            if self.config.rate_weight() > 0.0 && current_loss > 0.0 {
                                let local_psy_gain =
                                    total_units * (current_loss - damp_loss) / current_loss;
                                let local_mse_cost = if plane == 0 {
                                    ((damp_mse - cur_mse) / cur_mse.max(1.0)).max(0.0)
                                } else {
                                    0.0
                                };
                                let net_gain = local_psy_gain - (0.003 + 0.45 * local_mse_cost);
                                let mse_ok = local_mse_cost <= 0.06 || local_psy_gain > 0.12;
                                if mse_ok && net_gain > best_score_gain {
                                    best_choice = Some((RESTORE_WIENER, Some(damped), damp_loss));
                                }
                            } else if current_loss - damp_loss > best_score_gain + 1e-9 {
                                best_choice = Some((RESTORE_WIENER, Some(damped), damp_loss));
                            }
                        }
                    }
                }

                if let Some((win_rtype, win_wiener, win_loss)) = best_choice {
                    if let (Some((py, pu, pv)), Some((pre_y, pre_u, pre_v))) =
                        (lr_hbd.as_mut(), ctx.hbd)
                    {
                        let (dst, src) = match (plane, win_rtype) {
                            (0, RESTORE_NONE) => (py.as_mut_slice(), pre_y),
                            (1, RESTORE_NONE) => (pu.as_mut_slice(), pre_u),
                            (_, RESTORE_NONE) => (pv.as_mut_slice(), pre_v),
                            (0, _) => (py.as_mut_slice(), tmp_plane_u16.as_slice()),
                            (1, _) => (pu.as_mut_slice(), tmp_plane_u16.as_slice()),
                            (_, _) => (pv.as_mut_slice(), tmp_plane_u16.as_slice()),
                        };
                        for r in ry0..ry1 {
                            let off = r * stride + rx0;
                            dst[off..off + (rx1 - rx0)]
                                .copy_from_slice(&src[off..off + (rx1 - rx0)]);
                        }
                    } else {
                        let (dst, src) = match (plane, win_rtype) {
                            (0, RESTORE_NONE) => (lr_y8.as_mut_slice(), ctx.y8),
                            (1, RESTORE_NONE) => (lr_u8.as_mut_slice(), ctx.u8),
                            (_, RESTORE_NONE) => (lr_v8.as_mut_slice(), ctx.v8),
                            (0, _) => (lr_y8.as_mut_slice(), tmp_plane_u8.as_slice()),
                            (1, _) => (lr_u8.as_mut_slice(), tmp_plane_u8.as_slice()),
                            (_, _) => (lr_v8.as_mut_slice(), tmp_plane_u8.as_slice()),
                        };
                        for r in ry0..ry1 {
                            let off = r * stride + rx0;
                            dst[off..off + (rx1 - rx0)]
                                .copy_from_slice(&src[off..off + (rx1 - rx0)]);
                        }
                    }

                    patch_buf.resize(rect.width, rect.height);
                    fill_rect_from_planes(
                        lr_hbd
                            .as_ref()
                            .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
                        (&lr_y8, &lr_u8, &lr_v8),
                        ctx.w,
                        ctx.cw,
                        rect,
                        self.input,
                        self.bit_depth,
                        &mut patch_buf,
                    )
                    .map_err(encode_err_to_pipeline)?;
                    let win_frame = patch_buf.as_frame_view().map_err(encode_err_to_pipeline)?;
                    let apply_res = self
                        .session
                        .as_mut()
                        .expect("session active")
                        .with_apply_patch(rect, &win_frame, opts, &mut |_| Ok(()));
                    if let Err(e) = apply_res {
                        return Err(self.stash_metric_err(e));
                    }

                    pr.units[unit_idx].rtype = win_rtype;
                    if let Some(w_info) = win_wiener {
                        pr.units[unit_idx].wiener = w_info;
                    }
                    current_loss = win_loss;
                    self.lr_units_changed += 1;
                }
            }
        }
        Ok(())
    }
}

/// Halve a packed AV1 CDEF strength (`pri * 4 + sec_idx`), preserving valid
/// signaling ranges.
#[inline]
fn half_cdef_strength(packed: u8) -> u8 {
    let pri = packed / 4;
    let sec_idx = packed % 4;
    let sec_val = sec_idx + u8::from(sec_idx == 3);
    let new_pri = pri / 2;
    let new_sec_val = sec_val / 2;
    let new_sec_idx = new_sec_val - u8::from(new_sec_val == 3);
    new_pri * 4 + new_sec_idx.min(3)
}

/// Scale Wiener filter taps halfway toward the identity filter `[0, 0, 0, 0, 0, 0, 0, 0]`
/// (implicit +128 center tap), clamping strictly within AV1's syntax bounds.
fn damp_wiener_info(src: &WienerInfo, is_chroma: bool) -> WienerInfo {
    let damp_1d = |f: &[i16; 8]| -> [i16; 8] {
        let mut out = [0i16; 8];
        out[0] = if is_chroma {
            0
        } else {
            (f[0] / 2).clamp(WIENER_FILT_TAP0_MINV as i16, WIENER_FILT_TAP0_MAXV as i16)
        };
        out[1] = (f[1] / 2).clamp(WIENER_FILT_TAP1_MINV as i16, WIENER_FILT_TAP1_MAXV as i16);
        out[2] = (f[2] / 2).clamp(WIENER_FILT_TAP2_MINV as i16, WIENER_FILT_TAP2_MAXV as i16);
        out[WIENER_WIN - 1] = out[0];
        out[WIENER_WIN - 2] = out[1];
        out[WIENER_WIN - 3] = out[2];
        out[3] = -2 * (out[0] + out[1] + out[2]);
        out[7] = 0;
        out
    };
    WienerInfo {
        vfilter: damp_1d(&src.vfilter),
        hfilter: damp_1d(&src.hfilter),
    }
}

#[inline]
fn wiener_is_identity(w: &WienerInfo) -> bool {
    w.vfilter[0] == 0
        && w.vfilter[1] == 0
        && w.vfilter[2] == 0
        && w.hfilter[0] == 0
        && w.hfilter[1] == 0
        && w.hfilter[2] == 0
}

fn current_session_loss<S: PatchSession>(
    session: &PreparedPatchSession<S>,
    score_key: Option<&str>,
) -> MetricResult<f64> {
    let mut out = f64::NAN;
    session.with_current(&mut |eval| {
        let sc = select_score(*eval, score_key)?;
        out = sc.loss().ok_or_else(|| {
            whereat::at(
                zenpsy_api::MetricError::new(zenpsy_api::ErrorKind::Internal)
                    .with_message("selected patch score lacks finite loss"),
            )
        })?;
        Ok(())
    })?;
    Ok(out)
}

fn encode_err_to_pipeline(err: At<EncodeError>) -> At<svtav1_types::EncodeError> {
    err.map_error(|e| match e {
        EncodeError::Cancelled(r) => svtav1_types::EncodeError::Cancelled(r),
        EncodeError::UnsupportedConfig(msg) => svtav1_types::EncodeError::UnsupportedConfig(msg),
        EncodeError::Pipeline(p) => p,
        _ => svtav1_types::EncodeError::UnsupportedConfig("zenpsy RDO frame conversion failed"),
    })
}
