//! Native 4:4:4 intra EncDec. The committed tree supplies modes and TX
//! geometry. A separate canvas supplies prediction and receives coded levels.

use alloc::vec::Vec;
use svtav1_types::partition::PartitionType as PredPart;
use svtav1_types::{try_vec, try_with_capacity};

use super::{Bd10CoeffNeighbors, Bd10LumaFrame, Bd10ModeNeighbors, Bd10Sb, bd10_reencode_node};
use crate::entropy::{
    coeff_c::{self, CoeffFc},
    writer::AomWriter,
};
use crate::leaf_funnel::{
    FI_NONE, FunnelFrame, FunnelSrc10, MdRates, TxGate, UnitGeom, cfl_ac_from_frame_recon_hbd,
    cfl_idx_to_alpha, max_uv_tx_dims, predict_unit_hbd, predict_unit_overlay_hbd,
    try_tx_unit_hbd_gated, txb_dims_at_depth, uv_tx_count, uv_tx_type, uv_txb_origin,
};
use crate::partition::{PartitionTree, PartitionType};
use crate::port_enc_dec_cdf::{AVG_CDF_WEIGHT_LEFT, AVG_CDF_WEIGHT_TOP, SbCdfSource};

pub(in crate::pipeline) struct Native444EncDec {
    recon: [Vec<u16>; 3],
    quant_neighbors: [Bd10CoeffNeighbors; 3],
    cdf_neighbors: [Bd10CoeffNeighbors; 3],
    modes: Bd10ModeNeighbors,
    // One reserved slot per SB in this tile's coefficient chain.
    snapshots: Vec<CoeffFc>,
}

impl Native444EncDec {
    pub(in crate::pipeline) fn new(
        width: usize,
        height: usize,
        snapshot_count: usize,
    ) -> crate::EncodeResult<Self> {
        let snapshots = try_with_capacity!(snapshot_count)?;
        let plane = || -> crate::EncodeResult<Vec<u16>> {
            Ok(crate::vecpool::try_zeroed_vec::<u16>(width * height)?)
        };
        let neighbors = || -> crate::EncodeResult<[Bd10CoeffNeighbors; 3]> {
            Ok([
                Bd10CoeffNeighbors::new(width, height)?,
                Bd10CoeffNeighbors::new(width, height)?,
                Bd10CoeffNeighbors::new(width, height)?,
            ])
        };
        Ok(Self {
            recon: [plane()?, plane()?, plane()?],
            quant_neighbors: neighbors()?,
            cdf_neighbors: neighbors()?,
            modes: Bd10ModeNeighbors::new(width, height)?,
            snapshots,
        })
    }

    // C enc_dec_process.c selects neighbours independently of the
    // physically adjacent pixels used for intra prediction.
    pub(in crate::pipeline) fn seed(
        &self,
        source: SbCdfSource,
        index: usize,
        columns: usize,
        initial_qindex: u8,
    ) -> CoeffFc {
        let left = || &self.snapshots[index - 1];
        let top_right = || &self.snapshots[index - columns + 1];
        match source {
            SbCdfSource::FrameContext => CoeffFc::for_qindex(initial_qindex),
            SbCdfSource::Left => left().clone(),
            SbCdfSource::TopRight => top_right().clone(),
            SbCdfSource::LeftBlendedWithTopRight => {
                let mut blended = left().clone();
                blended.avg_cdf_with(top_right(), AVG_CDF_WEIGHT_LEFT, AVG_CDF_WEIGHT_TOP);
                blended
            }
        }
    }

