#!/usr/bin/env bash
# Still-first knob parity & multi-metric zenmetrics IQA harness (gaps S2, S4, S5, S6).
#
# Usage:
#   tools/still_knobs_iqa_gate.sh                        # strict C + IQA gate across all legs
#   tools/still_knobs_iqa_gate.sh --scoreboard           # report baseline/progress & exit 0
#   tools/still_knobs_iqa_gate.sh --leg iqa --scoreboard # run a single leg (qmpsnr|presets|luma-hbd|vmaf|iqa)
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"
. "$HERE/lib_corpus.sh"

SCOREBOARD=0
ONLY_LEG="all"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --scoreboard) SCOREBOARD=1; shift ;;
        --leg) ONLY_LEG="$2"; shift 2 ;;
        *) echo "usage: $0 [--scoreboard] [--leg qmpsnr|presets|luma-hbd|vmaf|iqa]" >&2; exit 2 ;;
    esac
done

AOMDEC="${AOMDEC:-aomdec}"
DAV1D="${DAV1D:-dav1d}"
ZENMETRICS_BIN="${ZENMETRICS_BIN:-$HOME/tmp/zenmetrics-bin/release/zenmetrics}"
PHOTO_DIR=$(corpus_dir codec-corpus/CID22/CID22-512/training) || true
PHOTO="$PHOTO_DIR/3571065.png"
SCREEN_DIR=$(corpus_dir codec-corpus/gb82-sc) || true
SCREEN=$(find "$SCREEN_DIR" -maxdepth 1 -name '*.png' | sort | head -n 1)
[[ -f "$PHOTO" && -f "$SCREEN" ]] || { echo "still_knobs_iqa_gate: missing corpus images ($PHOTO, $SCREEN)" >&2; exit 2; }

work="${TMPDIR:-$HOME/tmp}/still_knobs_iqa.$$"
mkdir -p "$work"
trap 'rm -rf "$work"' EXIT

SVT_ORACLE=mainline-4.3.1 "$HERE/capture_c_trace/build.sh" >/dev/null
SVT_ORACLE=ratchet "$HERE/capture_c_trace/build.sh" >/dev/null
CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --release -p zenav1-svt --example identity_run >/dev/null
ID_BIN="$RS_ROOT/target/release/examples/identity_run"
C_MAIN=$(cat "$HERE/capture_c_trace/.selected.mainline-4.3.1")
C_RAT=$(cat "$HERE/capture_c_trace/.selected.ratchet")

pass=0; refused=0; differs=0; total=0

check_pair() {
    local oracle=$1 label=$2 content=$3 w=$4 h=$5 qp=$6 preset=$7 bd=$8 frames=$9
    shift 9
    local cbin="$C_MAIN"
    [[ "$oracle" == "ratchet" ]] && cbin="$C_RAT"
    local d="$work/$label"
    mkdir -p "$d"
    total=$((total + 1))

    local -a extra=("$@")
    local rc=0
    env SVT_ORACLE="$oracle" SVT_TRACE_OUT=/dev/null SVTAV1_BD="$bd" SVTAV1_FRAMES="$frames" SVT_FRAMES="$frames" \
        "${extra[@]}" "$ID_BIN" "$content" "$w" "$h" "$qp" "$preset" "$d/rs" >"$d/rs.log" 2>&1 || rc=$?
    if [[ "$rc" -eq 3 ]]; then
        printf '  REFUSED  %-36s\n' "$label"
        refused=$((refused + 1))
        return
    elif [[ "$rc" -ne 0 ]]; then
        printf '  ERROR    %-36s (identity_run rc=%d)\n' "$label" "$rc"
        differs=$((differs + 1))
        return
    fi

    env SVT_ORACLE="$oracle" SVT_TRACE_OUT=/dev/null SVT_FRAMES="$frames" \
        "${extra[@]}" "$cbin" "$w" "$h" "$qp" "$preset" "$d/rs.yuv" "$d/c.obu" "$bd" >"$d/c.log" 2>&1 || {
        printf '  C_ERROR  %-36s\n' "$label"
        differs=$((differs + 1))
        return
    }
    if ! cmp -s "$d/rs.obu" "$d/c.obu"; then
        printf '  DIFFERS  %-36s (%dB vs C %dB)\n' "$label" "$(wc -c <"$d/rs.obu")" "$(wc -c <"$d/c.obu")"
        differs=$((differs + 1))
        return
    fi
    "$AOMDEC" --i420 --rawvideo -o /dev/null "$d/rs.obu" >/dev/null 2>&1 || {
        printf '  DECODE_FAIL %-33s\n' "$label"
        differs=$((differs + 1))
        return
    }
    printf '  PASS     %-36s (%dB)\n' "$label" "$(wc -c <"$d/rs.obu")"
    pass=$((pass + 1))
}

want() { [[ "$ONLY_LEG" == "all" || "$ONLY_LEG" == "$1" ]]; }

