use svtav1_encoder::pipeline::{
    CdefFbPrep, CdefPick, CdefRefineCtx, FrameRestInfo, LrRefineCtx, PostFilterRdoRefiner,
    apply_cdef_frame, apply_cdef_frame_hbd, apply_restoration_frame, apply_restoration_frame_bd,
    save_lr_boundaries, save_lr_boundaries_bd,
};
use svtav1_types::chroma::ChromaFormat;
use zenpixels::PixelRect;
use zenpsy_api::{
    MetricResult, PatchDecision, PatchSession, PreparePatchSession, PreparedPatchSession,
    PreparedReference,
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
        input: &'a ValidatedPsyInput,
        bit_depth: u8,
        config: &'a PsyRdoConfig,
        pulse: &'a dyn how_far::Pulse,
    ) -> Self {
        Self {
            prepared,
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
        if self.first_baseline_loss.is_none() {
            self.first_baseline_loss = Some(loss);
        }
        Ok(loss)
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
        // also evaluate per-64x64 off=(0,0) via a candidate 2-entry table.
        let was_single = cdef.bits == 0;
        let orig_cdef = cdef.clone();
        if was_single {
            cdef.bits = 1;
            cdef.strengths.push((0, 0));
            cdef.fb_idx = vec![0u8; nvfb * nhfb];
            cdef.nhfb = nhfb;
        }
        if cdef.strengths.len() < 2 || cdef.fb_idx.len() < nvfb * nhfb {
            *cdef = orig_cdef;
            return Ok(());
        }

        let opts = build_base_eval_opts(self.pulse, self.config);
        // Only clone the active bit-depth working buffers (avoid copying unused
        // 8-bit buffers when running on 10/12-bit HBD).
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

        let mut current_loss = self.reset_or_prepare_session(
            cand_hbd
                .as_ref()
                .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
            (&cand_y8, &cand_u8, &cand_v8),
            ctx.w,
            ctx.acw,
            opts,
        )?;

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
        // Prepared once per 64x64 block (reusing dlist, src_y, directions, and
        // variances across all candidate strengths with zero per-candidate allocs).
        let mut prep = CdefFbPrep::new();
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

                let fb = fbr * nhfb + fbc;
                let cur_idx = cdef.fb_idx[fb] as usize;
                let mut best_idx = cur_idx;
                let mut best_loss = current_loss;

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
                    if cand_loss + 1e-9 < best_loss {
                        best_loss = cand_loss;
                        best_idx = cand_idx;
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

        if was_single && changed_here == 0 {
            *cdef = orig_cdef;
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

        if let (Some((py, pu, pv)), Some((pre_y, pre_u, pre_v)), Some((post_y, post_u, post_v))) =
            (lr_hbd.as_mut(), ctx.pre_cdef_hbd, ctx.hbd)
        {
            let bounds = save_lr_boundaries_bd::<u16>(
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
            );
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
                &bounds,
                ctx.bit_depth,
            );
        } else {
            let bounds = save_lr_boundaries(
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
            );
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
                &bounds,
            );
        }

        // Reuses `self.base_buf` and `self.session` via `reset_candidate` when
        // CDEF refinement already built the metric session.
        let mut current_loss = self.reset_or_prepare_session(
            lr_hbd
                .as_ref()
                .map(|(y, u, v)| (y.as_slice(), u.as_slice(), v.as_slice())),
            (&lr_y8, &lr_u8, &lr_v8),
            ctx.w,
            ctx.cw,
            opts,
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
            if pr.frame_rtype == svtav1_dsp::restoration::RESTORE_NONE {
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

            for (unit_idx, limits) in unit_rects {
                ctx.stop
                    .check()
                    .map_err(|r| whereat::at!(svtav1_types::EncodeError::Cancelled(r)))?;
                if pr.units[unit_idx].rtype == svtav1_dsp::restoration::RESTORE_NONE {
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

                // Build candidate patch with ONLY `plane` reverted to pre-LR (RESTORE_NONE).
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
                let mut candidate_loss = f64::INFINITY;
                let score_key = self.config.score_key();
                let try_res = self.session.as_mut().expect("session active").try_patch(
                    rect,
                    &patch_frame,
                    opts,
                    &mut |eval| {
                        let sc = select_score(*eval, score_key)?;
                        candidate_loss = sc.loss().unwrap_or(f64::INFINITY);
                        if candidate_loss + 1e-9 < current_loss {
                            Ok(PatchDecision::Commit)
                        } else {
                            Ok(PatchDecision::Rollback)
                        }
                    },
                );
                let decision = match try_res {
                    Ok(d) => d,
                    Err(e) => return Err(self.stash_metric_err(e)),
                };

                if decision == PatchDecision::Commit {
                    // Copy reverted plane samples into our live lr_* buffer.
                    let rx0 = limits.h_start.max(0) as usize;
                    let ry0 = limits.v_start.max(0) as usize;
                    let rx1 = (limits.h_end.max(0) as usize).min(pw);
                    let ry1 = (limits.v_end.max(0) as usize).min(ph);
                    let stride = if plane == 0 { ctx.w } else { ctx.cw };
                    if let (Some((py, pu, pv)), Some((pre_y, pre_u, pre_v))) =
                        (lr_hbd.as_mut(), ctx.hbd)
                    {
                        let (dst, src) = match plane {
                            0 => (py.as_mut_slice(), pre_y),
                            1 => (pu.as_mut_slice(), pre_u),
                            _ => (pv.as_mut_slice(), pre_v),
                        };
                        for r in ry0..ry1 {
                            let off = r * stride + rx0;
                            dst[off..off + (rx1 - rx0)]
                                .copy_from_slice(&src[off..off + (rx1 - rx0)]);
                        }
                    } else {
                        let (dst, src) = match plane {
                            0 => (lr_y8.as_mut_slice(), ctx.y8),
                            1 => (lr_u8.as_mut_slice(), ctx.u8),
                            _ => (lr_v8.as_mut_slice(), ctx.v8),
                        };
                        for r in ry0..ry1 {
                            let off = r * stride + rx0;
                            dst[off..off + (rx1 - rx0)]
                                .copy_from_slice(&src[off..off + (rx1 - rx0)]);
                        }
                    }
                    pr.units[unit_idx].rtype = svtav1_dsp::restoration::RESTORE_NONE;
                    current_loss = candidate_loss;
                    self.lr_units_changed += 1;
                }
            }
        }
        Ok(())
    }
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
