#!/usr/bin/env bash
# Ratchet High Profile YUV444 still parity & zenmetrics IQA gate (gap S7, commits 87c311a86 / eb4354d81).
#
# Usage:
#   tools/ratchet_444_still_gate.sh                # strict C byte-parity + decoder gate
#   tools/ratchet_444_still_gate.sh --scoreboard   # report counts & exit 0 (pre-landing baseline)
#   tools/ratchet_444_still_gate.sh --iqa          # also run zenmetrics scalar IQA monotonicity check
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"
. "$HERE/lib_corpus.sh"

SCOREBOARD=0
RUN_IQA=0
for arg in "$@"; do
    case "$arg" in
        --scoreboard) SCOREBOARD=1 ;;
        --iqa) RUN_IQA=1 ;;
        *) echo "usage: $0 [--scoreboard] [--iqa]" >&2; exit 2 ;;
    esac
done

AOMDEC="${AOMDEC:-aomdec}"
DAV1D="${DAV1D:-dav1d}"
ZENMETRICS_BIN="${ZENMETRICS_BIN:-$HOME/tmp/zenmetrics-bin/release/zenmetrics}"
PHOTO_DIR=$(corpus_dir codec-corpus/CID22/CID22-512/training) || true
PHOTO="$PHOTO_DIR/3571065.png"
[[ -f "$PHOTO" ]] || { echo "ratchet_444_still_gate: missing $PHOTO" >&2; exit 2; }

work="${TMPDIR:-$HOME/tmp}/ratchet_444.$$"
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT

export SVT_ORACLE=ratchet
export SVT_CHROMA=444
export SVT_TRACE_OUT=/dev/null

"$HERE/capture_c_trace/build.sh" >/dev/null
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release -p zenav1-svt --example identity_run >/dev/null
ID_BIN="$RS_ROOT/target/release/examples/identity_run"
C_BIN=$(cat "$HERE/capture_c_trace/.selected.ratchet")

pass=0; refused=0; differs=0; decfail=0; total=0

