//! Raw OBU metadata placement and decoder acceptance.
//!
//! The writer itself is unit-tested in the encoder crate. This integration
//! test proves the public pipeline/facade wiring end to end: HDR CLL then
//! HDR MDCV after the key-frame sequence header, ITU-T T.35 before the frame
//! header, payload bytes unchanged, and the resulting stream accepted by both
//! independent AV1 decoders used by the gates.

use std::path::{Path, PathBuf};
use std::process::Command;

use svtav1_encoder::port_picstruct::PredStructure;
use svtav1_encoder::speed_config::NativePreset;
use svtav1_encoder::{
    pipeline::{EncodePipeline, MetadataType, OwnedMetadata},
    rate_control::{RcConfig, RcMode},
};
use zenav1_svt::avif::AvifEncoder;

const W: usize = 64;
const H: usize = 64;
const CLL: &[u8] = &[0x12, 0x34, 0x56, 0x78];
const MDCV: &[u8] = &[0x20; 24];
const T35: &[u8] = &[0xb5, 0x00, 0x3c, 0x00, 0x01];

fn planes() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut y = vec![0u8; W * H];
    for r in 0..H {
        for c in 0..W {
            y[r * W + c] = ((c * 2 + r) & 0xff) as u8;
        }
    }
    let u = vec![96u8; (W / 2) * (H / 2)];
    let v = vec![160u8; (W / 2) * (H / 2)];
    (y, u, v)
}

fn metadata_entries() -> Vec<OwnedMetadata> {
    [
        (MetadataType::HdrCll, CLL),
        (MetadataType::HdrMdcv, MDCV),
        (MetadataType::ItutT35, T35),
    ]
    .into_iter()
    .map(|(ty, payload)| OwnedMetadata {
        ty,
        payload: payload.to_vec(),
    })
    .collect()
}

fn encode_pipeline_stream() -> Vec<u8> {
    let (y, u, v) = planes();
    let rc = RcConfig {
        mode: RcMode::Cqp,
        qp: 32,
        ..RcConfig::default()
    };
    let mut p = EncodePipeline::new_with_preset(
        W as u32,
        H as u32,
        NativePreset::new(6).expect("preset 6"),
        rc,
        0,
        1,
    )
    .with_chroma_420(true);
    p.metadata = metadata_entries();
    p.try_encode_frame_420(&y, &u, &v, W)
        .expect("metadata stream must encode")
}

fn encode_avif_stream() -> Vec<u8> {
    let (y, u, v) = planes();
    let mut enc = AvifEncoder::new().with_quality(70.0).with_speed(6);
    for md in metadata_entries() {
        enc = enc.with_metadata(md.ty, md.payload);
    }
    enc.encode_yuv420(&y, &u, &v, W as u32, H as u32, W as u32)
        .expect("AvifEncoder metadata stream must encode")
        .into_data()
}

fn uleb128(bytes: &[u8], pos: &mut usize) -> usize {
    let mut value = 0usize;
    for i in 0..8 {
        let b = bytes[*pos];
        *pos += 1;
        value |= usize::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return value;
        }
    }
    panic!("invalid leb128 OBU size");
}

fn parse_obus(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let header = bytes[pos];
        pos += 1;
        assert_eq!(header & 0x80, 0, "obu_forbidden_bit must be zero");
        assert_eq!(header & 0x01, 0, "obu_reserved_1bit must be zero");
        assert_eq!(header & 0x04, 0, "test streams do not use OBU extensions");
        let ty = (header >> 3) & 0x0f;
        assert_ne!(header & 0x02, 0, "obu_has_size_field must be set");
        let len = uleb128(bytes, &mut pos);
        let end = pos + len;
        assert!(end <= bytes.len(), "truncated OBU payload");
        out.push((ty, bytes[pos..end].to_vec()));
        pos = end;
    }
    out
}

fn assert_metadata_layout(stream: &[u8]) {
    let obus = parse_obus(stream);
    let types: Vec<u8> = obus.iter().map(|(ty, _)| *ty).collect();
    assert_eq!(
        types,
        vec![2, 1, 5, 5, 5, 6],
        "temporal delimiter, sequence header, CLL, MDCV, T35, frame"
    );
    let metadata: Vec<&[u8]> = obus[2..5]
        .iter()
        .map(|(_, payload)| payload.as_slice())
        .collect();
    for (md, ty, payload) in [
        (metadata[0], MetadataType::HdrCll, CLL),
        (metadata[1], MetadataType::HdrMdcv, MDCV),
        (metadata[2], MetadataType::ItutT35, T35),
    ] {
        assert_eq!(md[0], ty as u8, "metadata type byte");
        assert_eq!(&md[1..1 + payload.len()], payload, "payload bytes changed");
        assert_eq!(md.len(), 1 + payload.len() + 1, "one trailing-bits byte");
        assert_eq!(md[1 + payload.len()], 0x80, "byte-aligned trailing bits");
    }
}