    pub(in crate::pipeline) fn into_recon(self) -> [Vec<u16>; 3] {
        self.recon
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::pipeline) fn encode_sb(
        &mut self,
        tree: &mut PartitionTree,
        src: FunnelSrc10<'_>,
        frame: &FunnelFrame,
        rates: &MdRates,
        origin: (usize, usize),
        tile_mi: crate::intra_edge::TileMi,
        lambda: u64,
        rdoq: bool,
        base_qindex: u8,
        mut context: Option<CoeffFc>,
        stop: &dyn enough::Stop,
    ) -> crate::EncodeResult<()> {
        let bd = frame.bit_depth;
        let mid = 1u16 << (bd - 1);
        let sb_size = frame.sb_mi_size * 4;
        let (x, y) = origin;
        let y_stride = frame.frame_w_px;
        let y_w = sb_size.min(y_stride.saturating_sub(x));
        let y_h = sb_size.min(frame.frame_h_px.saturating_sub(y));
        for r in 0..y_h {
            let off = (y + r) * y_stride + x;
            self.recon[0][off..off + y_w].fill(mid);
        }
        let c_stride = src.c_stride;
        if c_stride != 0 {
            let c_w = sb_size.min(c_stride.saturating_sub(x));
            let c_rows = self.recon[1].len() / c_stride;
            let c_h = sb_size.min(c_rows.saturating_sub(y));
            for plane in &mut self.recon[1..] {
                for r in 0..c_h {
                    let off = (y + r) * c_stride + x;
                    plane[off..off + c_w].fill(mid);
                }
            }
        }
        self.modes.enter_sb(x, y, sb_size, tile_mi);
        for plane in self
            .quant_neighbors
            .iter_mut()
            .chain(&mut self.cdf_neighbors)
        {
            plane.enter_sb(x, y, sb_size, tile_mi);
        }
        let mut qt =
            crate::quant::build_quant_table_bd_sharp(frame.quant_qindex(0), bd, frame.sharpness);
        qt.qm_level = frame.qm_levels[0];
        qt.qmpsnr = frame.qmpsnr;
        qt.allintra = frame.allintra;
        let luma = Bd10LumaFrame {
            coded_lossless: false,
            sb_mi_size: frame.sb_mi_size,
            src10: src.y,
            src_stride: src.y_stride,
            qt: &qt,
            sharpness: frame.sharpness,
            allintra_rd_mult: frame.rdoq_allintra_rd_mult,
            sharp_tx_active: frame.sharp_tx_active,
            hdr_fork: true,
            noise_norm_strength: frame.noise_norm_strength,
            rates,
            real_coeff_ctx: frame.cfg.real_coeff_ctx,
            edge_filter: frame.cfg.edge_filter,
            frame_w: frame.frame_w_px,
            frame_h: frame.frame_h_px,
            bd,
            qm_level: frame.qm_levels[0],
            ssim_rdmult: None,
            inter_refs: None,
            mi_grid: &[],
            mi_stride: 0,
            stop,
        };
        let chroma_qt = core::array::from_fn(|plane| {
            let mut qt = frame.chroma_quant_table_bd_sharp(plane + 1, bd, frame.sharpness);
            qt.qm_level = frame.qm_levels[plane + 1];
            qt.qmpsnr = frame.qmpsnr;
            qt.allintra = frame.allintra;
            qt
        });
        let mut writer = AomWriter::new(0);
        writer.cdf_only = true;
        let mut pass = Superblock {
            state: self,
            frame,
            src,
            luma,
            chroma_qt,
            sb: Bd10Sb {
                lambda,
                rdoq_level: if rdoq { frame.rdoq_level } else { 0 },
                tile_mi,
            },
            base_qindex,
            context: context.as_mut(),
            writer,
            stop,
        };
        pass.visit(tree, x, y, PredPart::None)?;
        if let Some(context) = context {
            debug_assert!(self.snapshots.len() < self.snapshots.capacity());
            self.snapshots.push(context);
        }
        Ok(())
    }
}

struct Superblock<'a, 'b> {
    state: &'a mut Native444EncDec,
    frame: &'b FunnelFrame,
    src: FunnelSrc10<'b>,
    luma: Bd10LumaFrame<'b>,
    chroma_qt: [crate::quant::QuantTable; 2],
    sb: Bd10Sb,
    base_qindex: u8,
    context: Option<&'a mut CoeffFc>,
    writer: AomWriter,
    stop: &'b dyn enough::Stop,
}

