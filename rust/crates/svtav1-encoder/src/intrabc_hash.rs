//! IntraBC frame hash table — CRC-32C block hashing, the frame-level hash
//! pyramid, hierarchical bucket insertion, and the per-block hash query
//! (IBC chunk 4, `docs/ibc-port-map.md` §D).
//!
//! C sources (SVT-AV1 v4.2.0, verified line-for-line):
//! - `hash.c:15-76` — CRC-32C (Castagnoli, poly `0x82f63b78` reversed),
//!   table-driven software fallback `svt_av1_get_crc32c_value_c`. The RTCD
//!   SSE4.2 / ARM-CRC32 variants are bit-identical by construction (same
//!   polynomial); this port implements the table version byte-at-a-time,
//!   which produces the same CRC as C's quadword-at-a-time loop (CRC is
//!   chunking-invariant over the same byte sequence).
//! - `hash_motion.c:34-93` — 2×2 pixel gather + the identity (bd8) pack.
//!   The HBD xor pack (`get_xor_hash_value_hbd`) is intentionally NOT
//!   ported: the entire IBC hash path is 8-bit-forced (map §A.3 fact 1 —
//!   the frame build hashes the 8-bit `enhanced_pic` link and the query
//!   passes `use_highbitdepth = 0` hardcoded, av1me.c:1071).
//! - `hash_motion.c:153-216` — frame-level 2×2 base + N×N pyramid
//!   (`svt_av1_generate_block_2x2_hash_value` /
//!   `svt_av1_generate_block_hash_value`).
//! - `hash_motion.c:101-151, 218-307` — the bucket table
//!   (`1 << (16+3)` buckets), the capped append
//!   (`hash_table_add_to_table`, drop-later-never-replace), and the
//!   hierarchical coarse-to-fine insertion order
//!   (`svt_aom_rtime_alloc_svt_av1_add_to_hash_map_by_row_with_precal_
//!   data`) — the insertion order IS the DV cost-tie tie-break (first
//!   inserted wins strict-`<` compares in `svt_av1_intrabc_hash_search`),
//!   so it is byte-exactness-critical, not a perf detail.
//! - `hash_motion.c:309-385` — the per-block query
//!   (`svt_av1_get_block_hash_value`) with its ping-pong scratch buffers.
//! - `md_config_process.c:585-617` — the frame-level build driver
//!   (`generate_ibc_data`): 2×2 base, then per-size pyramid 4..=
//!   `max_block_size_hash`, adding each size to the table except 4×4 when
//!   `pic_disallow_4x4` (the size-4 hash array is STILL generated — it is
//!   the pyramid source for size 8).
//!
//! Every function here is differentially locked against the exported C
//! symbols in `tests/c_parity_intrabc_hash.rs` (values, bucket contents
//! AND order, query results).

use alloc::vec;
use alloc::vec::Vec;
use archmage::prelude::*;

// =============================================================================
// CRC-32C (hash.c:15-76)
// =============================================================================

/// C `POLY` (hash.c:15): CRC-32C (iSCSI/Castagnoli) polynomial, reversed.
const POLY: u32 = 0x82f6_3b78;

/// The byte-at-a-time table (`crc32c_table[0]` of hash.c:25-42). C builds
/// 8 tables for its quadword loop; only table 0 affects the mathematical
/// result (tables 1-7 are a speed transform), so this port builds table 0
/// alone, at compile time.
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut crc = n as u32;
        let mut k = 0;
        while k < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
            k += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
};

