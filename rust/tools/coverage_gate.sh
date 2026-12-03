#!/usr/bin/env bash
# Region-coverage floor for the workspace test suite.
#
#   tools/coverage_gate.sh            # measure, compare against the floor, print
#   COV_WRITE=1 tools/coverage_gate.sh  # re-record the floor after a deliberate rise
#
# WHY THIS EXISTS
#
# Coverage had never been measured in this repo. The first measurement
# (2026-09-09, benchmarks/coverage_2026-09-09.meta) was 91.83% of 173,483
# regions. Nothing defended it, so a change could delete a test — or add a large
# untested module — and every gate would stay green.
#
# WHAT THIS NUMBER DOES **NOT** INCLUDE: the CI gate scripts. They verify
# the inter/video tools against C and a decoder, but they are not nextest,
# so for a long time those paths read as uncovered here. Since 2026-09-26
# svtav1/tests/video_paths.rs drives the public video pipeline (LD at low and
# high presets, RA with and without TPL, CBR) on moving content: it took the
# total from 88.06% to 91.50% locally and found a TPL panic on its first
# run. Paths still only the gates reach should get a smoke test there, not a
# lower floor.
#
# So this gate defends the nextest surface against silent test loss. It is a
# floor, not a target: raising it is good, and COV_WRITE=1 records the new value.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
FLOOR_FILE="$RS_ROOT/benchmarks/coverage_floor.txt"
# Slack absorbs ordinary churn (a new match arm, a new error branch) without
# nagging, while still catching a deleted test or a large untested module.
SLACK="${COV_SLACK:-0.50}"

command -v cargo-llvm-cov >/dev/null 2>&1 || {
    echo "coverage_gate: cargo-llvm-cov not installed (cargo install cargo-llvm-cov --locked)" >&2
    exit 2
}

cd "$RS_ROOT"
# The scratch dir may not exist (a fresh CI runner has no ~/tmp): create it
# before either the CPU probe or the llvm-cov log redirect.
mkdir -p "${TMPDIR:-$HOME/tmp}"

# Match archmage::X64V4Token::summon()'s exact runtime predicate via rustc's
# std::arch::is_x86_feature_detected! (checks all 21 V4 features + OS XCR0
# state, including aes and pclmulqdq). When V4 cannot be summoned (non-AVX-512
# workstations or variable GitHub ubuntu-latest runners), compiling default
# `avx512` adds ~8,300 unreachable V4 regions at 0%.
HAS_AVX512=0
if [ "$(uname -m)" = "x86_64" ] && command -v rustc >/dev/null 2>&1; then
    PROBE_BIN="${TMPDIR:-$HOME/tmp}/x64_v4_probe.$$"
    if rustc - -o "$PROBE_BIN" >/dev/null 2>&1 <<'RUST'
fn main() {
    #[cfg(target_arch = "x86_64")]
    {
        let ok = std::arch::is_x86_feature_detected!("sse3")
            && std::arch::is_x86_feature_detected!("ssse3")
            && std::arch::is_x86_feature_detected!("sse4.1")
            && std::arch::is_x86_feature_detected!("sse4.2")
            && std::arch::is_x86_feature_detected!("popcnt")
            && std::arch::is_x86_feature_detected!("cmpxchg16b")
            && std::arch::is_x86_feature_detected!("avx")
            && std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("bmi1")
            && std::arch::is_x86_feature_detected!("bmi2")
            && std::arch::is_x86_feature_detected!("f16c")
            && std::arch::is_x86_feature_detected!("lzcnt")
            && std::arch::is_x86_feature_detected!("movbe")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
            && std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("avx512f")
            && std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512cd")
            && std::arch::is_x86_feature_detected!("avx512dq")
            && std::arch::is_x86_feature_detected!("avx512vl");
        if ok {
            std::process::exit(0);
        }
    }
    std::process::exit(1);
}
RUST
    then
        if "$PROBE_BIN"; then
            HAS_AVX512=1
        fi
    fi
    rm -f "$PROBE_BIN"
fi
if [ "$HAS_AVX512" = "1" ]; then
    COV_FEATURE_ARGS=()
    AVX_LABEL="avx512=on"
else
    COV_FEATURE_ARGS=(--no-default-features --features "zenav1-svt/std,zenav1-svt-encoder/std,zenav1-svt-dsp/std,zenav1-svt-types/std")
    AVX_LABEL="avx512=off (host cannot summon X64V4Token)"
fi

echo "coverage_gate: running [$AVX_LABEL]" >&2
OUT="${TMPDIR:-$HOME/tmp}/coverage_gate.$$.log"
if ! cargo llvm-cov nextest --workspace "${COV_FEATURE_ARGS[@]}" --locked --no-fail-fast --summary-only \
    --ignore-filename-regex '(tests?/|examples/|benches/)' 2>&1 | tee "$OUT"; then
    echo "coverage_gate: the instrumented test run FAILED — that is a test failure, not a coverage result" >&2
    exit 1
fi

read -r REGIONS MISSED PCT < <(
    awk '/^TOTAL/ { gsub(/%/,"",$4); print $2, $3, $4; exit }' "$OUT"
)
[ -n "${PCT:-}" ] || { echo "coverage_gate: could not parse a TOTAL line from $OUT" >&2; exit 2; }

if [ "${COV_WRITE:-0}" = "1" ]; then
    printf '%s\n' "$PCT" >"$FLOOR_FILE"
    echo "coverage_gate: recorded floor $PCT% ($REGIONS regions, $MISSED missed)"
    exit 0
fi

[ -f "$FLOOR_FILE" ] || { echo "coverage_gate: no floor recorded; run COV_WRITE=1 $0" >&2; exit 2; }
FLOOR=$(tr -d '[:space:]' <"$FLOOR_FILE")

if awk -v p="$PCT" -v f="$FLOOR" -v s="$SLACK" 'BEGIN { exit !(p + s < f) }'; then
    echo "coverage_gate: FAIL [$AVX_LABEL] — region coverage $PCT% is below the recorded floor $FLOOR% (slack $SLACK)" >&2
    echo "  $REGIONS regions, $MISSED missed. A drop this size usually means a test stopped running." >&2
    echo "  If the drop is deliberate and justified, re-record with COV_WRITE=1 $0 and say why in the commit." >&2
    exit 1
fi

echo "coverage_gate: OK [$AVX_LABEL] — $PCT% region coverage ($REGIONS regions, $MISSED missed); floor $FLOOR% slack $SLACK"
