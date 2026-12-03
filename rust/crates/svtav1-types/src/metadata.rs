//! Bitstream metadata payload types (`EbAv1MetadataType`).
//!
//! Pure type definitions with no encoder internals, placed in `svtav1-types` so
//! downstream crates can name `MetadataType` without touching internal modules.

/// C `EbAv1MetadataType` (`Source/API/EbSvtAv1Metadata.h:26`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum MetadataType {
    /// C `EB_AV1_METADATA_TYPE_AOM_RESERVED_0`.
    Reserved0 = 0,
    /// C `EB_AV1_METADATA_TYPE_HDR_CLL`.
    HdrCll = 1,
    /// C `EB_AV1_METADATA_TYPE_HDR_MDCV`.
    HdrMdcv = 2,
    /// C `EB_AV1_METADATA_TYPE_SCALABILITY`.
    Scalability = 3,
    /// C `EB_AV1_METADATA_TYPE_ITUT_T35`.
    ItutT35 = 4,
    /// C `EB_AV1_METADATA_TYPE_TIMECODE`.
    Timecode = 5,
    /// C `EB_AV1_METADATA_TYPE_FRAME_SIZE`.
    FrameSize = 6,
}
