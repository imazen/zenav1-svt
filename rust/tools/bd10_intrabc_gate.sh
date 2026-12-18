#!/usr/bin/env bash
# bd10 FAST-PATH INTRABC reconstruction gate.
#
# WHAT IT ASSERTS. On the explicit Zen `aom-screen-tools-v1` arm, a fast
# (preset 9) 10-bit 4:2:0 screen encode must commit REAL IntraBC blocks — not
# merely set the frame-header bit — including residual-bearing copies. For
# every lossy cell the level-only native post-pass must run, aomdec and dav1d
# must agree exactly, and the encoder's final u16 reconstruction must equal
# that decoded output. The QP0 control must recover the generated native
# 10-bit source exactly. The lossy cells are anti-regression witnesses: before
# the post-pass IntraBC arm they did not encode at all, because the selected
# copy blocks suppressed the 10-bit re-encode and the encoder typed-refused
# unconsumed native input. Two superres composition cells must also decode
# exactly: with screen tools on, the scaled frame must retain palette blocks
# while committing no IntraBC leaf; with them off, the control must still
# decode.
#
# This is decoder/reconstruction evidence for a Zen extension, never a claim
# of same-preset C byte parity. `screencopy` is generated inside identity_run,
# so the gate has no corpus dependency and cannot silently become vacuous.
#
# Usage: tools/bd10_intrabc_gate.sh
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
    echo "bd10 intrabc gate: aomdec not found (set AOMDEC=/path/to/aomdec)" >&2
    exit 2
}
dav1d="${DAV1D:-dav1d}"
command -v "$dav1d" >/dev/null 2>&1 || {
    echo "bd10 intrabc gate: dav1d not found (set DAV1D=/path/to/dav1d)" >&2
    exit 2
}
identity="${IDENTITY_RUN:-$HERE/identity_run}"
[ -x "$identity" ] || { echo "bd10 intrabc gate: identity runner not executable: $identity" >&2; exit 2; }

OUT="${TMPDIR:-/tmp}/bd10intrabc.$$"
mkdir -p "$OUT"
trap 'rm -rf "$OUT"' EXIT

pass=0
fail=0
failed=()

# name width height qp tile_cols_log2 tile_rows_log2
CELLS=(
    "aligned-q35 512 128 35 0 0"
    "odd-q35 513 129 35 0 0"
    "xy-tiles-q35 1025 513 35 1 1"
    "aligned-q0 512 128 0 0 0"
)