fn scratch_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/metadata-obu-test")
        .join(format!("run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch under target/");
    dir
}

fn run_decoder(program: &str, args: &[String], what: &str) {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{program} is required for {what}: {e}"));
    assert!(
        output.status.success(),
        "{program} rejected the metadata stream: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn metadata_obus_are_placed_in_c_order_for_stills() {
    let pipeline_stream = encode_pipeline_stream();
    let avif_stream = encode_avif_stream();
    assert_metadata_layout(&pipeline_stream);
    assert_metadata_layout(&avif_stream);
}

#[test]
fn ra_per_frame_metadata_survives_mutation_hidden_show_existing_and_clear_on_flush() {
    let (base_y, u, v) = planes();
    // Exercise both a 4-frame split short tail (multiple mini-GOP passes after
    // delayed intra staging) and a 5-frame full mini-GOP window.
    for frame_count in [4usize, 5] {
        let rc = RcConfig {
            mode: RcMode::Cqp,
            qp: 36,
            ..RcConfig::default()
        };
        let mut p = EncodePipeline::new_with_preset(
            W as u32,
            H as u32,
            NativePreset::new(8).expect("preset 8"),
            rc,
            2,
            16,
        )
        .with_chroma_420(true)
        .with_pred_structure(PredStructure::RandomAccess);

        let mut stream = Vec::new();
        for f in 0..frame_count {
            let mut y = base_y.clone();
            for (idx, px) in y.iter_mut().enumerate() {
                *px = px.wrapping_add(((f * 19 + idx / W) & 0x3f) as u8);
            }
            let tag = 0xa0u8 + f as u8;
            p.metadata = vec![
                OwnedMetadata {
                    ty: MetadataType::HdrCll,
                    payload: CLL.to_vec(),
                },
                OwnedMetadata {
                    ty: MetadataType::HdrMdcv,
                    payload: MDCV.to_vec(),
                },
                OwnedMetadata {
                    ty: MetadataType::ItutT35,
                    payload: vec![0xb5, 0x00, 0x3c, 0x00, tag],
                },
            ];
            stream.extend_from_slice(
                &p.try_encode_frame_420(&y, &u, &v, W)
                    .expect("RA frame must encode"),
            );
        }
        // Mutating or clearing live metadata before flush must not strip metadata
        // from already-buffered inputs or hidden frames waiting for show_existing.
        p.metadata.clear();
        stream.extend_from_slice(&p.try_flush().expect("RA flush must succeed"));

        let obus = parse_obus(&stream);
        let mut tus: Vec<Vec<(u8, Vec<u8>)>> = Vec::new();
        for obu in obus {
            if obu.0 == 2 {
                tus.push(Vec::new());
            } else {
                let tu = tus.last_mut().expect("stream must start with a TD OBU");
                tu.push(obu);
            }
        }
        assert_eq!(
            tus.len(),
            frame_count,
            "RA stream ({frame_count} frames) should have one TU per displayed frame"
        );

        let mut cll_count = 0usize;
        let mut mdcv_count = 0usize;
        let mut show_existing_tus = 0usize;
        let mut t35_tags = Vec::new();

        for (tu_idx, tu) in tus.iter().enumerate() {
            let frame_positions: Vec<usize> = tu
                .iter()
                .enumerate()
                .filter_map(|(i, (ty, _))| matches!(*ty, 3 | 6).then_some(i))
                .collect();
            assert!(
                !frame_positions.is_empty(),
                "TU {tu_idx} must contain at least one frame or frame header"
            );
            let displayed_pos = *frame_positions.last().unwrap();
            if tu[displayed_pos].0 == 3 {
                show_existing_tus += 1;
            }
            for (i, (ty, payload)) in tu.iter().enumerate() {
                if *ty != 5 {
                    continue;
                }
                let md_ty = payload[0];
                let md_body = &payload[1..payload.len() - 1];
                assert_eq!(payload[payload.len() - 1], 0x80, "trailing bits");
                if md_ty == MetadataType::HdrCll as u8 {
                    assert_eq!(tu_idx, 0, "HDR CLL belongs only on the key TU");
                    cll_count += 1;
                } else if md_ty == MetadataType::HdrMdcv as u8 {
                    assert_eq!(tu_idx, 0, "HDR MDCV belongs only on the key TU");
                    mdcv_count += 1;
                } else if md_ty == MetadataType::ItutT35 as u8 {
                    assert!(
                        i < displayed_pos
                            && (frame_positions.len() == 1
                                || i > frame_positions[frame_positions.len() - 2]),
                        "T.35 in TU {tu_idx} must precede only the shown frame at {displayed_pos}, not a hidden frame ({frame_positions:?})"
                    );
                    assert_eq!(md_body.len(), 5);
                    t35_tags.push(md_body[4]);
                }
            }
        }

        assert_eq!(cll_count, 1, "expected exactly one key HDR CLL OBU");
        assert_eq!(mdcv_count, 1, "expected exactly one key HDR MDCV OBU");
        assert!(
            show_existing_tus >= 1,
            "RA hier=2 window ({frame_count} frames) should exercise at least one hidden frame + show_existing TU"
        );
        let expected: Vec<u8> = (0..frame_count).map(|f| 0xa0u8 + f as u8).collect();
        assert_eq!(
            t35_tags, expected,
            "each displayed TU ({frame_count} frames) must emit its own input's T.35 payload"
        );
    }
}

#[cfg(feature = "avif-container")]
#[test]
fn animation_with_alpha_emits_color_metadata_only_on_color_track() {
    use zenav1_svt::avif::animation::{AnimationFrame, AnimationTiming};

    let (base_y, u, v) = planes();
    let y1: Vec<u8> = base_y.iter().map(|p| p.wrapping_add(17)).collect();
    let alpha0 = vec![128u8; W * H];
    let alpha1 = vec![240u8; W * H];
    let frames = [
        AnimationFrame {
            y: &base_y,
            u: &u,
            v: &v,
            y_stride: W,
            alpha: Some(&alpha0),
            duration: 100,
        },
        AnimationFrame {
            y: &y1,
            u: &u,
            v: &v,
            y_stride: W,
            alpha: Some(&alpha1),
            duration: 100,
        },
    ];
    let mut enc = AvifEncoder::new().with_quality(70.0).with_speed(6);
    for md in metadata_entries() {
        enc = enc.with_metadata(md.ty, md.payload);
    }
    let avif = enc
        .encode_animation_yuv420(
            &frames,
            W as u32,
            H as u32,
            AnimationTiming { timescale: 1000 },
        )
        .expect("animation with alpha must encode");

    let parser = zenavif_parse::AvifParser::from_bytes(&avif).expect("valid animated AVIF");
    let info = parser.animation_info().expect("animation track present");
    assert_eq!(info.frame_count, 2);
    assert!(info.has_alpha, "alpha track must be present");

    for (idx, frame_res) in parser.frames().enumerate() {
        let frame = frame_res.expect("parse animation frame");
        let color_md_types: Vec<u8> = parse_obus(&frame.data)
            .into_iter()
            .filter_map(|(ty, body)| (ty == 5).then(|| body[0]))
            .collect();
        if idx == 0 {
            assert_eq!(
                color_md_types,
                vec![
                    MetadataType::HdrCll as u8,
                    MetadataType::HdrMdcv as u8,
                    MetadataType::ItutT35 as u8,
                ],
                "color key sample should carry CLL, MDCV, and T.35"
            );
        } else {
            assert_eq!(
                color_md_types,
                vec![MetadataType::ItutT35 as u8],
                "color inter sample should carry T.35"
            );
        }
        let alpha = frame.alpha_data.expect("alpha sample present");
        let alpha_md_count = parse_obus(&alpha)
            .into_iter()
            .filter(|(ty, _)| *ty == 5)
            .count();
        assert_eq!(
            alpha_md_count, 0,
            "alpha frame {idx} must not inherit color HDR/T.35 metadata OBUs"
        );
    }
}

#[test]
fn metadata_obus_decode_cleanly_on_aomdec_and_dav1d() {
    if std::env::var_os("ZENAV1_SKIP_DECODER_TESTS").is_some() {
        eprintln!("metadata_obu decode test skipped by ZENAV1_SKIP_DECODER_TESTS");
        return;
    }
    let pipeline_stream = encode_pipeline_stream();
    let avif_stream = encode_avif_stream();
    assert_metadata_layout(&pipeline_stream);
    assert_metadata_layout(&avif_stream);
    let dir = scratch_dir();
    let obu = dir.join("stream.obu");
    let aom_out = dir.join("aomdec.yuv");
    let dav1d_out = dir.join("dav1d.yuv");
    std::fs::write(&obu, pipeline_stream).expect("write stream");
    run_decoder(
        &std::env::var("AOMDEC").unwrap_or_else(|_| "aomdec".into()),
        &[
            "--rawvideo".into(),
            "-o".into(),
            aom_out.to_string_lossy().into_owned(),
            obu.to_string_lossy().into_owned(),
        ],
        "the aomdec leg",
    );
    run_decoder(
        &std::env::var("DAV1D").unwrap_or_else(|_| "dav1d".into()),
        &[
            "-q".into(),
            "-i".into(),
            obu.to_string_lossy().into_owned(),
            "-o".into(),
            dav1d_out.to_string_lossy().into_owned(),
        ],
        "the dav1d leg",
    );
    let expected_len = W * H + 2 * (W / 2) * (H / 2);
    let aom_bytes = std::fs::read(&aom_out).expect("aomdec output");
    let dav1d_bytes = std::fs::read(&dav1d_out).expect("dav1d output");
    assert_eq!(aom_bytes.len(), expected_len, "unexpected aomdec YUV size");
    assert_eq!(
        dav1d_bytes, aom_bytes,
        "dav1d and aomdec reconstructions differ"
    );
    let _ = std::fs::remove_dir_all(dir);
}