/// C `svt_av1_get_crc32c_value_c` (hash.c:55-76). Byte-at-a-time over the
/// same table — identical output to C's alignment-prologue + quadword loop
/// (CRC over the same bytes is independent of processing chunk size).
pub fn crc32c(buf: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in buf {
        crc = CRC32C_TABLE[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

// =============================================================================
// Hash-key composition (hash_motion.c:17-18, 59-76)
// =============================================================================

/// C `crc_bits` (hash_motion.c:17).
pub const CRC_BITS: u32 = 16;
/// C `block_size_bits` (hash_motion.c:18).
pub const BLOCK_SIZE_BITS: u32 = 3;
/// Bucket count: C `max_addr = 1 << (crc_bits + block_size_bits)`
/// (hash_motion.c:24/109).
pub const HASH_TABLE_BUCKETS: usize = 1 << (CRC_BITS + BLOCK_SIZE_BITS);

/// C `hash_block_size_to_index` (hash_motion.c:59-76). Returns `None` for
/// non-power-of-two / out-of-range sizes (C returns -1 and asserts).
#[inline]
pub fn hash_block_size_to_index(block_size: i32) -> Option<u32> {
    match block_size {
        4 => Some(0),
        8 => Some(1),
        16 => Some(2),
        32 => Some(3),
        64 => Some(4),
        128 => Some(5),
        _ => None,
    }
}

/// C `get_identity_hash_value` (hash_motion.c:78-82): the 2×2 bd8 base
/// "hash" is just the four pixels packed big-endian-wise into one u32.
#[inline]
fn identity_hash_value(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (u32::from(a) << 24) + (u32::from(b) << 16) + (u32::from(c) << 8) + u32::from(d)
}

// =============================================================================
// Frame-level hash pyramid (hash_motion.c:153-216)
// =============================================================================

/// C `svt_av1_generate_block_2x2_hash_value` (hash_motion.c:153-190), bd8
/// arm only (see module doc). Writes `dst[y * w + x]` for every 2×2
/// top-left `(x, y)` with `x < w-1`, `y < h-1`; positions in the last
/// column/row of the `w*h` array are left untouched (C leaves them as
/// malloc garbage — callers never read them).
///
/// `w`/`h` are C's `y_crop_width`/`y_crop_height` — at the
/// `generate_ibc_data` call site these are the ALIGNED picture dims
/// (`pcs->ppcs->aligned_width/height`; the `enhanced_pic` 8-bit link sets
/// `y_crop_* = width/height` of the padded source, pic_buffer_desc.c:510+).
pub fn generate_block_2x2_hash_value(
    pic: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    dst: &mut [u32],
) {
    debug_assert!(dst.len() >= w * h);
    // Same signed-vs-usize hazard as `generate_block_hash_value` below, for
    // the 2x2 base case (C `svt_av1_generate_block_2x2_hash_value`,
    // hash_motion.c:170-190). A 1x1 or 0-sized picture makes `w - 2 + 1`
    // underflow; C's signed `x_end` just yields an empty loop.
    let (Some(x_end), Some(y_end)) = ((w + 1).checked_sub(2), (h + 1).checked_sub(2)) else {
        return;
    };
    for y in 0..y_end {
        for x in 0..x_end {
            let p = &pic[y * stride + x..];
            let p0 = p[0];
            let p1 = p[1];
            let p2 = p[stride];
            let p3 = p[stride + 1];
            dst[y * w + x] = identity_hash_value(p0, p1, p2, p3);
        }
    }
}

/// C `svt_av1_generate_block_hash_value` (hash_motion.c:192-216): the
/// N×N hash at `(x, y)` is CRC-32C over the four (N/2)-hashes at
/// `(x, y)`, `(x+N/2, y)`, `(x, y+N/2)`, `(x+N/2, y+N/2)` serialized as
/// 16 bytes — C casts the `uint32_t p[4]` array to bytes, i.e.
/// LITTLE-ENDIAN per-word byte order on every supported target; this port
/// uses `to_le_bytes` explicitly.
pub fn generate_block_hash_value(
    w: usize,
    h: usize,
    block_size: usize,
    src: &[u32],
    dst: &mut [u32],
) {
    debug_assert!(src.len() >= w * h && dst.len() >= w * h);
    // C computes these as SIGNED ints (hash_motion.c:195-196):
    //     const int x_end = picture->y_crop_width  - block_size + 1;
    //     const int y_end = picture->y_crop_height - block_size + 1;
    // and `for (x_pos = 0; x_pos < x_end; ...)` simply does not execute when
    // the result is negative — a picture smaller than the hash block produces
    // no hashes, which is well-defined and is what C ships.
    //
    // In `usize` that subtraction UNDERFLOWS and wraps to ~2^64, so the loop
    // ran essentially forever and indexed straight off the end. MEASURED: a
    // 32x32 screen frame at preset 0 panicked with "index out of bounds: the
    // len is 1024 but the index is 1024" (`src[pos]`, y=0 x=1024) through the
    // PUBLIC encode API. Found by tools/identity_full_8bit.sh's dims tier —
    // no previous gate encoded anything smaller than 60x60 with the
    // screen-content tools armed.
    //
    // `checked_sub` reproduces C's "loop body never runs" for the same inputs.
    let (Some(x_end), Some(y_end)) = (
        (w + 1).checked_sub(block_size),
        (h + 1).checked_sub(block_size),
    ) else {
        return;
    };
    let src_size = block_size >> 1;
    incant!(
        generate_block_hash_value(x_end, y_end, w, src_size, src, dst),
        [v3, neon_crc, scalar]
    )
}

#[cfg(target_arch = "x86_64")]
#[arcane]
fn generate_block_hash_value_v3(
    _token: X64V3Token,
    x_end: usize,
    y_end: usize,
    w: usize,
    src_size: usize,
    src: &[u32],
    dst: &mut [u32],
) {
    if x_end == 0 || y_end == 0 {
        return;
    }
    let row_step = src_size * w;
    for y in 0..y_end {
        let base = y * w;
        let top = &src[base..base + x_end + src_size];
        let bot = &src[base + row_step..base + row_step + x_end + src_size];
        let out = &mut dst[base..base + x_end];
        let mut x = 0usize;
        while x + 4 <= x_end {
            let mut c0 = _mm_crc32_u32(0xffff_ffff, top[x]);
            let mut c1 = _mm_crc32_u32(0xffff_ffff, top[x + 1]);
            let mut c2 = _mm_crc32_u32(0xffff_ffff, top[x + 2]);
            let mut c3 = _mm_crc32_u32(0xffff_ffff, top[x + 3]);

            c0 = _mm_crc32_u32(c0, top[x + src_size]);
            c1 = _mm_crc32_u32(c1, top[x + 1 + src_size]);
            c2 = _mm_crc32_u32(c2, top[x + 2 + src_size]);
            c3 = _mm_crc32_u32(c3, top[x + 3 + src_size]);

            c0 = _mm_crc32_u32(c0, bot[x]);
            c1 = _mm_crc32_u32(c1, bot[x + 1]);
            c2 = _mm_crc32_u32(c2, bot[x + 2]);
            c3 = _mm_crc32_u32(c3, bot[x + 3]);

            c0 = _mm_crc32_u32(c0, bot[x + src_size]);
            c1 = _mm_crc32_u32(c1, bot[x + 1 + src_size]);
            c2 = _mm_crc32_u32(c2, bot[x + 2 + src_size]);
            c3 = _mm_crc32_u32(c3, bot[x + 3 + src_size]);

            out[x] = c0 ^ 0xffff_ffff;
            out[x + 1] = c1 ^ 0xffff_ffff;
            out[x + 2] = c2 ^ 0xffff_ffff;
            out[x + 3] = c3 ^ 0xffff_ffff;
            x += 4;
        }
        while x < x_end {
            let c = _mm_crc32_u32(0xffff_ffff, top[x]);
            let c = _mm_crc32_u32(c, top[x + src_size]);
            let c = _mm_crc32_u32(c, bot[x]);
            let c = _mm_crc32_u32(c, bot[x + src_size]);
            out[x] = c ^ 0xffff_ffff;
            x += 1;
        }
    }
}

/// Scalar core of [`generate_block_hash_value`]. `x_end`/`y_end`/`src_size`
/// are the already-bounds-checked loop geometry.
fn generate_block_hash_value_scalar(
    _token: ScalarToken,
    x_end: usize,
    y_end: usize,
    w: usize,
    src_size: usize,
    src: &[u32],
    dst: &mut [u32],
) {
    for y in 0..y_end {
        for x in 0..x_end {
            let pos = y * w + x;
            let p = [
                src[pos],
                src[pos + src_size],
                src[pos + src_size * w],
                src[pos + src_size * w + src_size],
            ];
            let mut bytes = [0u8; 16];
            for (i, v) in p.iter().enumerate() {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            dst[pos] = crc32c(&bytes);
        }
    }
}

/// Hardware CRC arm of [`generate_block_hash_value`] (`crc` extension,
/// bundled in `NeonCrcToken`). `__crc32cw` consumes one u32 as four
/// little-endian bytes — the same byte stream the scalar core serializes —
/// so four chained calls reproduce the 16-byte table walk exactly. The
/// complement convention is identical (`0xffff_ffff` in, XOR-out), and the
/// running value is a plain u32: result is bit-identical to `crc32c`.
#[cfg(target_arch = "aarch64")]
#[arcane]
fn generate_block_hash_value_neon_crc(
    _token: NeonCrcToken,
    x_end: usize,
    y_end: usize,
    w: usize,
    src_size: usize,
    src: &[u32],
    dst: &mut [u32],
) {
    for y in 0..y_end {
        for x in 0..x_end {
            let pos = y * w + x;
            let c = __crc32cw(0xffff_ffff, src[pos]);
            let c = __crc32cw(c, src[pos + src_size]);
            let c = __crc32cw(c, src[pos + src_size * w]);
            let c = __crc32cw(c, src[pos + src_size * w + src_size]);
            dst[pos] = c ^ 0xffff_ffff;
        }
    }
}

// =============================================================================
// The hash table (hash_motion.h:27-35, hash_motion.c:101-151)
// =============================================================================

/// C `BlockHash` (hash_motion.h:27-31): one bucket entry — the ABSOLUTE
/// picture-pixel origin of a hashed block plus its full 32-bit CRC
/// (`hash_value2`; the bucket key `hash_value1` is implicit in which
/// bucket the entry lives in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockHash {
    pub x: i16,
    pub y: i16,
    pub hash_value2: u32,
}

/// C `HashTable` (hash_motion.h:33-35): `1 << 19` buckets, each an
/// append-only vector. Append order is load-bearing (first-inserted wins
/// DV cost ties — module doc).
pub struct HashTable {
    buckets: Vec<Vec<BlockHash>>,
}

impl HashTable {
    /// C `svt_aom_rtime_alloc_svt_av1_hash_table_create`
    /// (hash_motion.c:101-113) — fresh empty table. (C's idempotent
    /// "clear if exists" arm maps to just constructing a new value.)
    pub fn new() -> Self {
        Self {
            buckets: vec![Vec::new(); HASH_TABLE_BUCKETS],
        }
    }

    /// C `svt_av1_hash_table_count` (hash_motion.c:140-146).
    #[inline]
    pub fn count(&self, hash_value1: u32) -> usize {
        self.buckets[hash_value1 as usize].len()
    }

    /// The bucket for `hash_value1`, in insertion order — C's
    /// `svt_av1_hash_get_first_iterator` + `svt_aom_iterator_increment`
    /// walk (hash_motion.c:148-151, av1me.c:1080-1086).
    #[inline]
    pub fn bucket(&self, hash_value1: u32) -> &[BlockHash] {
        &self.buckets[hash_value1 as usize]
    }

    /// C `hash_table_add_to_table` (hash_motion.c:115-138): append the
    /// entry unless the bucket already holds `max_cand_per_bucket`
    /// entries — later entries are silently DROPPED, never replace
    /// earlier ones.
    #[inline]
    fn add(&mut self, hash_value1: u32, entry: BlockHash, max_cand_per_bucket: u16) {
        let bucket = &mut self.buckets[hash_value1 as usize];
        if bucket.len() < usize::from(max_cand_per_bucket) {
            bucket.push(entry);
        }
    }
}

impl Default for HashTable {
    fn default() -> Self {
        Self::new()
    }
}

/// C `svt_aom_rtime_alloc_svt_av1_add_to_hash_map_by_row_with_precal_data`
/// (hash_motion.c:218-307): add every `block_size`-sized block position of
/// the frame to the table, in the hierarchical coarse-to-fine order that
/// maximizes spatial dispersion of the first entries per bucket.
///
/// Order semantics (the load-bearing part):
/// - per pass, positions are walked COLUMN BY COLUMN (`x` outer, `y`
///   inner — hash_motion.c:262-263), stepping by `step`;
/// - passes run the offset state machine `(0,0) → (s/2,0) → (0,s/2) →
///   (s/2,s/2) → halve step, restart at (s/2,0)` — the `(0,0)` offset
///   combination is visited ONLY in the very first pass
///   (hash_motion.c:285-303);
/// - loop runs `while step > 1` (the finest stride used is 2).
pub fn add_to_hash_map_by_row_with_precal_data(
    table: &mut HashTable,
    pic_hash: &[u32],
    pic_width: usize,
    pic_height: usize,
    block_size: usize,
    max_cand_per_bucket: u16,
) {
    // Signed in C (hash_motion.c:222-223): a picture smaller than the hash
    // block gives a negative `x_end`/`y_end`, and every loop below is
    // `x_pos < x_end`, so C simply adds nothing to the table. The `usize`
    // subtraction wraps instead — the same class of bug as
    // `generate_block_hash_value` above, and reached by the same 32x32
    // preset-0 screen cell (panic: "len is 1024 but the index is 2048").
    let (Some(x_end), Some(y_end)) = (
        (pic_width + 1).checked_sub(block_size),
        (pic_height + 1).checked_sub(block_size),
    ) else {
        return;
    };

    let add_value = hash_block_size_to_index(block_size as i32)
        .expect("hash block size must be one of 4/8/16/32/64/128")
        << CRC_BITS;
    let crc_mask: u32 = (1 << CRC_BITS) - 1;

    let mut step = block_size;
    let mut x_offset = 0usize;
    let mut y_offset = 0usize;

    while step > 1 {
        let mut x_pos = x_offset;
        while x_pos < x_end {
            let mut y_pos = y_offset;
            while y_pos < y_end {
                let pos = y_pos * pic_width + x_pos;
                let hash_value1 = (pic_hash[pos] & crc_mask) + add_value;
                table.add(
                    hash_value1,
                    BlockHash {
                        x: x_pos as i16,
                        y: y_pos as i16,
                        hash_value2: pic_hash[pos],
                    },
                    max_cand_per_bucket,
                );
                y_pos += step;
            }
            x_pos += step;
        }

        // The offset/step state machine (hash_motion.c:285-303).
        if x_offset == 0 && y_offset == 0 {
            // State 0 -> State 1 (only ever runs when step == block_size).
            x_offset = step / 2;
        } else if x_offset == step / 2 && y_offset == 0 {
            // State 1 -> State 2.
            x_offset = 0;
            y_offset = step / 2;
        } else if x_offset == 0 && y_offset == step / 2 {
            // State 2 -> State 3.
            x_offset = step / 2;
        } else {
            debug_assert!(x_offset == step / 2 && y_offset == step / 2);
            // State 3 -> State 1 at the next-finer step.
            step /= 2;
            x_offset = step / 2;
            y_offset = 0;
        }
    }
}

// =============================================================================
// Per-block hash query (hash.h:30, hash_motion.c:309-385)
// =============================================================================

/// C `AOM_BUFFER_SIZE_FOR_BLOCK_HASH` (hash.h:30).
pub const AOM_BUFFER_SIZE_FOR_BLOCK_HASH: usize = 4096;

/// The ping-pong scratch of C's `IntraBcContext::hash_value_buffer[2]`
/// (coding_unit.h:139-141, malloc'd per `intra_bc_search` invocation at
/// mode_decision.c:3014-3016). Reusable across queries.
pub struct BlockHashBuffers {
    bufs: [Vec<u32>; 2],
}

impl BlockHashBuffers {
    pub fn new() -> Self {
        Self {
            bufs: [
                vec![0u32; AOM_BUFFER_SIZE_FOR_BLOCK_HASH],
                vec![0u32; AOM_BUFFER_SIZE_FOR_BLOCK_HASH],
            ],
        }
    }
}

impl Default for BlockHashBuffers {
    fn default() -> Self {
        Self::new()
    }
}

/// C `svt_av1_get_block_hash_value` (hash_motion.c:309-385), bd8 arm (the
/// one call site passes `use_highbitdepth = 0` hardcoded, av1me.c:1071):
/// computes the probed block's own `(hash_value1, hash_value2)` by
/// building the in-block 2×2 base grid then reducing it through the
/// ping-pong pyramid. `src` is the block's top-left pixel (C's
/// `x->plane[0].src.buf`), `block_size` its (square) pixel dimension.
pub fn get_block_hash_value(
    src: &[u8],
    stride: usize,
    block_size: usize,
    bufs: &mut BlockHashBuffers,
) -> (u32, u32) {
    let add_value = hash_block_size_to_index(block_size as i32)
        .expect("hash block size must be one of 4/8/16/32/64/128")
        << CRC_BITS;
    let crc_mask: u32 = (1 << CRC_BITS) - 1;

    // 2x2 subblock hash values of the current block (hash_motion.c:315-347).
    let mut sub_block_in_width = block_size >> 1;
    let mut y_pos = 0usize;
    while y_pos < block_size {
        let mut x_pos = 0usize;
        while x_pos < block_size {
            let pos = (y_pos >> 1) * sub_block_in_width + (x_pos >> 1);
            let p = &src[y_pos * stride + x_pos..];
            debug_assert!(pos < AOM_BUFFER_SIZE_FOR_BLOCK_HASH);
            bufs.bufs[0][pos] = identity_hash_value(p[0], p[1], p[stride], p[stride + 1]);
            x_pos += 2;
        }
        y_pos += 2;
    }

    // Pyramid reduction with ping-pong buffers (hash_motion.c:349-381).
    let mut src_sub_block_in_width = sub_block_in_width;
    sub_block_in_width >>= 1;

    let mut src_idx = 0usize;
    let mut dst_idx = 1 - src_idx;

    let mut sub_width = 4usize;
    while sub_width <= block_size {
        dst_idx = 1 - src_idx;

        let mut dst_pos = 0usize;
        for y in 0..sub_block_in_width {
            for x in 0..sub_block_in_width {
                let src_pos = (y << 1) * src_sub_block_in_width + (x << 1);
                debug_assert!(
                    src_pos + src_sub_block_in_width + 1 < AOM_BUFFER_SIZE_FOR_BLOCK_HASH
                );
                let to_hash = [
                    bufs.bufs[src_idx][src_pos],
                    bufs.bufs[src_idx][src_pos + 1],
                    bufs.bufs[src_idx][src_pos + src_sub_block_in_width],
                    bufs.bufs[src_idx][src_pos + src_sub_block_in_width + 1],
                ];
                let mut bytes = [0u8; 16];
                for (i, v) in to_hash.iter().enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
                bufs.bufs[dst_idx][dst_pos] = crc32c(&bytes);
                dst_pos += 1;
            }
        }

        src_sub_block_in_width = sub_block_in_width;
        sub_block_in_width >>= 1;

        sub_width *= 2;
        src_idx = 1 - src_idx;
    }

    let crc = bufs.bufs[dst_idx][0];
    ((crc & crc_mask) + add_value, crc)
}

// =============================================================================
// Frame-level build driver (md_config_process.c:585-617)
// =============================================================================

/// C `generate_ibc_data` (md_config_process.c:585-617, static; gated at
/// the :946-951 call site on `allow_intrabc && max_block_size_hash != 0`):
/// build the frame hash table over the ALIGNED picture dims. The size-4
/// hash array is always generated (pyramid source for size 8) but only
/// ADDED to the table when 4×4 blocks are allowed.
pub fn generate_ibc_data(
    pic: &[u8],
    stride: usize,
    aligned_width: usize,
    aligned_height: usize,
    max_block_size_hash: u8,
    max_cand_per_bucket: u16,
    pic_disallow_4x4: bool,
) -> HashTable {
    let mut table = HashTable::new();
    let mut block_hash_values = [
        vec![0u32; aligned_width * aligned_height],
        vec![0u32; aligned_width * aligned_height],
    ];

    generate_block_2x2_hash_value(
        pic,
        stride,
        aligned_width,
        aligned_height,
        &mut block_hash_values[0],
    );

    let mut src_idx = 0usize;
    let mut size = 4usize;
    while size <= usize::from(max_block_size_hash) {
        let dst_idx = 1 - src_idx;
        // Split-borrow the ping-pong pair.
        let (a, b) = block_hash_values.split_at_mut(1);
        let (src_buf, dst_buf) = if src_idx == 0 {
            (&a[0], &mut b[0])
        } else {
            (&b[0], &mut a[0])
        };
        generate_block_hash_value(aligned_width, aligned_height, size, src_buf, dst_buf);
        if size != 4 || !pic_disallow_4x4 {
            let dst_ref = if dst_idx == 0 {
                &block_hash_values[0]
            } else {
                &block_hash_values[1]
            };
            add_to_hash_map_by_row_with_precal_data(
                &mut table,
                dst_ref,
                aligned_width,
                aligned_height,
                size,
                max_cand_per_bucket,
            );
        }
        src_idx = dst_idx;
        size <<= 1;
    }

    table
}

#[cfg(test)]
mod tests;
