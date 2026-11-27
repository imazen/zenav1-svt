#!/usr/bin/env bash
# Ratchet QP=0 coded-lossless still parity & decoder gate (gap S3, C commit 47b7f021c).
#
# Usage:
#   tools/ratchet_lossless_still_gate.sh                # strict gate (exit 1 on any refusal/mismatch)
#   tools/ratchet_lossless_still_gate.sh --scoreboard   # report counts & exit 0 (pre-landing baseline)
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"
. "$HERE/lib_corpus.sh"

SCOREBOARD=0
[[ "${1:-}" == "--scoreboard" ]] && SCOREBOARD=1

AOMDEC="${AOMDEC:-aomdec}"
DAV1D="${DAV1D:-dav1d}"
PHOTO_DIR=$(corpus_dir codec-corpus/CID22/CID22-512/training) || true
PHOTO="$PHOTO_DIR/1001682.png"
[[ -f "$PHOTO" ]] || { echo "ratchet_lossless_still_gate: missing $PHOTO" >&2; exit 2; }

work="${TMPDIR:-$HOME/tmp}/ratchet_lossless.$$"
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT

export SVT_ORACLE=ratchet
export SVT_TRACE_OUT=/dev/null

# Ensure fresh binaries once before loop.
"$HERE/capture_c_trace/build.sh" >/dev/null
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release -p zenav1-svt --example identity_run >/dev/null
ID_BIN="$RS_ROOT/target/release/examples/identity_run"
C_BIN=$(cat "$HERE/capture_c_trace/.selected.ratchet")

pass=0; refused=0; differs=0; decfail=0; total=0

run_cell() {
    local label=$1 content=$2 w=$3 h=$4 bd=$5 preset=$6 tune=$7 hbd_src=$8
    local d="$work/$label"
    mkdir -p "$d"
    total=$((total + 1))

    local -a env_args=("SVT_ORACLE=ratchet" "SVT_TRACE_OUT=/dev/null" "SVTAV1_BD=$bd" "SVT_FORK_TUNE=$tune")
    if [[ "$hbd_src" -eq 1 ]]; then
        env_args+=("SVTAV1_HBD_SRC=1")
    fi

    local rc=0
    env "${env_args[@]}" "$ID_BIN" "$content" "$w" "$h" 0 "$preset" "$d/rs" >"$d/rs.log" 2>&1 || rc=$?
    if [[ "$rc" -eq 3 ]]; then
        printf '  REFUSED  %-32s\n' "$label"
        refused=$((refused + 1))
        return
    elif [[ "$rc" -ne 0 ]]; then
        printf '  ERROR    %-32s (identity_run rc=%d)\n' "$label" "$rc"
        differs=$((differs + 1))
        return
    fi

    env "${env_args[@]}" "$C_BIN" "$w" "$h" 0 "$preset" "$d/rs.yuv" "$d/c.obu" "$bd" >"$d/c.log" 2>&1 || {
        printf '  C_ERROR  %-32s\n' "$label"
        differs=$((differs + 1))
        return
    }

    if ! cmp -s "$d/rs.obu" "$d/c.obu"; then
        printf '  DIFFERS  %-32s (%dB vs C %dB)\n' "$label" "$(wc -c <"$d/rs.obu")" "$(wc -c <"$d/c.obu")"
        differs=$((differs + 1))
        return
    fi

    if ! "$AOMDEC" --i420 --rawvideo --output-bit-depth="$bd" -o "$d/aom.yuv" "$d/rs.obu" >"$d/aom.log" 2>&1 || ! cmp -s "$d/aom.yuv" "$d/rs.yuv"; then
        printf '  AOM_MISMATCH %-28s\n' "$label"
        decfail=$((decfail + 1))
        return
    fi
    if ! "$DAV1D" -i "$d/rs.obu" -o "$d/dav.yuv" >"$d/dav.log" 2>&1 || ! cmp -s "$d/dav.yuv" "$d/rs.yuv"; then
        printf '  DAV_MISMATCH %-28s\n' "$label"
        decfail=$((decfail + 1))
        return
    fi

    printf '  PASS     %-32s (%dB)\n' "$label" "$(wc -c <"$d/rs.obu")"
    pass=$((pass + 1))
}

echo "== ratchet lossless still gate (qp=0 across tunes, depths, presets) =="
for bd in 8 10; do
    hbd_src=0
    [[ "$bd" -eq 10 ]] && hbd_src=1
    for preset in 2 6 13; do
        for tune in 0 1 2 3 4 6; do
            run_cell "grad_64_b${bd}_p${preset}_t${tune}" "gradient" 64 64 "$bd" "$preset" "$tune" "$hbd_src"
        done
    done
    run_cell "partial_70x66_b${bd}_p4_t3" "gradient" 70 66 "$bd" 4 3 "$hbd_src"
    run_cell "photo_64_b${bd}_p6_t3" "crop:$PHOTO" 64 64 "$bd" 6 3 "$hbd_src"
done

echo "ratchet_lossless_still_gate: $pass/$total PASS | refused=$refused differs=$differs dec_mismatch=$decfail"
if [[ "$SCOREBOARD" -eq 1 ]]; then
    exit 0
fi
[[ "$pass" -eq "$total" ]]