for cell in "${CELLS[@]}"; do
    # shellcheck disable=SC2086
    set -- $cell
    name=$1 w=$2 h=$3 qp=$4 tc=$5 tr=$6
    d="$OUT/$name"
    mkdir -p "$d"
    envcmd=(
        env
        SVT_ORACLE=mainline-4.3.1
        SVTAV1_BD=10
        SVTAV1_HBD_SRC=1
        SVTAV1_SCREEN_TOOLS=1
        SVTAV1_SCM=3
        SVTAV1_BD10_POSTPASS=1
        SVTAV1_TUNE=1
        SVT_FORK_HBD_MDS=-1
        SVTAV1_PACKTREE="$d/pack.tree"
        SVTAV1_FINAL_RECON="$d/encoder.yuv"
        SVTAV1_TILE_COLS_LOG2="$tc"
        SVTAV1_TILE_ROWS_LOG2="$tr"
    )
    if ! "${envcmd[@]}" "$identity" screencopy "$w" "$h" "$qp" 9 "$d/rs" \
            >"$d/encoder.out" 2>"$d/encoder.log"; then
        fail=$((fail + 1)); failed+=("$name[encode-rc]"); continue
    fi
    selected=$(awk '/ ibc=1([[:space:]]|$)/ && !seen[$0]++ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    residual=$(awk '/ ibc=1([[:space:]]|$)/ && ($0 ~ /yeob=[1-9][0-9]*/ || $0 ~ /ueob=[1-9][0-9]*/ || $0 ~ /veob=[1-9][0-9]*/) && !seen[$0]++ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    if [ "${selected:-0}" -eq 0 ]; then
        fail=$((fail + 1)); failed+=("$name[no-selected-intrabc]"); continue
    fi
    if [ "${residual:-0}" -eq 0 ]; then
        fail=$((fail + 1)); failed+=("$name[no-residual-bearing-intrabc]"); continue
    fi
    if [ "$qp" -ne 0 ] && ! grep -q 'BD10_POSTPASS runs=true' "$d/encoder.log"; then
        fail=$((fail + 1)); failed+=("$name[postpass-not-running]"); continue
    fi
    expected=$((2 * (w * h + 2 * ((w + 1) / 2) * ((h + 1) / 2))))
    if ! "$aomdec" --rawvideo --output-bit-depth=10 -o "$d/aom.yuv" "$d/rs.obu" \
            >"$d/aom.log" 2>&1; then
        fail=$((fail + 1)); failed+=("$name[aomdec-rc]"); continue
    fi
    if ! "$dav1d" -i "$d/rs.obu" -o "$d/dav.yuv" >"$d/dav.log" 2>&1; then
        fail=$((fail + 1)); failed+=("$name[dav1d-rc]"); continue
    fi
    if [ "$(stat -c %s "$d/aom.yuv")" -ne "$expected" ]; then
        fail=$((fail + 1)); failed+=("$name[decoder-geometry]"); continue
    fi
    if ! cmp -s "$d/aom.yuv" "$d/dav.yuv"; then
        fail=$((fail + 1)); failed+=("$name[decoder-disagree]"); continue
    fi
    if ! cmp -s "$d/aom.yuv" "$d/encoder.yuv"; then
        fail=$((fail + 1)); failed+=("$name[recon-mismatch]"); continue
    fi
    if ! python3 - "$d/rs.yuv" <<'PY'
import sys
buf = open(sys.argv[1], 'rb').read()
# Packed u16 LE: any nonzero low two bits proves the fixture is a native
# 10-bit source rather than an 8-bit value shifted up.
sys.exit(0 if any(buf[i] & 3 for i in range(0, min(len(buf), 8192), 2)) else 1)
PY
    then
        fail=$((fail + 1)); failed+=("$name[no-native-low-bits]"); continue
    fi
    if [ "$qp" -eq 0 ] && ! cmp -s "$d/aom.yuv" "$d/rs.yuv"; then
        fail=$((fail + 1)); failed+=("$name[qp0-not-source-exact]"); continue
    fi
    pass=$((pass + 1))
    printf 'pass %s selected=%s residual=%s\n' "$name" "$selected" "$residual"
done

# Superres composition control. AV1 omits the IntraBC flag on a scaled
# frame, so the IBC level must be suppressed before search/syntax/filter
# selection while palette and the scaling remain live. The tools-on cell is
# anti-vacuous in both directions: the committed tree must still carry palette
# blocks (`pal=[1-9]`) and must carry no IntraBC leaf. The tools-off cell is
# the regression control that already decoded before the composition fix.
run_superres_composition_cell() {
    local name=$1 tools=$2
    local w=512 h=56 qp=35
    local d="$OUT/$name"
    mkdir -p "$d"
    local envcmd=(
        env
        SVT_ORACLE=mainline-4.3.1
        SVTAV1_BD=10
        SVTAV1_HBD_SRC=1
        SVTAV1_SCREEN_TOOLS="$tools"
        SVTAV1_SCM=3
        SVTAV1_BD10_POSTPASS=1
        SVTAV1_TUNE=1
        SVT_FORK_HBD_MDS=-1
        SVTAV1_SUPERRES=12
        SVTAV1_PACKTREE="$d/pack.tree"
        SVTAV1_FINAL_RECON="$d/encoder.yuv"
    )
    if ! "${envcmd[@]}" "$identity" screencopy "$w" "$h" "$qp" 9 "$d/rs"             >"$d/encoder.out" 2>"$d/encoder.log"; then
        fail=$((fail + 1)); failed+=("$name[encode-rc]"); return
    fi
    local ibc palette
    ibc=$(awk '/ ibc=1([[:space:]]|$)/ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    palette=$(awk '/ pal=[1-9][0-9]*/ {n++} END{print n+0}' "$d/pack.tree" 2>/dev/null)
    if [ "$tools" -eq 1 ]; then
        if [ "${ibc:-1}" -ne 0 ]; then
            fail=$((fail + 1)); failed+=("$name[scaled-intrabc-not-suppressed]"); return
        fi
        if [ "${palette:-0}" -eq 0 ]; then
            fail=$((fail + 1)); failed+=("$name[palette-not-retained]"); return
        fi
        if ! grep -q 'BD10_POSTPASS runs=true' "$d/encoder.log"; then
            fail=$((fail + 1)); failed+=("$name[postpass-not-running]"); return
        fi
    fi
    local expected=$((2 * (w * h + 2 * ((w + 1) / 2) * ((h + 1) / 2))))
    if ! "$aomdec" --rawvideo --output-bit-depth=10 -o "$d/aom.yuv" "$d/rs.obu"             >"$d/aom.log" 2>&1; then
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
        fail=$((fail + 1)); failed+=("$name[recon-mismatch]"); return
    fi
    pass=$((pass + 1))
    printf 'pass %s superres=12 tools=%s palette=%s ibc=%s
'         "$name" "$tools" "${palette:--}" "${ibc:--}"
}

run_superres_composition_cell superres-tools-on 1
run_superres_composition_cell superres-tools-off 0

total=$((pass + fail))
echo "bd10 fast IntraBC reconstruction + superres composition: $pass / $total exact witness cells"
[ "$fail" -gt 0 ] && printf 'FAILED: %s\n' "${failed[@]}"
[ "$fail" -eq 0 ]