impl Superblock<'_, '_> {
    fn visit(
        &mut self,
        tree: &mut PartitionTree,
        x: usize,
        y: usize,
        parent: PredPart,
    ) -> crate::EncodeResult<()> {
        let PartitionTree::Split {
            partition_type,
            width,
            height,
            children,
        } = tree
        else {
            return self.leaf(tree, x, y, parent);
        };
        let (hw, hh) = (usize::from(*width) / 2, usize::from(*height) / 2);
        let (qw, qh) = (hw / 2, hh / 2);
        use PartitionType::*;
        let offsets: &[(usize, usize)] = match partition_type {
            Split => &[(0, 0), (hw, 0), (0, hh), (hw, hh)],
            Horz => &[(0, 0), (0, hh)],
            Vert => &[(0, 0), (hw, 0)],
            HorzA => &[(0, 0), (hw, 0), (0, hh)],
            HorzB => &[(0, 0), (0, hh), (hw, hh)],
            VertA => &[(0, 0), (0, hh), (hw, 0)],
            VertB => &[(0, 0), (hw, 0), (hw, hh)],
            Horz4 => &[(0, 0), (0, qh), (0, 2 * qh), (0, 3 * qh)],
            Vert4 => &[(0, 0), (qw, 0), (2 * qw, 0), (3 * qw, 0)],
            None => unreachable!("PARTITION_NONE is a leaf"),
        };
        let (frame_w, frame_h) = (self.luma.frame_w, self.luma.frame_h);
        let offsets = offsets.iter().filter(|&&(dx, dy)| {
            // PARTITION_SPLIT stores only in-frame quadrants. The other
            // shapes retain their table order after tail clipping.
            *partition_type != Split || (x + dx < frame_w && y + dy < frame_h)
        });
        let parent = match partition_type {
            VertA => PredPart::VertA,
            VertB => PredPart::VertB,
            _ => PredPart::None,
        };
        for (child, &(dx, dy)) in children.iter_mut().zip(offsets) {
            self.visit(child, x + dx, y + dy, parent)?;
        }
        Ok(())
    }

