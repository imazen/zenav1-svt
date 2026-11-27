//! Decoder acceptance for Ratchet `luminance_qp_bias` on the random-access
//! path. The strict C byte gate is `tools/still_knobs_iqa_gate.sh`; this
//! nextest surface catches the independent failure mode "the feature produced
//! a stream a decoder rejects" without needing the C oracle.

use std::path::{Path, PathBuf};
use std::process::Command;

use svtav1_encoder::hdr_mode::HdrForkConfig;
use svtav1_encoder::pipeline::EncodePipeline;
use svtav1_encoder::port_picstruct::{HIERARCHICAL_LEVELS_AUTO, PredStructure};
use svtav1_encoder::rate_control::RcConfig;
use svtav1_encoder::reference::SvtReference;
use svtav1_encoder::speed_config::NativePreset;

const W: usize = 64;
const H: usize = 64;
const FRAMES: usize = 5;

fn frame(f: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    // The identity harness's gradient, translated right by 3 px/frame with
    // edge replication: nonzero temporal layers have real residuals while the
    // mean stays in the same range as the measured oracle cell.
    let mut y = vec![0u8; W * H];
    for r in 0..H {
        for c in 0..W {
            let sc = (c as i64 - 3 * f as i64).clamp(0, W as i64 - 1) as usize;
            y[r * W + c] = ((r * 255 / H) as u8) ^ (((sc * 3) & 0x3f) as u8);
        }
    }
    let chroma = vec![128u8; (W / 2) * (H / 2)];
    (y, chroma.clone(), chroma)
}

fn encode_luminance_bias(bias: u8) -> Vec<u8> {
    let rc = RcConfig {
        qp: 35,
        ..RcConfig::default()
    };
    let mut p = EncodePipeline::new_with_preset(
        W as u32,
        H as u32,
        NativePreset::new(6).expect("preset 6"),
        rc,
        HIERARCHICAL_LEVELS_AUTO,
        64,
    )
    .with_chroma_420(true)
    .with_pred_structure(PredStructure::RandomAccess);
    p.reference = SvtReference::Ratchet;
    p.hdr = HdrForkConfig::ratchet();
    p.hdr.luminance_qp_bias = bias;

    let mut out = Vec::new();
    for f in 0..FRAMES {
        let (y, u, v) = frame(f);
        out.extend_from_slice(
            &p.try_encode_frame_420(&y, &u, &v, W)
                .unwrap_or_else(|e| panic!("frame {f} must encode: {e}")),
        );
    }
    out.extend_from_slice(&p.try_flush().expect("RA tail must flush"));
    assert!(!out.is_empty());
    out
}

fn scratch_dir() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/luminance-qp-bias-test");
    let dir = root.join(format!("run-{}", std::process::id()));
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
        "{program} rejected the luminance_qp_bias stream: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn luminance_qp_bias_random_access_stream_decodes_in_aomdec_and_dav1d() {
    if std::env::var_os("ZENAV1_SKIP_DECODER_TESTS").is_some() {
        eprintln!("luminance_qp_bias decode test skipped by ZENAV1_SKIP_DECODER_TESTS");
        return;
    }
    let dir = scratch_dir();
    let obu = dir.join("stream.obu");
    let aom_out = dir.join("aomdec.yuv");
    let dav1d_out = dir.join("dav1d.yuv");
    let stream_bias50 = encode_luminance_bias(50);
    let stream_bias0 = encode_luminance_bias(0);
    assert_ne!(
        stream_bias50, stream_bias0,
        "luminance_qp_bias = 50 must affect the RA bitstream relative to bias = 0"
    );
    std::fs::write(&obu, stream_bias50).expect("write stream");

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

    let aom = std::fs::read(&aom_out).expect("aomdec output");
    let dav1d = std::fs::read(&dav1d_out).expect("dav1d output");
    let frame_len = W * H + 2 * (W / 2) * (H / 2);
    assert_eq!(
        aom.len(),
        FRAMES * frame_len,
        "aomdec decoded the wrong number of 8-bit I420 samples"
    );
    assert_eq!(dav1d, aom, "dav1d and aomdec reconstructions differ");
    let _ = std::fs::remove_dir_all(dir);
}