run_cell() {
    local label=$1 content=$2 w=$3 h=$4 bd=$5 qp=$6 preset=$7 tune=$8 vb=${9:-}
    local d="$work/$label"
    mkdir -p "$d"
    total=$((total + 1))

    local -a env_args=("SVT_ORACLE=ratchet" "SVT_CHROMA=444" "SVT_TRACE_OUT=/dev/null" "SVTAV1_BD=$bd" "SVT_FORK_TUNE=$tune")
    if [[ -n "$vb" ]]; then
        env_args+=("SVT_FORK_ENABLE_VARIANCE_BOOST=$vb")
    fi
    local -a rs_extra=("SVTAV1_FINAL_RECON=$d/enc.yuv")
    if [[ "$bd" -eq 10 ]]; then
        rs_extra+=("SVTAV1_HBD_SRC=1")
    fi

    local rc=0
    env "${env_args[@]}" "${rs_extra[@]}" "$ID_BIN" "$content" "$w" "$h" "$qp" "$preset" "$d/rs" >"$d/rs.log" 2>&1 || rc=$?
    if [[ "$rc" -eq 3 ]]; then
        printf '  REFUSED  %-32s\n' "$label"
        refused=$((refused + 1))
        return
    elif [[ "$rc" -ne 0 ]]; then
        printf '  ERROR    %-32s (identity_run rc=%d)\n' "$label" "$rc"
        differs=$((differs + 1))
        return
    fi

    env "${env_args[@]}" "$C_BIN" "$w" "$h" "$qp" "$preset" "$d/rs.yuv" "$d/c.obu" "$bd" >"$d/c.log" 2>&1 || {
        printf '  C_ERROR  %-32s\n' "$label"
        differs=$((differs + 1))
        return
    }

    if ! cmp -s "$d/rs.obu" "$d/c.obu"; then
        printf '  DIFFERS  %-32s (%dB vs C %dB)\n' "$label" "$(wc -c <"$d/rs.obu")" "$(wc -c <"$d/c.obu")"
        differs=$((differs + 1))
        return
    fi

    if ! python3 - "$d/rs.obu" <<'PY'
import sys
b = open(sys.argv[1], "rb").read()
pos = 0
while pos < len(b):
    hdr = b[pos]; pos += 1
    obu_type = (hdr >> 3) & 0xF
    if (hdr >> 2) & 1: pos += 1
    if (hdr >> 1) & 1:
        sz = 0; sh = 0
        while True:
            x = b[pos]; pos += 1; sz |= (x & 0x7F) << sh
            if not (x & 0x80): break
            sh += 7
    else:
        sz = len(b) - pos
    payload = b[pos:pos+sz]; pos += sz
    if obu_type == 1:
        bits = "".join(f"{x:08b}" for x in payload)
        idx = [0]
        def rd(n):
            v = int(bits[idx[0]:idx[0]+n], 2); idx[0] += n; return v
        prof = rd(3); still = rd(1); red = rd(1); _lvl = rd(5)
        fbw = rd(4); fbh = rd(4)
        _mw = rd(fbw + 1) + 1; _mh = rd(fbh + 1) + 1
        use_128 = rd(1)
        assert prof == 1 and still == 1 and red == 1 and use_128 == 0, (prof, still, red, use_128)
        sys.exit(0)
raise SystemExit("missing OBU_SEQUENCE_HEADER")
PY
    then
        printf '  SH_FAIL  %-32s\n' "$label"
        differs=$((differs + 1))
        return
    fi

    if ! "$AOMDEC" --rawvideo --output-bit-depth="$bd" -o "$d/aom.yuv" "$d/rs.obu" >"$d/aom.log" 2>&1; then
        printf '  AOM_FAIL %-32s\n' "$label"
        decfail=$((decfail + 1))
        return
    fi
    if ! "$DAV1D" -i "$d/rs.obu" -o "$d/dav.yuv" >"$d/dav.log" 2>&1 \
        || ! cmp -s "$d/enc.yuv" "$d/aom.yuv" \
        || ! cmp -s "$d/aom.yuv" "$d/dav.yuv" \
        || { [[ "$qp" -eq 0 ]] && ! cmp -s "$d/rs.yuv" "$d/aom.yuv"; }; then
        printf '  RECON_MISMATCH %-26s\n' "$label"
        decfail=$((decfail + 1))
        return
    fi

    printf '  PASS     %-32s (%dB)\n' "$label" "$(wc -c <"$d/rs.obu")"
    pass=$((pass + 1))
}

echo "== ratchet High Profile 4:4:4 still gate =="
for bd in 8 10; do
    for tune in 1 3 4; do
        run_cell "grad_64_b${bd}_q35_p6_t${tune}" "gradient" 64 64 "$bd" 35 6 "$tune"
    done
    run_cell "grad_64_b${bd}_q0_p6_t1" "gradient" 64 64 "$bd" 0 6 1
    run_cell "grad_70x66_b${bd}_q30_p2_t1" "gradient" 70 66 "$bd" 30 2 1
    run_cell "photo_256_b${bd}_q35_p0_t3" "crop:$PHOTO" 256 256 "$bd" 35 0 3
    run_cell "photo_512x384_b${bd}_q55_p1_t1_vb0" "crop:$PHOTO" 512 384 "$bd" 55 1 1 0
done

# Native 10-bit color keeps its own reconstruction at the fast presets,
# including when the last superblock is clipped to odd frame dimensions.
run_cell "grad_64_b10_q35_p9_t1" "gradient" 64 64 10 35 9 1
run_cell "grad_65x51_b10_q35_p9_t1" "gradient" 65 51 10 35 9 1
run_cell "grad_65x51_b10_q0_p9_t1" "gradient" 65 51 10 0 9 1
run_cell "photo_192x191_b10_q35_p9_t1" "crop:$PHOTO" 192 191 10 35 9 1

