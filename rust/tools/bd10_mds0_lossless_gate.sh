#!/usr/bin/env bash
# bd10 forced-MDS0 coded-lossless reconstruction gate.
#
# WHAT IT ASSERTS. With `SVT_FORK_HBD_MDS=0`, mode decision reads the
# MSB-truncated 8-bit planes but the encode pass still codes the committed
# native 10-bit residuals. Every QP0 cell below must decode byte-exactly to
# its generated native-10-bit source in BOTH libaom and dav1d, and the
# encoder's final reconstruction must agree. The matrix is deliberately
# anti-vacuous: one arm selects IntraBC, one selects palette, one selects
# both, one disables IntraBC, and the native (`hbd_mds=-1`) control proves
# the pre-existing full-native lossless path still encodes exactly without
# the level post-pass. Odd dimensions cover the partial-SB edge walk.
#
# This is decoder/source evidence, not byte parity with C. `screencopy` and
# `screen` are generated inside identity_run, so the gate has no corpus
# dependency and cannot silently become vacuous.
#
# Usage: tools/bd10_mds0_lossless_gate.sh
# Env: AOMDEC=/path/to/aomdec DAV1D=/path/to/dav1d IDENTITY_RUN=/path/to/binary
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"

aomdec="${AOMDEC:-}"
if [ -z "$aomdec" ]; then
    for c in aomdec /root/aomdec-debug/aomdec "$HOME/work/zen/zenav1-aom/upstream/build/aomdec"; do
        if command -v "$c" >/dev/null 2>&1; then aomdec=$c; break; fi
    done
fi
command -v "$aomdec" >/dev/null 2>&1 || {
    echo "bd10 mds0 lossless gate: aomdec not found (set AOMDEC=/path/to/aomdec)" >&2
    exit 2
}
dav1d="${DAV1D:-dav1d}"
command -v "$dav1d" >/dev/null 2>&1 || {
    echo "bd10 mds0 lossless gate: dav1d not found (set DAV1D=/path/to/dav1d)" >&2
    exit 2
}
identity="${IDENTITY_RUN:-$HERE/identity_run}"
[ -x "$identity" ] || { echo "bd10 mds0 lossless gate: identity runner not executable: $identity" >&2; exit 2; }

OUT="${TMPDIR:-/tmp}/bd10mds0lossless.$$"
mkdir -p "$OUT"
trap 'rm -rf "$OUT"' EXIT

pass=0
fail=0
failed=()

