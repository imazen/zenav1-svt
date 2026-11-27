#!/usr/bin/env bash
# Ratchet tune-6 lossy CDEF decoder gate.
#
# Tune Film Grain clears the sequence-level CDEF tool (Ratchet enc_handle.c
# tune override). The frame header must then contain ZERO cdef_params() bits;
# if even zero-valued CDEF fields are written, a conforming decoder's frame-
# header bit walk desynchronises before the tile payload. This gate encodes a
# LOSSY tune-6 still, then checks that both independent decoders reproduce the
# encoder's final reconstruction byte-for-byte.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"

AOMDEC="${AOMDEC:-aomdec}"
DAV1D="${DAV1D:-dav1d}"
for bin in "$AOMDEC" "$DAV1D"; do
    command -v "$bin" >/dev/null 2>&1 || { echo "ratchet_film_grain_decode_gate: missing decoder $bin" >&2; exit 2; }
done

work="${TMPDIR:-$HOME/tmp}/ratchet_film_grain_decode.$$"
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT

TARGET_DIR="${CARGO_TARGET_DIR:-$RS_ROOT/target}"
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release -p zenav1-svt --example identity_run >/dev/null
ID_BIN="$TARGET_DIR/release/examples/identity_run"
[[ -x "$ID_BIN" ]] || { echo "ratchet_film_grain_decode_gate: missing built binary $ID_BIN" >&2; exit 1; }

fail=0
run_cell() {
    local label=$1 bd=$2 preset=$3 hbd_src=$4
    local d="$work/$label"
    mkdir -p "$d"
    local -a env_args=(SVT_ORACLE=ratchet SVT_TRACE_OUT=/dev/null SVTAV1_BD="$bd" SVT_FORK_TUNE=6 SVTAV1_FINAL_RECON="$d/recon")
    if [[ "$hbd_src" -eq 1 ]]; then
        env_args+=(SVTAV1_HBD_SRC=1)
    fi
    if ! env "${env_args[@]}" "$ID_BIN" gradient 64 64 35 "$preset" "$d/rs" >"$d/encode.log" 2>&1; then
        echo "  ENCODE_FAIL $label"
        fail=$((fail + 1))
        return
    fi
    if ! "$AOMDEC" --i420 --rawvideo --output-bit-depth="$bd" -o "$d/aom.yuv" "$d/rs.obu" >"$d/aom.log" 2>&1; then
        echo "  AOM_DECODE_FAIL $label"
        fail=$((fail + 1))
        return
    fi
    if ! "$DAV1D" -i "$d/rs.obu" -o "$d/dav.yuv" >"$d/dav.log" 2>&1; then
        echo "  DAV1D_DECODE_FAIL $label"
        fail=$((fail + 1))
        return
    fi
    if ! cmp -s "$d/aom.yuv" "$d/recon"; then
        echo "  AOM_RECON_MISMATCH $label"
        fail=$((fail + 1))
        return
    fi
    if ! cmp -s "$d/dav.yuv" "$d/recon"; then
        echo "  DAV1D_RECON_MISMATCH $label"
        fail=$((fail + 1))
        return
    fi
    echo "  PASS $label ($(wc -c <"$d/rs.obu")B)"
}

echo "== ratchet tune-6 lossy CDEF decode gate (qp=35) =="
run_cell grad_64_b8_p4_t6 8 4 0
run_cell grad_64_b10_p4_t6 10 4 1
if [[ "$fail" -eq 0 ]]; then
    echo "ratchet_film_grain_decode_gate: PASS"
    exit 0
fi
echo "ratchet_film_grain_decode_gate: FAIL ($fail)"
exit 1