iqa_fail=0
if [[ "$RUN_IQA" -eq 1 ]]; then
    [[ -x "$ZENMETRICS_BIN" ]] || { echo "FATAL: ZENMETRICS_BIN missing/not executable: $ZENMETRICS_BIN" >&2; exit 2; }
    iqa_dir="$work/iqa"
    mkdir -p "$iqa_dir"
    echo "== ratchet 4:4:4 zenmetrics IQA monotonicity check (256x256 photo, qp 50/35/20) =="
    variants=()
    ref_png="$iqa_dir/ref.png"
    for qp in 50 35 20; do
        d="$iqa_dir/q$qp"
        mkdir -p "$d"
        env SVT_ORACLE=ratchet SVT_CHROMA=444 SVTAV1_BD=8 SVT_FORK_TUNE=3 \
            "$ID_BIN" "crop:$PHOTO" 256 256 "$qp" 4 "$d/rs" >"$d/rs.log" 2>&1 || { iqa_fail=1; continue; }
        if [[ ! -f "$ref_png" ]]; then
            ffmpeg -y -f rawvideo -pix_fmt yuv444p -s 256x256 -i "$d/rs.yuv" "$ref_png" >/dev/null 2>&1
        fi
        "$DAV1D" -i "$d/rs.obu" -o "$d/dec.yuv" >/dev/null 2>&1
        ffmpeg -y -f rawvideo -pix_fmt yuv444p -s 256x256 -i "$d/dec.yuv" "$d/dec.png" >/dev/null 2>&1
        variants+=("--variant" "$d/dec.png")
    done
    if [[ "${#variants[@]}" -eq 6 ]]; then
        "$ZENMETRICS_BIN" compare --reference "$ref_png" "${variants[@]}" \
            --display-model standard_fhd \
            --metric vmaf --metric vmaf-neg --metric vmaf-v1 --metric cambi \
            --metric ssim2 --metric zensim --metric butteraugli --metric dssim --metric cvvdp \
            --metric ciede2000 --metric flip --metric psnrhvs --metric fsim --metric msssim \
            --metric psnr-ycbcr611 --metric psnr-cb --metric psnr-cr \
            --output tsv >"$iqa_dir/scores.tsv"
        cat "$iqa_dir/scores.tsv"
        python3 - "$iqa_dir/scores.tsv" <<'PY' || iqa_fail=1
import csv, math, sys
rows = list(csv.DictReader(open(sys.argv[1]), delimiter="\t"))
for r in rows:
    for k, v in r.items():
        if k in ("reference", "variant"):
            continue
        assert math.isfinite(float(v)), f"non-finite {k}: {v}"
for col in (
    "vmaf", "vmaf_neg", "vmaf_v1", "ssim2", "zensim",
    "cvvdp_cpu_imazen_v0_1_0_standard_fhd", "psnrhvs_imazen_v0_1_0",
    "fsim_imazen_v0_1_0", "fsimc_imazen_v0_1_0", "msssim_imazen_v0_1_0",
    "psnr_ycbcr611", "psnr_cb", "psnr_cr",
):
    vals = [float(r[col]) for r in rows]
    assert all(vals[i] < vals[i+1] for i in range(len(vals)-1)), f"non-monotonic {col}: {vals}"
for col in ("butteraugli_max", "dssim", "ciede2000", "flip"):
    vals = [float(r[col]) for r in rows]
    assert all(vals[i] > vals[i+1] for i in range(len(vals)-1)), f"non-monotonic {col}: {vals}"
print("4:4:4 IQA monotonicity (vmaf et al.): OK")
PY
    else
        echo "4:4:4 IQA skipped: not all QP variants encoded"
        [[ "$SCOREBOARD" -eq 0 ]] && iqa_fail=1
    fi
fi

echo "ratchet_444_still_gate: $pass/$total PASS | refused=$refused differs=$differs dec_mismatch=$decfail iqa_fail=$iqa_fail"
if [[ "$SCOREBOARD" -eq 1 ]]; then
    exit 0
fi
[[ "$pass" -eq "$total" && "$decfail" -eq 0 && "$iqa_fail" -eq 0 ]]