# name content w h preset hbd_mds screen_tools sc_tools require_ibc require_pal postpass
run_cell() {
    local name=$1 content=$2 w=$3 h=$4 preset=$5 hbd=$6 tools=$7 sctools=$8
    local need_ibc=$9 need_pal=${10} expect_postpass=${11}
    local d="$OUT/$name"
    mkdir -p "$d"
    local envcmd=(
        env
        SVT_ORACLE=mainline-4.3.1
        SVTAV1_BD=10
        SVTAV1_HBD_SRC=1
        SVT_FORK_HBD_MDS="$hbd"
        SVTAV1_BD10_POSTPASS=1
        SVTAV1_PACKTREE="$d/pack.tree"
        SVTAV1_FINAL_RECON="$d/encoder.yuv"
    )
    if [ "$tools" != off ]; then
        envcmd+=(SVTAV1_SCREEN_TOOLS=1 SVTAV1_SCM=3 SVTAV1_TUNE=1)
    fi
    if [ "$sctools" != none ]; then
        envcmd+=(SVTAV1_SC_TOOLS="$sctools")
    fi
    if ! "${envcmd[@]}" "$identity" "$content" "$w" "$h" 0 "$preset" "$d/rs" \
            >"$d/encoder.out" 2>"$d/encoder.log"; then
        fail=$((fail + 1)); failed+=("$name[encode-rc]"); return
    fi
    local ibc residual palette postline
    ibc=$(awk '/ ibc=1([[:space:]]|$)/ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    residual=$(awk '/ ibc=1([[:space:]]|$)/ && ($0 ~ /yeob=[1-9][0-9]*/ || $0 ~ /ueob=[1-9][0-9]*/ || $0 ~ /veob=[1-9][0-9]*/) {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    palette=$(awk '/ pal=[1-9][0-9]*/ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    if [ "$need_ibc" = yes ] && [ "${ibc:-0}" -eq 0 ]; then
        fail=$((fail + 1)); failed+=("$name[no-selected-intrabc]"); return
    fi
    if [ "$need_ibc" = yes ] && [ "${residual:-0}" -eq 0 ]; then
        fail=$((fail + 1)); failed+=("$name[no-residual-bearing-intrabc]"); return
    fi
    if [ "$need_ibc" = no ] && [ "${ibc:-1}" -ne 0 ]; then
        fail=$((fail + 1)); failed+=("$name[unexpected-intrabc]"); return
    fi
    if [ "$need_pal" = yes ] && [ "${palette:-0}" -eq 0 ]; then
        fail=$((fail + 1)); failed+=("$name[no-selected-palette]"); return
    fi
    postline=$(sed -n 's/^BD10_POSTPASS runs=\(true\|false\).*/\1/p' "$d/encoder.log" | head -1)
    if [ "$postline" != "$expect_postpass" ]; then
        fail=$((fail + 1)); failed+=("$name[postpass-$postline-not-$expect_postpass]"); return
    fi
    local expected=$((2 * (w * h + 2 * ((w + 1) / 2) * ((h + 1) / 2))))
    if ! "$aomdec" --rawvideo --output-bit-depth=10 -o "$d/aom.yuv" "$d/rs.obu" \
            >"$d/aom.log" 2>&1; then
        fail=$((fail + 1)); failed+=("$name[aomdec-rc]"); return
    fi
    if ! "$dav1d" -i "$d/rs.obu" -o "$d/dav.yuv" >"$d/dav.log" 2>&1; then
        fail=$((fail + 1)); failed+=("$name[dav1d-rc]"); return
    fi
    if [ "$(stat -c %s "$d/aom.yuv")" -ne "$expected" ]; then
        fail=$((fail + 1)); failed+=("$name[decoder-geometry]"); return
    fi
    if ! cmp -s "$d/aom.yuv" "$d/dav.yuv"; then
        fail=$((fail + 1)); failed+=("$name[decoder-disagree]"); return
    fi
    if ! cmp -s "$d/aom.yuv" "$d/encoder.yuv"; then
        fail=$((fail + 1)); failed+=("$name[encoder-recon-mismatch]"); return
    fi
    if ! cmp -s "$d/aom.yuv" "$d/rs.yuv"; then
        fail=$((fail + 1)); failed+=("$name[not-source-exact]"); return
    fi
    if ! python3 - "$d/rs.yuv" <<'PY'
import sys
buf = open(sys.argv[1], 'rb').read()
# Packed u16 LE: any nonzero low two bits proves the fixture is a native
# 10-bit source rather than an 8-bit value shifted up.
sys.exit(0 if any(buf[i] & 3 for i in range(0, min(len(buf), 8192), 2)) else 1)
PY
    then
        fail=$((fail + 1)); failed+=("$name[no-native-low-bits]"); return
    fi
    pass=$((pass + 1))
    printf 'pass %s ibc=%s residual=%s palette=%s postpass=%s\n' \
        "$name" "${ibc:--}" "${residual:--}" "${palette:--}" "$postline"
}

run_cell base-p9-aligned screencopy 512 128 9 0 off none either no true
run_cell base-p9-odd screencopy 513 129 9 0 off none either no true
run_cell ibc-p9-aligned screencopy 512 128 9 0 on none yes no true
run_cell ibc-p9-odd screencopy 513 129 9 0 on none yes no true
run_cell mixed-p8-aligned screencopy 512 128 8 0 on none yes yes true
run_cell noibc-p9-aligned screencopy 512 128 9 0 on noibc no no true
run_cell palette-p5-screen screen 128 128 5 0 off none no yes true
run_cell native-p9-aligned screencopy 512 128 9 -1 on none yes either false

total=$((pass + fail))
echo "bd10 forced-MDS0 coded-lossless: $pass / $total exact witness cells"
[ "$fail" -gt 0 ] && printf 'FAILED: %s\n' "${failed[@]}"
[ "$fail" -eq 0 ]