if want qmpsnr; then
    echo "== leg: QM-PSNR (S2, Ratchet aee5bd370) =="
    check_pair ratchet "qmpsnr_on_b8_p2" "gradient" 64 64 30 2 8 1 "SVT_FORK_ENABLE_QMPSNR=1"
    check_pair ratchet "qmpsnr_on_b10_p6" "gradient" 64 64 30 6 10 1 "SVTAV1_HBD_SRC=1" "SVT_FORK_ENABLE_QMPSNR=1"
    check_pair ratchet "qmpsnr_auto_iq_b8_p4" "crop:$PHOTO" 64 64 35 4 8 1 "SVT_FORK_TUNE=3"
fi

if want presets; then
    echo "== leg: research presets -3 / -2 (S4, 0d5f33645) =="
    check_pair ratchet "preset_mrs_b8" "gradient" 64 64 35 -3 8 1
    check_pair ratchet "preset_mrp_ratchet_b8" "gradient" 64 64 35 -2 8 1
    # Mainline v4.3.1 rejects -2 despite its stale header comment: its compiled
    # MIN_ENC_PRESET is ENC_MR (-1). That floor is covered by reference validation
    # tests; expecting a C stream here would encode a config the oracle refuses.
fi

if want luma-hbd; then
    echo "== leg: luminance_qp_bias & explicit hbd_mds (S5) =="
    check_pair ratchet "luma_qp_bias_50_ra" "gradient" 64 64 35 6 8 5 "SVT_PRED_STRUCT=2" "SVT_FORK_LUMINANCE_QP_BIAS=50" "SVTAV1_INTRA_PERIOD=64" "SVT_INTRA_PERIOD=-1"
    for hm in 0 1 2; do
        check_pair ratchet "hbd_mds_${hm}_b10_p6" "gradient" 64 64 32 6 10 1 "SVTAV1_HBD_SRC=1" "SVT_FORK_HBD_MDS=$hm"
    done
fi

if want vmaf; then
    echo "== leg: TUNE_VMAF (5) C parity (S6, RA CRF) =="
    check_pair mainline-4.3.1 "tune_vmaf_mainline_ra" "crop:$PHOTO" 128 128 35 6 8 5 "SVT_PRED_STRUCT=2" "SVT_FORK_TUNE=5" "SVTAV1_INTRA_PERIOD=64" "SVT_INTRA_PERIOD=-1"
fi

iqa_fail=0
if want iqa; then
    [[ -x "$ZENMETRICS_BIN" ]] || { echo "FATAL: ZENMETRICS_BIN not executable: $ZENMETRICS_BIN" >&2; exit 2; }
    echo "== leg: zenmetrics master multi-IQA still sweep (vmaf et al.) =="
    iqa_dir="$work/iqa_sweep"
    mkdir -p "$iqa_dir"
    IQA_TUNES="${IQA_TUNES:-0 1 2 3 4 5 6}"
    IQA_QPS="${IQA_QPS:-20 35 50}"
    for cname in photo screen; do
        src_arg="crop:$PHOTO"
        [[ "$cname" == "screen" ]] && src_arg="crop:$SCREEN"
        cdir="$iqa_dir/$cname"
        mkdir -p "$cdir"
        ref_png="$cdir/ref.png"
        variants=()
        labels=()
        for tune in $IQA_TUNES; do
            for qp in $IQA_QPS; do
                d="$cdir/t${tune}_q${qp}"
                mkdir -p "$d"
                rc=0
                env SVT_ORACLE=ratchet SVTAV1_BD=8 SVT_FORK_TUNE="$tune" \
                    "$ID_BIN" "$src_arg" 256 256 "$qp" 4 "$d/rs" >"$d/rs.log" 2>&1 || rc=$?
                if [[ "$rc" -ne 0 ]]; then
                    printf '  IQA_SKIP %-10s tune=%s qp=%s (rc=%d)\n' "$cname" "$tune" "$qp" "$rc"
                    continue
                fi
                if [[ ! -f "$ref_png" ]]; then
                    ffmpeg -y -f rawvideo -pix_fmt yuv420p -s 256x256 -i "$d/rs.yuv" "$ref_png" >/dev/null 2>&1
                fi
                "$DAV1D" -i "$d/rs.obu" -o "$d/dec.yuv" >/dev/null 2>&1 || { iqa_fail=1; continue; }
                ffmpeg -y -f rawvideo -pix_fmt yuv420p -s 256x256 -i "$d/dec.yuv" "$d/dec.png" >/dev/null 2>&1
                variants+=("--variant" "$d/dec.png")
                bytes=$(wc -c <"$d/rs.obu")
                labels+=("${tune}:${qp}:${bytes}")
            done
        done
        if [[ "${#variants[@]}" -gt 0 ]]; then
            "$ZENMETRICS_BIN" compare --reference "$ref_png" "${variants[@]}" \
                --display-model standard_fhd \
                --metric vmaf --metric vmaf-neg --metric vmaf-4k --metric vmaf-v1 --metric cambi \
                --metric ssim2 --metric zensim --metric butteraugli --metric dssim --metric cvvdp \
                --metric ciede2000 --metric flip --metric psnrhvs --metric psnrhvs-daala \
                --metric msssim --metric msssim-libvmaf --metric fsim --metric vif \
                --metric gmsd --metric haarpsi --metric mdctpsnr \
                --output tsv >"$cdir/raw.tsv"
            python3 - "$cdir/raw.tsv" "$cname" "${labels[@]}" <<'PY' || iqa_fail=1