    fn leaf(
        &mut self,
        tree: &mut PartitionTree,
        x: usize,
        y: usize,
        parent: PredPart,
    ) -> crate::EncodeResult<()> {
        crate::stop_check(self.stop)?;
        let PartitionTree::Leaf(d) = tree else {
            unreachable!()
        };
        debug_assert!(!d.use_intrabc && !d.is_inter && d.palette.is_none());
        let (w, h) = (usize::from(d.width), usize::from(d.height));
        let mut sb = self.sb;
        if let Some(tpl) = self.frame.tpl_rdmult.as_ref() {
            if let Some(scale) = tpl.scale_for(
                (y / 4) as i32,
                (x / 4) as i32,
                (w / 4) as i32,
                (h / 4) as i32,
            ) {
                sb.lambda = (sb.lambda as f64 * scale + 0.5) as u64;
            }
        } else if let Some(s) = self.frame.ssim_rdmult.as_ref() {
            let scale = crate::tune::ssim_scale_for_block(
                &s.factors,
                s.num_cols,
                s.num_rows,
                y / 4,
                x / 4,
                w / 4,
                h / 4,
            );
            sb.lambda = (s.pic_full10 as f64 * scale + 0.5) as u64;
        }
        let uv_filter = self.state.modes.filt_type_uv(x, y);
        bd10_reencode_node(
            &self.luma,
            sb,
            tree,
            x,
            y,
            &mut self.state.recon[0],
            &mut self.state.quant_neighbors[0],
            &mut self.state.modes,
            &mut alloc::collections::BTreeSet::new(),
            parent,
        )?;

        let PartitionTree::Leaf(d) = tree else {
            unreachable!()
        };
        let geom = UnitGeom {
            partition: parent,
            mi_row: y / 4,
            mi_col: x / 4,
            bw_px: w,
            bh_px: h,
            sb_mi_size: self.frame.sb_mi_size,
            ss: 0,
            frame_w: self.luma.frame_w,
            frame_h: self.luma.frame_h,
            tile: sb.tile_mi,
        };
        let (uw, uh) = max_uv_tx_dims(w, h);
        let uv_tt = uv_tx_type(d.uv_mode, uw, uh);
        let inputs = [self.src.u, self.src.v];
        let count = uv_tx_count(w, h);
        let mut uv_eobs = [try_with_capacity!(count)?, try_with_capacity!(count)?];
        let level_count = count * uw * uh;
        let mut uv_levels = [
            try_with_capacity!(level_count)?,
            try_with_capacity!(level_count)?,
        ];
        let mut uv_recon = [try_vec![0u16; w * h]?, try_vec![0u16; w * h]?];
        let cfl = d.uv_mode == 13;
        for i in 0..count {
            crate::stop_check(self.stop)?;
            let (dx, dy, tw, th) = uv_txb_origin(w, h, i);
            let (cx, cy) = (x + dx, y + dy);
            let ac = if cfl {
                let mut ac = try_vec![0i16; svtav1_dsp::intra_pred::CFL_BUF_LINE * th]?;
                let stride = self.luma.frame_w;
                // Copy a tight block replicating the aligned edge for a
                // transform that straddles the visible frame.
                let mut luma = try_vec![0u16; tw * th]?;
                for row in 0..th {
                    for col in 0..tw {
                        let yy = (cy + row).min(self.luma.frame_h - 1);
                        let xx = (cx + col).min(stride - 1);
                        luma[row * tw + col] = self.state.recon[0][yy * stride + xx];
                    }
                }
                cfl_ac_from_frame_recon_hbd(&luma, tw, 0, 0, tw, th, tw, th, 0, &mut ac);
                ac
            } else {
                Vec::new()
            };
            for plane in 0..2 {
                let mut pred = try_vec![0u16; tw * th]?;
                let mode = if cfl { 0 } else { d.uv_mode };
                let delta = if cfl { 0 } else { d.uv_angle_delta };
                let recon = &mut self.state.recon[plane + 1];
                let stride = self.src.c_stride;
                let bd = self.luma.bd;
                if count == 1 {
                    predict_unit_hbd(
                        recon,
                        stride,
                        cx,
                        cy,
                        tw,
                        th,
                        mode,
                        delta,
                        FI_NONE,
                        &geom,
                        self.frame.cfg.edge_filter,
                        uv_filter,
                        &mut pred,
                        bd,
                    );
                } else {
                    predict_unit_overlay_hbd(
                        recon,
                        stride,
                        x,
                        y,
                        &uv_recon[plane],
                        w,
                        h,
                        dx,
                        dy,
                        tw,
                        th,
                        mode,
                        delta,
                        FI_NONE,
                        &geom,
                        self.frame.cfg.edge_filter,
                        uv_filter,
                        &mut pred,
                        bd,
                    );
                }
                if cfl {
                    let mut base = try_with_capacity!(pred.len())?;
                    base.extend_from_slice(&pred);
                    let alpha = cfl_idx_to_alpha(d.cfl_alpha_idx, d.cfl_alpha_signs, plane);
                    svtav1_dsp::hbd::cfl_predict_hbd(
                        &ac, &base, tw, &mut pred, tw, alpha, bd, tw, th,
                    );
                }
                let neighbors = &mut self.state.quant_neighbors[plane + 1];
                let (skip, dc) = neighbors.contexts(cx, cy, tw, th, w, h, 1);
                let qt = &self.chroma_qt[plane];
                let out = try_tx_unit_hbd_gated(
                    false,
                    inputs[plane],
                    stride,
                    cy * stride + cx,
                    &pred,
                    tw,
                    0,
                    tw,
                    th,
                    uv_tt,
                    1,
                    skip,
                    dc,
                    qt,
                    sb.rdoq_level,
                    sb.lambda,
                    self.frame.sharpness,
                    false,
                    self.frame.rdoq_allintra_rd_mult,
                    false,
                    self.luma.rates,
                    sb.rdoq_level != 0,
                    bd,
                    qt.qm_level,
                    None,
                    TxGate {
                        enc_pass: true,
                        hdr_fork: true,
                        ..TxGate::default()
                    },
                )?;
                neighbors.record(cx, cy, tw, th, out.cul);
                let visible = tw.min(self.luma.frame_w.saturating_sub(cx));
                for row in 0..th {
                    let local = (dy + row) * w + dx;
                    let samples = &out.recon[row * tw..(row + 1) * tw];
                    uv_recon[plane][local..local + tw].copy_from_slice(samples);
                    if visible != 0 && cy + row < self.luma.frame_h {
                        let dest = (cy + row) * stride + cx;
                        recon[dest..dest + visible].copy_from_slice(&samples[..visible]);
                    }
                }
                uv_eobs[plane].push(out.eob);
                uv_levels[plane].extend_from_slice(&out.qcoeff);
            }
        }

        // coding_loop.c:update_coeff_cdf. For a leaf with residuals, visit
        // each Y TXB and, when present at that index, its U and V TXBs.
        // All-zero leaves update neighbour levels without coding a symbol.
        if let Some(context) = self.context.as_deref_mut() {
            let has_coeff = d.eob != 0 || uv_eobs.iter().flatten().any(|&e| e != 0);
            let tx_dir = if d.filter_intra_mode != FI_NONE {
                crate::leaf_funnel::FIMODE_TO_INTRADIR[usize::from(d.filter_intra_mode)]
            } else {
                d.intra_mode
            };
            let (tw, th) = txb_dims_at_depth(w, h, d.tx_depth);
            for i in 0..(w / tw) * (h / th) {
                let (xx, yy) = (x + i % (w / tw) * tw, y + i / (w / tw) * th);
                let (q, eob, tt) = if d.tx_depth == 0 {
                    (d.qcoeffs.as_slice(), d.eob, d.tx_type)
                } else {
                    (
                        d.txb_qcoeffs[i].as_slice(),
                        d.txb_eobs[i],
                        d.txb_tx_types[i],
                    )
                };
                update_txb(
                    context,
                    &mut self.writer,
                    &mut self.state.cdf_neighbors[0],
                    xx,
                    yy,
                    tw,
                    th,
                    w,
                    h,
                    0,
                    tx_dir,
                    usize::from(tt),
                    q,
                    eob,
                    self.base_qindex,
                    has_coeff,
                );
                if i < count {
                    let (dx, dy, uw, uh) = uv_txb_origin(w, h, i);
                    let len = uw * uh;
                    for plane in 0..2 {
                        update_txb(
                            context,
                            &mut self.writer,
                            &mut self.state.cdf_neighbors[plane + 1],
                            x + dx,
                            y + dy,
                            uw,
                            uh,
                            w,
                            h,
                            1,
                            d.intra_mode,
                            uv_tt,
                            &uv_levels[plane][i * len..(i + 1) * len],
                            uv_eobs[plane][i],
                            self.base_qindex,
                            has_coeff,
                        );
                    }
                }
            }
        }
        let eob = |values: &[u16]| {
            if count == 1 {
                values[0]
            } else {
                values
                    .iter()
                    .enumerate()
                    .fold(0, |mask, (i, &e)| mask | (u16::from(e != 0) << i))
            }
        };
        let [u, v] = uv_levels;
        let [ur, vr] = uv_recon;
        let shift = u32::from(self.frame.bit_depth - 8);
        let narrow = |samples: Vec<u16>| -> crate::EncodeResult<Vec<u8>> {
            let mut out = try_with_capacity!(samples.len())?;
            out.extend(samples.into_iter().map(|x| (x >> shift) as u8));
            Ok(out)
        };
        d.chroma_dec = Some((
            u,
            v,
            eob(&uv_eobs[0]),
            eob(&uv_eobs[1]),
            narrow(ur)?,
            narrow(vr)?,
        ));
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn update_txb(
    context: &mut CoeffFc,
    writer: &mut AomWriter,
    neighbors: &mut Bd10CoeffNeighbors,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bw: usize,
    bh: usize,
    plane: usize,
    mode: u8,
    tx_type: usize,
    levels: &[i32],
    eob: u16,
    qindex: u8,
    has_coeff: bool,
) {
    let cul = if has_coeff {
        let (skip, dc) = neighbors.contexts(x, y, w, h, bw, bh, plane);
        coeff_c::write_coeffs_txb_1d(
            context,
            writer,
            coeff_c::tx_size_from_dims(w, h),
            tx_type,
            plane,
            skip,
            dc,
            levels,
            i32::from(eob),
            usize::from(mode),
            qindex,
            false,
            false,
        ) as u8
    } else {
        0
    };
    neighbors.record(x, y, w, h, cul);
}
