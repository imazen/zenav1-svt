use zenav1_svt::avif::{AvifEncoder, ChromaSubsampling, StillInputFormat};

#[test]
fn support_preserves_native_mono_and_lossless_extensions() {
    for depth in [8, 10] {
        for speed in [1, 6, 10] {
            AvifEncoder::new()
                .with_bit_depth(depth)
                .with_speed(speed)
                .with_lossless(true)
                .validate_configuration()
                .expect("native depth and lossless remain supported");
        }
    }
    let yuv444 = AvifEncoder::new().with_chroma_subsampling(ChromaSubsampling::Yuv444);
    yuv444
        .validate_configuration_for_input(16, 16, StillInputFormat::Yuv444)
        .expect("8-bit 4:4:4 stills are supported");
    assert!(
        yuv444
            .validate_configuration_for_input(16, 16, StillInputFormat::Yuv420)
            .is_err()
    );
}

#[test]
fn query_and_encoder_reject_unimplemented_formats() {
    let y = vec![100; 8 * 8];
    for config in [
        AvifEncoder::new().with_bit_depth(12),
        AvifEncoder::new()
            .with_chroma_subsampling(ChromaSubsampling::Yuv444)
            .with_bit_depth(10),
        AvifEncoder::new().with_quality(f32::NAN),
    ] {
        let query = config.validate_configuration().unwrap_err().to_string();
        let actual = config.encode_y8(&y, 8, 8, 8).unwrap_err().to_string();
        assert_eq!(query, actual);
    }
}