import csv, math, sys
tsv_path, cname = sys.argv[1], sys.argv[2]
meta = sys.argv[3:]
rows = list(csv.DictReader(open(tsv_path), delimiter="\t"))
assert len(rows) == len(meta), (len(rows), len(meta))
all_cols = [
    "vmaf", "vmaf_neg", "vmaf_4k", "vmaf_v1", "cambi",
    "ssim2", "zensim", "butteraugli_max", "butteraugli_pnorm3", "dssim",
    "cvvdp_cpu_imazen_v0_1_0_standard_fhd", "ciede2000", "flip",
    "psnrhvs_imazen_v0_1_0", "psnrhvsm_imazen_v0_1_0", "psnrhvs_daala",
    "msssim_imazen_v0_1_0", "msssim_libvmaf",
    "fsim_imazen_v0_1_0", "fsimc_imazen_v0_1_0", "vif_imazen_v0_1_0",
    "gmsd_cpu_imazen_v0_1_0", "haarpsi_imazen_v0_1_0", "mdctpsnr_imazen_v0_1_0",
]
print(f"  [{cname}] tune  qp   bytes     vmaf  vmaf_neg  vmaf_v1    ssim2   zensim  b_pnorm3    dssim   cvvdp   de00    flip  psnrhvs  msssim    fsim     vif    gmsd")
by_tune = {}
for m, r in zip(meta, rows):
    t, q, b = m.split(":")
    for k in all_cols:
        val = float(r[k])
        assert math.isfinite(val), f"non-finite IQA value {k} in {m}: {val}"
    v = {k: float(r[k]) for k in all_cols}
    print(
        f"           {t:>4s}  {q:>2s}  {int(b):>6d}  {v['vmaf']:7.3f}  {v['vmaf_neg']:8.3f}  {v['vmaf_v1']:7.3f}  "
        f"{v['ssim2']:7.3f}  {v['zensim']:7.3f}  {v['butteraugli_pnorm3']:8.3f}  {v['dssim']:7.5f}  "
        f"{v['cvvdp_cpu_imazen_v0_1_0_standard_fhd']:6.3f}  {v['ciede2000']:5.2f}  {v['flip']:6.4f}  "
        f"{v['psnrhvs_imazen_v0_1_0']:7.3f}  {v['msssim_imazen_v0_1_0']:6.4f}  {v['fsim_imazen_v0_1_0']:6.4f}  "
        f"{v['vif_imazen_v0_1_0']:6.4f}  {v['gmsd_cpu_imazen_v0_1_0']:6.4f}"
    )
    by_tune.setdefault(int(t), []).append((int(q), v))
sim_checks = [
    ("vmaf", 0.05),
    ("vmaf_neg", 0.05),
    ("ssim2", 0.05),
    ("zensim", 0.05),
    ("psnrhvs_imazen_v0_1_0", 0.05),
]
dist_checks = [
    ("butteraugli_pnorm3", 0.05),
    ("dssim", 1e-4),
    ("ciede2000", 0.05),
    ("flip", 1e-3),
]
# Assert monotonic quality as qp drops within each active tune when >=2 QPs present.
for t, pts in sorted(by_tune.items()):
    if len(pts) >= 2:
        pts_asc = sorted(pts, key=lambda x: x[0], reverse=True) # high qp -> low qp
        for name, tol in sim_checks:
            seq = [p[1][name] for p in pts_asc]
            assert all(seq[i] <= seq[i+1] + tol for i in range(len(seq)-1)), f"{cname} tune {t} {name} non-monotonic: {seq}"
        for name, tol in dist_checks:
            seq = [p[1][name] for p in pts_asc]
            assert all(seq[i] + tol >= seq[i+1] for i in range(len(seq)-1)), f"{cname} tune {t} {name} non-monotonic: {seq}"
PY
        else
            echo "  [$cname] no variants scored"
            iqa_fail=1
        fi
    done
fi

echo "still_knobs_iqa_gate: $pass/$total parity PASS | refused=$refused differs=$differs iqa_fail=$iqa_fail"
if [[ "$SCOREBOARD" -eq 1 ]]; then
    exit 0
fi
[[ "$differs" -eq 0 && "$refused" -eq 0 && "$iqa_fail" -eq 0 ]]
