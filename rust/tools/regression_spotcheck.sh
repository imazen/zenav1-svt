#!/usr/bin/env bash
# REGRESSION SPOT-CHECK — one cell per bug we have actually fixed.
#
# THE POINT. The full sweeps (tools/identity_full_8bit.sh, the real-corpus and
# dims tiers) are ~1,000-2,500 cells and take 25-45 minutes. That is the right
# tool for "is the envelope still what we think it is", and the wrong tool for
# "did I just break something". This gate is the second thing: every cell here
# is the MINIMAL REPRODUCER OF A BUG THAT ONCE SHIPPED, so a red cell names its
# own regression instead of leaving you to bisect a sweep.
#
# Runs in ~1-2 minutes. Run it after every change, before the sweeps.
#
# THE RULE FOR ADDING A CELL — this is what keeps the gate honest:
#   A cell earns its place ONLY if it FAILED before its fix and PASSES after.
#   Not "it covers the area". Not "it seemed related". If you cannot state the
#   observed failure (bytes, panic message, or decoder error) the cell does not
#   go in, because a cell that never failed cannot detect the regression of a
#   fix it never witnessed. Record that observed failure in the comment.
#
# Every entry below carries: what broke, the commit that fixed it, and the
# MEASURED before/after. If you fix a bug and do not add a line here, the next
# person gets to rediscover it.
#
# Usage: tools/regression_spotcheck.sh
# Env:   RS_AOMDEC (aomdec path, for the decodability cells)
#        SCREEN_DIR / CID22_DIR (real-corpus cells)
#        SPOT_ALLOW_SKIP=1 accepts a run where a corpus or aomdec is absent;
#        without it a skipped cell FAILS the run (the caller decides)
#        ZENAV1_CORPUS_ROOT (a tree containing codec-corpus/, see lib_corpus.sh)
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
RS_ROOT=$(cd "$HERE/.." && pwd)
cd "$RS_ROOT"
# shellcheck source=lib_nice.sh
. "$HERE/lib_nice.sh"
# shellcheck source=lib_corpus.sh
. "$HERE/lib_corpus.sh"

RUN="$HERE/identity_run"
CT="$HERE/capture_c_trace/capture_c_trace"
AOMDEC="${RS_AOMDEC:-$(command -v aomdec || true)}"
# 2026-09-05: these two hard-coded $HOME/work/zen, so they resolved on exactly
# one host layout — the same one-host assumption `lib_corpus.sh` was written to
# kill, and the reason CI reported `98 / 98` here (six gb82-sc cells "guarded
# NOTHING this run") while a dev box reported `104 / 104`. Route them through
# `corpus_dir`, which probes $ZENAV1_CORPUS_ROOT first, so a runner that fetches
# the corpus into its workspace gets the cells.
SCREEN_DIR="${SCREEN_DIR:-$(corpus_dir codec-corpus/gb82-sc)}"
CID22_DIR="${CID22_DIR:-$(corpus_dir codec-corpus/CID22/CID22-512)}"
W="${TMPDIR:-/tmp}/spotcheck.$$"
mkdir -p "$W"
trap 'rm -rf "$W"' EXIT

pass=0; fail=0; skip=0
failed=(); skipped=()

# byte <label> <content> <w> <h> <qp> <preset> <bd>
# Asserts the port's stream is byte-identical to the real C encoder's.
byte() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 bd=${7:-8}
  if ! SVTAV1_BD="$bd" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [port failed to encode]"); return
  fi
  if ! SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" "$W/rs.yuv" "$W/c.obu" "$bd" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if cmp -s "$W/c.obu" "$W/rs.obu"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    failed+=("$label [C=$(wc -c <"$W/c.obu"|tr -d ' ')B port=$(wc -c <"$W/rs.obu"|tr -d ' ')B]")
  fi
}

# A lossless byte/source witness requiring chosen IntraBC blocks on both sides.
losslessIbc() {
  local label=$1 prev_pass=$pass
  rm -f "$W/ibc.ptree" "$W/ibc.ctree"
  SVTAV1_PACKTREE="$W/ibc.ptree" SVT_CTREE_OUT="$W/ibc.ctree" byte "$@"
  if [ "$pass" -gt "$prev_pass" ]; then
    if ! python3 - "$W/ibc.ptree" "$W/ibc.ctree" <<'PYIBC'
from pathlib import Path
import os, re, sys
assert all(' ibc=1' in Path(p).read_text() for p in sys.argv[1:]), "IntraBC must be selected in both encoders"
if os.environ.get('LOSSLESS_IBC_RESIDUAL'):
    rows = Path(sys.argv[1]).read_text().splitlines()
    assert any(' ibc=1' in row and any(int(v) for v in re.findall(r'[yuv]eob=(\d+)', row)) for row in rows), "residual-bearing IntraBC must be selected"
    assert any(' ibc=1' in row and ' skip=0' in row for row in Path(sys.argv[2]).read_text().splitlines()), "C must also select residual-bearing IntraBC"
PYIBC
    then
      pass=$((pass-1)); fail=$((fail+1)); failed+=("$label [IntraBC premise failed]")
    # CI supplies a decoder outside PATH via RS_AOMDEC. Match the other
    # decode witnesses, and request the coded depth for exact source bytes.
    elif ! "$AOMDEC" --rawvideo --output-bit-depth="${7:-8}" -o "$W/ibc-dec.yuv" "$W/rs.obu" >"$W/ibc-dec.log" 2>&1; then
      pass=$((pass-1)); fail=$((fail+1)); failed+=("$label [IntraBC decoder failed: $AOMDEC]")
      cat "$W/ibc-dec.log" >&2
    elif ! cmp -s "$W/ibc-dec.yuv" "$W/rs.yuv"; then
      pass=$((pass-1)); fail=$((fail+1)); failed+=("$label [IntraBC decode differs from source]")
    fi
  fi
}

# Native lossless must match both the C stream and all input samples.
nativeLossless() {
  local label=$1 prev_pass=$pass
  SVTAV1_HBD_SRC=1 byte "$@" 10
  if [ "$pass" -gt "$prev_pass" ]; then
    if ! "$AOMDEC" --rawvideo --output-bit-depth=10 -o "$W/native.dec" "$W/rs.obu" >"$W/native-dec.log" 2>&1 ||
       ! cmp -s "$W/native.dec" "$W/rs.yuv"; then
      pass=$((pass-1)); fail=$((fail+1)); failed+=("$label [native decoded pixels differ from source]")
    fi
  fi
}

# noPanic <label> <content> <w> <h> <qp> <preset> <bd>
# Asserts the encode does not PANIC. A typed refusal (exit 3) passes: refusing an
# out-of-envelope config is the correct behaviour, and conflating it with a
# crash is a bug this gate itself once had.
noPanic() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 bd=${7:-8}
  SVTAV1_BD="$bd" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>"$W/err"
  local rc=$?
  if [ "$rc" -eq 0 ] || [ "$rc" -eq 3 ]; then
    pass=$((pass+1))
  elif grep -q "panicked at" "$W/err"; then
    fail=$((fail+1)); failed+=("$label PANIC: $(grep -m1 'panicked at' "$W/err" | sed 's/.*panicked at //')")
  else
    fail=$((fail+1)); failed+=("$label [rc=$rc]")
  fi
}

# refuses <label> <content> <w> <h> <qp> <preset> <bd>
# Asserts the encoder REFUSES this cell (exit 3), and that it neither encodes
# nor panics.
#
# This is the counterpart every "we lifted a refusal" cell needs. A gate that
# only asserts the newly-allowed side passes identically if the refusal is
# deleted outright — and here deleting it re-enables a PANIC
# (`intrabc_hash::get_block_hash_value` at QP 0, presets 0..4). Exit 3 and exit
# 101 are DIFFERENT answers and this helper keeps them apart, the same
# distinction `identity_diff_inter.sh` grew exit code 4 for.
refuses() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 bd=${7:-8}
  SVTAV1_BD="$bd" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>"$W/err"
  local rc=$?
  if [ "$rc" -eq 3 ]; then
    pass=$((pass+1))
  elif grep -q "panicked at" "$W/err"; then
    fail=$((fail+1)); failed+=("$label PANICKED where a refusal was required: $(grep -m1 'panicked at' "$W/err" | sed 's/.*panicked at //')")
  elif [ "$rc" -eq 0 ]; then
    fail=$((fail+1)); failed+=("$label ENCODED where a refusal was required (the refusal was lifted without evidence)")
  else
    fail=$((fail+1)); failed+=("$label [rc=$rc, expected 3]")
  fi
}

# byteInter3 <label> <content> <w> <h> <qp> <preset>
# Asserts EVERY frame of a 3-frame low-delay-P encode is byte-identical to
# C's — frame 0 (key), frame 1 (inter off a key reference) and frame 2 (the
# first inter frame whose LIST-0 reference is itself inter, which exercises
# the temporal motion field the old frame-2 refusal guarded).
#
# This is the PROMOTED form of the cells below. They used to pin a refusal
# whose three named mechanisms were each closed in turn (INTER-ENCODE-PLAN.md
# 1z25/1z27/1z28) until `a33b987` shipped inter frames and deleted the
# refusal outright — leaving cells asserting a contract that no longer
# exists. With the video-arm `skip_sub_depth` level wired and loop
# restoration ungated from `is_key`, both cells are byte-identical to C on
# all three frames, so the pin is now the strongest one available.
byteInter3() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  rm -f "$W"/c.obu.pts* "$W"/rs.obu.f*
  local rc=0
  SVTAV1_FRAMES=3 SVTAV1_INTRA_PERIOD=64 SVTAV1_HIER_LEVELS=0 SVTAV1_FRAME_SHIFT=3 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>"$W/err" || rc=$?
  if grep -q "panicked at" "$W/err"; then
    fail=$((fail+1)); failed+=("$label PANICKED: $(grep -m1 'panicked at' "$W/err" | sed 's/.*panicked at //')"); return
  fi
  if [ "$rc" -ne 0 ]; then
    fail=$((fail+1)); failed+=("$label [port failed to encode all 3 frames, rc=$rc]"); return
  fi
  if ! SVT_FRAMES=3 SVT_INTRA_PERIOD=-1 SVT_HIER_LEVELS=0 SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  local i
  for i in 0 1 2; do
    if [ ! -e "$W/c.obu.pts$i" ] || [ ! -e "$W/rs.obu.f$i" ]; then
      fail=$((fail+1)); failed+=("$label [frame $i missing on one side]"); return
    fi
    if ! cmp -s "$W/c.obu.pts$i" "$W/rs.obu.f$i"; then
      fail=$((fail+1))
      failed+=("$label [frame $i: C=$(wc -c <"$W/c.obu.pts$i"|tr -d ' ')B port=$(wc -c <"$W/rs.obu.f$i"|tr -d ' ')B]")
      return
    fi
  done
  pass=$((pass+1))
}

# mfmvField <label> <content> <w> <h> <qp> <preset>
# Asserts the MFMV WRITEBACK fires: after a 2-frame low-delay-P encode, the
# INTER frame's DPB entry carries a full motion field and the KEY frame's
# carries none.
#
# WHY THIS EXISTS. `av1_copy_frame_mvs` (coding_loop.c:1038) writes a
# reference's per-8x8 MV_REF grid, and the only consumer is a LATER frame's
# `motion_field_projection` — i.e. frame 2, which this port still REFUSES. So
# the wire has no byte observable at all, and a wire nothing can see is a wire
# that rots. This reads the census the port prints beside the coded-area
# statistics (`PORTREFSTATS ... mfmv=<named>/<len>`) and asserts BOTH halves:
# the inter frame's field is non-empty and every cell names a reference, and
# the key frame names NONE, which is C's own gate
# (`scs->mfmv_enabled && slice_type != I_SLICE && ppcs->is_ref`).
#
# The key-frame half asserts ZERO NAMED CELLS, not a zero-LENGTH field: C
# allocates `EbReferenceObject::mvs` on every reference object and simply does
# not write it, and this port does the same (a short slice would panic
# `motion_field_projection`, measured).
#
# OBSERVED BEFORE the wire landed: no `mfmv=` field at all, and
# `ReferenceFrame::mvs` did not exist. AFTER, on `gradient 64x64 q32 p8`:
# `poc=0 ... mfmv=0/64` and `poc=1 ... mfmv=64/64` (a 64x64 frame is 16x16 mi,
# i.e. 8x8 half-mi cells).
mfmvField() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 SVTAV1_HIER_LEVELS=0 SVTAV1_FRAME_SHIFT=3 \
    SVTAV1_REFSTATS=1 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" \
    >/dev/null 2>"$W/err"
  local rc=$?
  if [ "$rc" -ne 0 ]; then
    fail=$((fail+1)); failed+=("$label [rc=$rc, the 2-frame encode must succeed]"); return
  fi
  local key inter
  key=$(grep -m1 'PORTREFSTATS poc=0 ' "$W/err" | sed -n 's/.* mfmv=\([0-9]*\/[0-9]*\) .*/\1/p')
  inter=$(grep -m1 'PORTREFSTATS poc=1 ' "$W/err" | sed -n 's/.* mfmv=\([0-9]*\/[0-9]*\) .*/\1/p')
  if [ -z "$key" ] || [ -z "$inter" ]; then
    fail=$((fail+1)); failed+=("$label no PORTREFSTATS mfmv census on stderr (the probe did not fire)"); return
  fi
  local named=${inter%%/*} len=${inter##*/}
  local key_named=${key%%/*}
  if [ "$key_named" -ne 0 ]; then
    fail=$((fail+1)); failed+=("$label key frame NAMED a reference in its motion field ($key); C's gate is slice_type != I_SLICE")
  elif [ "$len" -eq 0 ] || [ "$named" -ne "$len" ]; then
    fail=$((fail+1)); failed+=("$label inter frame's motion field is $inter, expected every cell to name a reference")
  else
    pass=$((pass+1))
  fi
}

# decodes <label> <content> <w> <h> <qp> <preset> <bd>
# Asserts the port's stream DECODES under the reference decoder.
#
# Byte-parity cannot express this class: a desynced stream can be the same
# LENGTH as C's and still be undecodable (the palette map-clip bug below
# produced 317B where C produced 317B). Skipped, loudly, when no aomdec is on
# PATH -- a decode assertion with no decoder must never be counted as a pass.
decodes() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 bd=${7:-8}
  local dec=${AOMDEC:-$(command -v aomdec || true)}
  if [ -z "$dec" ]; then
    skip=$((skip+1)); skipped+=("$label (no aomdec on PATH; set AOMDEC=)")
    return
  fi
  SVTAV1_BD="$bd" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1 || {
    fail=$((fail+1)); failed+=("$label rs-err"); return
  }
  if "$dec" --summary -o /dev/null "$W/rs.obu" >/dev/null 2>&1; then
    pass=$((pass+1))
  else
    fail=$((fail+1)); failed+=("$label DECODE-FAIL ($(wc -c < "$W/rs.obu" | tr -d ' ')B)")
  fi
}

# ratio <label> <content> <w> <h> <qp> <preset> <bd> <max_abs_pct>
# Asserts the port's stream is within <max_abs_pct> of C's SIZE.
#
# Not every fix produces byte-identity, and pretending otherwise is how a
# registry rots. The bd10 IntraBC port took `terminal` p2 from +75.25% to
# -1.24% — an enormous, real win, and still DIFFERS byte-wise because the
# residual #71 palette/IBC decision band is open at that preset. Asserting
# bytes there would fail forever and get deleted; asserting the SIZE band
# catches the regression the fix actually prevents.
ratio() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 bd=$7 lim=$8
  if ! SVTAV1_BD="$bd" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [port failed to encode]"); return
  fi
  if ! SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" "$W/rs.yuv" "$W/c.obu" "$bd" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  local cb pb pct
  cb=$(wc -c <"$W/c.obu"|tr -d ' '); pb=$(wc -c <"$W/rs.obu"|tr -d ' ')
  pct=$(python3 -c "print(abs(100.0*($pb-$cb)/$cb))")
  if python3 -c "import sys; sys.exit(0 if $pct <= $lim else 1)"; then
    pass=$((pass+1))
  else
    fail=$((fail+1)); failed+=("$label [C=${cb}B port=${pb}B, ${pct}% off, limit ${lim}%]")
  fi
}

# byteVideoKey <label> <content> <w> <h> <qp> <preset>
# Asserts the port's VIDEO-mode KEY frame is byte-identical to C's.
#
# Not the same cell as byte(): the still/AVIF path and the video path are two
# different encodes of the same pixels, because almost every C signal
# derivation forks on `scs->allintra` (see docs/INTER-ENCODE-PLAN.md §1b). A
# still cell cannot witness a video-arm regression at all.
#
# Frame 0 ONLY. The port still REFUSES the inter frame (exit 3, "still/key
# frames only"), and that refusal is correct behaviour, not a failure — §6.
# The GOP shape matches identity_diff_inter.sh: low-delay P, flat, key frame 0.
byteVideoKey() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  # Both sides write per-frame files; a stale one from the previous cell would
  # be compared silently if this run failed to write (§5, "a silent harness and
  # a genuine absence are indistinguishable").
  rm -f "$W"/c.obu.pts* "$W"/rs.obu.f*
  local rc=0
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 SVTAV1_HIER_LEVELS=0 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1 || rc=$?
  if [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
    fail=$((fail+1)); failed+=("$label [port failed to encode, rc=$rc]"); return
  fi
  if ! SVT_FRAMES=2 SVT_INTRA_PERIOD=-1 SVT_HIER_LEVELS=0 SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if [ ! -e "$W/c.obu.pts0" ] || [ ! -e "$W/rs.obu.f0" ]; then
    fail=$((fail+1)); failed+=("$label [frame 0 missing on one side]"); return
  fi
  if cmp -s "$W/c.obu.pts0" "$W/rs.obu.f0"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    failed+=("$label [C=$(wc -c <"$W/c.obu.pts0"|tr -d ' ')B port=$(wc -c <"$W/rs.obu.f0"|tr -d ' ')B]")
  fi
}

# fhVideoKey <label> <content> <w> <h> <qp> <preset>
# Asserts every FRAME-HEADER field of the port's VIDEO-mode KEY frame equals
# C's, via tools/fh_fields.py.
#
# WEAKER than byteVideoKey ON PURPOSE, and the label says so: it does NOT look
# at the tile payload. It exists for the cells where the header is closed but
# the payload is not yet, which is the whole shape of the inter campaign — a
# header field that regresses there would otherwise be invisible until the
# payload lands, which could be many chunks away. Promote a cell from here to
# byteVideoKey the moment its payload closes; do not leave it here as the
# weaker assertion once the stronger one can hold.
#
# fh_fields.py always exits 0 (it is a differ, not a gate), so the verdict is
# read off its output. A walk that diverges prints "field counts differ" as
# well as "DIFFERS", and BOTH are failures here.
fhVideoKey() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  rm -f "$W"/c.obu.pts* "$W"/rs.obu.f*
  local rc=0
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 SVTAV1_HIER_LEVELS=0 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1 || rc=$?
  if [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
    fail=$((fail+1)); failed+=("$label [port failed to encode, rc=$rc]"); return
  fi
  if ! SVT_FRAMES=2 SVT_INTRA_PERIOD=-1 SVT_HIER_LEVELS=0 SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if [ ! -e "$W/c.obu.pts0" ] || [ ! -e "$W/rs.obu.f0" ]; then
    fail=$((fail+1)); failed+=("$label [frame 0 missing on one side]"); return
  fi
  local out
  if ! out=$(python3 "$HERE/fh_fields.py" "$W/c.obu.pts0" "$W/rs.obu.f0" 2>&1); then
    fail=$((fail+1)); failed+=("$label [fh_fields.py could not walk the header]"); return
  fi
  # Anti-vacuity: a walk that produced no field rows must never count as a pass
  # (§5 — a silent harness and a genuine absence are indistinguishable).
  if ! printf '%s\n' "$out" | grep -q '^show_existing_frame'; then
    fail=$((fail+1)); failed+=("$label [fh_fields.py emitted no fields]"); return
  fi
  if printf '%s\n' "$out" | grep -qE 'DIFFERS|field counts differ'; then
    fail=$((fail+1))
    failed+=("$label [first diverging FH field: $(printf '%s\n' "$out" | grep -m1 'DIFFERS' | sed 's/  */ /g')]")
  else
    pass=$((pass+1))
  fi
}

# fhInterFrame <label> <content> <w> <h> <qp> <preset>
# encodesInter <label> <content> <w> <h> <qp> <preset>
# Asserts the port ENCODES BOTH FRAMES of a 2-frame low-delay P sequence
# without panicking. It does NOT compare bytes.
#
# WHY IT IS SEPARATE FROM noPanic(). That helper runs the PUBLIC API, which
# refuses an inter frame outright (docs/WORKING-ON-THIS.md §6/§7b), so it can
# never reach the inter mode-decision path where these crashes live — the same
# "a gate that cannot reach a feature cannot guard it" trap §5 records for the
# screen-content detector. This one codes a real inter frame.
#
# A REFUSAL (exit 3) FAILS here, unlike in byteVideoKey. Every cell below is a
# configuration the port ALREADY encodes both frames of, so a refusal appearing
# would mean a crash had been papered over as an out-of-envelope config —
# which docs/REFUSED-CONFIGS.md's own preamble warns is how a gap gets to look
# handled.
encodesInter() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  rm -f "$W"/rs.obu.f*
  local rc=0
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 \
    SVTAV1_HIER_LEVELS=0 SVTAV1_FRAME_SHIFT=3 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>"$W/err" || rc=$?
  if [ "$rc" -ne 0 ]; then
    if grep -q "panicked at" "$W/err"; then
      fail=$((fail+1))
      failed+=("$label PANIC: $(grep -m1 -A1 'panicked at' "$W/err" | tail -1 | cut -c1-90)")
    else
      fail=$((fail+1)); failed+=("$label [did not encode both frames, rc=$rc]")
    fi
    return
  fi
  if [ ! -s "$W/rs.obu.f0" ] || [ ! -s "$W/rs.obu.f1" ]; then
    fail=$((fail+1)); failed+=("$label [exit 0 but a frame is missing]"); return
  fi
  pass=$((pass+1))
}

# The INTER-frame sibling of fhVideoKey: asserts every FRAME-HEADER field of
# the port's frame 1 equals C's frame 1.
#
# It codes a genuine inter frame, which the public API now accepts (it refused
# inter frames (docs/WORKING-ON-THIS.md §6/§7b) — the tile is not ported, so
# the STREAM is measurable rather than correct, and only the header is being
# asserted here.
#
# The `--index 1` walk is not a jump: fh_fields.py replays frames 0..1 to
# maintain the decoder's RefOrderHint[], which skip_mode_params() reads.
fhInterFrame() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  rm -f "$W"/c.obu.pts* "$W"/rs.obu.f* "$W"/rs.obu "$W"/c.obu
  local rc=0
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 \
    SVTAV1_HIER_LEVELS=0 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1 || rc=$?
  # rc 3 is the REFUSAL, which is exactly the regression this cell guards: the
  # frame must ENCODE. It is a failure here, unlike in fhVideoKey.
  if [ "$rc" -ne 0 ]; then
    fail=$((fail+1)); failed+=("$label [port did not encode frame 1, rc=$rc]"); return
  fi
  if ! SVT_FRAMES=2 SVT_INTRA_PERIOD=-1 SVT_HIER_LEVELS=0 SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if [ ! -e "$W/c.obu.pts1" ] || [ ! -e "$W/rs.obu.f1" ]; then
    fail=$((fail+1)); failed+=("$label [frame 1 missing on one side]"); return
  fi
  local out
  if ! out=$(python3 "$HERE/fh_fields.py" --index 1 "$W/c.obu" "$W/rs.obu" 2>&1); then
    fail=$((fail+1)); failed+=("$label [fh_fields.py could not walk the header]"); return
  fi
  if ! printf '%s\n' "$out" | grep -q '^show_existing_frame'; then
    fail=$((fail+1)); failed+=("$label [fh_fields.py emitted no fields]"); return
  fi
  if printf '%s\n' "$out" | grep -qE 'DIFFERS|field counts differ'; then
    fail=$((fail+1))
    failed+=("$label [first diverging FH field: $(printf '%s\n' "$out" | grep -m1 'DIFFERS' | sed 's/  */ /g')]")
  else
    pass=$((pass+1))
  fi
}

# ratioVideoKey <label> <content> <w> <h> <qp> <preset> <limit_pct>
# The size counterpart of fhVideoKey: asserts the port's VIDEO-mode KEY frame
# is within <limit_pct> of C's byte count.
#
# WEAKER than byteVideoKey on purpose, like ratio() is weaker than byte(): it
# witnesses a PARTITION-SEARCH regression on a cell whose payload is not yet
# byte-identical. A partition ladder taken from the wrong arm of
# `scs->allintra` moves the coded tree and therefore the size, so the size is
# the only handle available until the payload closes. Promote to byteVideoKey
# the moment it does; do not leave the weaker assertion in place after that.
#
# Deterministic on both sides — the limits below are NOT noise bands, they are
# chosen to sit between the measured before and after of one specific fix, and
# each cell's comment states both numbers.
ratioVideoKey() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 lim=$7
  rm -f "$W"/c.obu.pts* "$W"/rs.obu.f*
  local rc=0
  SVTAV1_FRAMES=2 SVTAV1_INTRA_PERIOD=64 SVTAV1_HIER_LEVELS=0 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1 || rc=$?
  if [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
    fail=$((fail+1)); failed+=("$label [port failed to encode, rc=$rc]"); return
  fi
  if ! SVT_FRAMES=2 SVT_INTRA_PERIOD=-1 SVT_HIER_LEVELS=0 SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if [ ! -s "$W/c.obu.pts0" ] || [ ! -s "$W/rs.obu.f0" ]; then
    fail=$((fail+1)); failed+=("$label [frame 0 missing or empty on one side]"); return
  fi
  local cb pb pct
  cb=$(wc -c <"$W/c.obu.pts0"|tr -d ' '); pb=$(wc -c <"$W/rs.obu.f0"|tr -d ' ')
  pct=$(python3 -c "print(abs(100.0*($pb-$cb)/$cb))")
  if python3 -c "import sys; sys.exit(0 if $pct <= $lim else 1)"; then
    pass=$((pass+1))
  else
    fail=$((fail+1)); failed+=("$label [C=${cb}B port=${pb}B, ${pct}% off, limit ${lim}%]")
  fi
}

need_file() { [ -f "$1" ] || { skip=$((skip+1)); skipped+=("$2 — $1 absent"); return 1; }; }

echo "== regression spot-check: one cell per fixed bug =="

# ---------------------------------------------------------------------------
# 2026-08-06 — LOOP RESTORATION applied over the ALIGNED extent while the RU
# grid was counted on the TRUE one (issue #11). C sizes the grid
# (svt_av1_alloc_restoration_struct) and walks the units
# (svt_av1_loop_restoration_filter_frame, svt_av1_loop_restoration_save_boundary_lines)
# off ONE whole_frame_rect(&cm->frm_size, ..), and cm->frm_size is the
# pre-8-alignment size (pcs.c:1337). The port passed the aligned w/h to the
# apply + boundary-save while the search used the true dims, so wherever the
# 8-alignment crosses a count_units_in_tile(256, ..) boundary the walk visited
# more units than the grid holds. MEASURED before: `gradient 383x512 q40 p6`
# panicked "restoration.rs:985: index out of bounds: the len is 2 but the index
# is 2" (true 383 -> 1 horizontal unit, aligned 384 -> 2), at bd8 AND bd10;
# `gradient 766x128` the same on CHROMA (ceil(766/2)=383 vs 768/2=384), len 1
# index 1. After: byte-identical to C. Reported on 5 real renditions
# (1914x2560, 2048x1660, 2297x3072, 766x1024, 383x512), 115 of 34,200 cells.
byte "lr-align-cross-383x512-bd8"  gradient 383 512 40 6 8
byte "lr-align-cross-383x512-bd10" gradient 383 512 40 6 10
byte "lr-align-cross-chroma-766"   gradient 766 128 40 6 8

# Issue #17: mainline VQ key-frame sharpness was incorrectly fork-gated.
# Before: gradient72x88/q40/p8 produced 289 B in both encoders but different
# streams; tune=1 matched C. The enabled tune=0 cell must match C as well.
SVTAV1_TUNE=0 SVT_TUNE=0 byte tune0-mainline-sharpness gradient 72 88 40 8 8

# Issue #17 forced screen classifications. Before SCM0 screen/p6: 204 B
# versus C 482 B; SCM1 gradient/p6 and /p8: same sizes (279/289 B) but
# different bytes. Force all six classes and retain the actual tool preset.
SVTAV1_SCM=0 SVT_SCM=0 byte scm0-screen-p6 screen 72 88 40 6 8
SVTAV1_SCM=1 SVT_SCM=1 byte scm1-gradient-p6 gradient 72 88 40 6 8
SVTAV1_SCM=1 SVT_SCM=1 byte scm1-gradient-p8 gradient 72 88 40 8 8

# ---------------------------------------------------------------------------
# 2026-08-03 — bd10 PALETTE was gated out of the mode-decision funnel entirely.
# 12801d936. The port coded ZERO palette blocks at 10 bits where C codes
# hundreds. MEASURED before: screen 128x128 q32 p0 -> C 327B, port 664B (2.03x);
# p6 -> C 453B, port 1110B (2.45x). After: byte-identical.
byte "bd10-palette-p0"        screen 128 128 32 0 10
byte "bd10-palette-p6"        screen 128 128 32 6 10

# 2026-08-03 — palette COLOUR LITERALS were written 8 bits wide at bd10, on both
# the writer (entropy_coding.c:4369) and the RD cost (rd_cost.c:600). 12801d936.
# An arithmetic-decoder desync on the first 10-bit palette block; covered by the
# cells above (they cannot pass with a wrong literal width) plus a low qp where
# more colours are coded.
byte "bd10-palette-colors-q5" screen 128 128 5  2 10

# 2026-08-03 — bd10 INTRABC gated out of the funnel. 89b9c18ce. The frame header
# signalled allow_intrabc=1 while every block coded use_intrabc=0. MEASURED on
# the gb82-sc corpus: mean size delta vs C +23.58% -> +0.42%; terminal p2
# +75.2% -> -1.2%. Needs the real corpus: synthetic content NEVER codes an
# IntraBC block (measured 0 at every preset), so no synthetic cell can guard it.
# NOT a byte cell: this fix was a SIZE-parity win, not byte-identity. MEASURED
# terminal p2 bd10: before C=7611B port=13338B (+75.25%); after port=7517B
# (-1.24%) and still DIFFERS, because the #71 palette/IBC decision band is open
# at that preset. A 5% limit fails loudly if IntraBC is ever gated out again
# (which would put it back near +75%) without demanding a byte-identity the fix
# never delivered.
if need_file "$SCREEN_DIR/terminal.png" "bd10-intrabc"; then
  ratio "bd10-intrabc-terminal-p2" "crop:$SCREEN_DIR/terminal.png" 512 512 20 2 10 5
fi

# 2026-08-03 — CDEF screen-content qp-strength arm unported. 4be53b11c.
# svt_pick_cdef_from_qp has three arms (enc_cdef.c:837-844); the port only had
# the intra one and took it unconditionally. Reachable at preset 7 exactly
# (use_qp_strength needs cdef_search_level 10 = M7+, screen detection dies at
# M8+). MEASURED: with the arm's flag forced false, 10 of 12 preset-7 screen
# cells FAIL at an IDENTICAL byte count — the strengths are fixed-width header
# fields, so only a byte compare can see it.
byte "cdef-screen-arm-p7-q20" screen 128 128 20 7
byte "cdef-screen-arm-p7-q48" screen 64  64  48 7

# 2026-08-03 — intrabc_hash `usize` UNDERFLOW, two OOB panics on the PUBLIC API.
# 2b8a6e251. C computes `x_end = pic_width - block_size + 1` SIGNED
# (hash_motion.c:195-196, :222-223) so a picture smaller than the hash block
# yields an empty loop; `usize` wrapped to ~2^64 and indexed off the end.
# MEASURED: 32x32 screen at preset 0 panicked "len is 1024 but the index is
# 1024" and then "index 2048". Needs SCREEN content — gradient never arms the
# screen tools, which is exactly why the panic-freedom gate missed it.
noPanic "intrabc-hash-underflow-32"  screen 32 32 20 0
noPanic "intrabc-hash-underflow-48"  screen 48 48 45 1
noPanic "intrabc-hash-underflow-16"  screen 16 16 20 0

# 2026-08-03 — cropped-TX RD distortion: frame_geom::cropped_tx_dims existed
# with ZERO call sites for a month. dde88dbf6. Boundary blocks were priced over
# the whole transform block instead of the in-frame part. MEASURED: with the
# crop reverted these three straddle cells diverge (C 114/154/99B vs port
# 119/157/103B); with it, byte-identical.
byte "cropped-tx-80x88"  gradient 80  88 55 6
byte "cropped-tx-104x88" gradient 104 88 55 6
byte "cropped-tx-72x88"  gradient 72  88 55 6

# 2026-08-03 — end_tx_depth frame-boundary rule (product_coding_loop.c:6710-6717)
# unported: a leaf straddling the aligned edge was searched at tx depth 1 where
# C pins 0. 4eca22119.
#
# DELIBERATELY NO CELL HERE. The rule is live at preset 7 (measured: leaf
# (32,64) 32x32 on an 80x88 frame, txs_active, end_tx_depth would be 1) but it
# is byte-INERT on all 48 partial-SB cells A/B'd — it changes the searched depth
# set without flipping a verdict. Per this file's own rule, a cell that did not
# fail before the fix cannot detect its regression, so adding one would be
# decoration. `gradient 80 88 55 7` in particular DIFFERS with AND without the
# term and would have been a false guard. Tracked in
# docs/arbitrary-dims-port-map.md instead; give it a cell if a witness ever
# appears.

# 2026-08-04 — PROMOTED. `screen 64x64 q63 p1` and `screen 128x128 q63 p1` were
# the #71 palette-over-picking pins (C=64B/port=71B and C=185B/port=193B) and
# this script used to assert they still DIFFER, so that a fix would announce
# itself rather than silently change the envelope. They now byte-match, the
# anti-assertion fired exactly as designed, and the cells are promoted here into
# ordinary regression guards.
#
# Root: the MDS3 ind-uv chroma rewrite rebuilt EVERY candidate's uv fast rate
# with `palette_uv_mode_fac_bits[0][0]`, including luma-palette candidates,
# which C prices with the `[1][0]` row (rd_cost.c:518-520, `use_palette_y` read
# off the REAL candidate). That under-costed a palette candidate's chroma flag.
#
# This is the self-promoting contract completing its full cycle: pinned as
# known-diff -> asserted-differing here -> fix lands -> gate demands promotion ->
# promoted in identity_full_8bit.sh and here. A pin that can never be promoted
# is just a permanent excuse.
byte "sc-q63-p1-64"   screen  64  64 63 1
byte "sc-q63-p1-128"  screen 128 128 63 1

# ---------------------------------------------------------------------------
# Earlier fixes, kept because they are cheap and each once shipped.
#
# 2026-07-18 — palette blocks coded an EXTRA use_filter_intra flag on 4:2:0
# (missing C's `palette_size == 0` gate, mode_decision.c:107): a whole-tile
# arithmetic-decoder desync, 99/1260 streams. Decodability is the assertion.
if [ -n "$AOMDEC" ]; then
  if $LOWPRI "$RUN" screen 128 128 20 2 "$W/dec" >/dev/null 2>&1 &&
     "$AOMDEC" --summary -o /dev/null "$W/dec.obu" >/dev/null 2>&1; then
    pass=$((pass+1))
  else
    fail=$((fail+1)); failed+=("palette-filter-intra-desync [stream did not decode]")
  fi
else
  skip=$((skip+1)); skipped+=("palette-filter-intra-desync — no aomdec (set RS_AOMDEC)")
fi

# 2026-07-13 — intra edge fill used 128 where the decoder replicates edges, and
# dr_prediction_z2 had dx/dy swapped. Edge content at a low qp is the witness.
# 2026-08-04 — palette map tokens were written over the WHOLE block, not the
# part inside the frame. C writes `rows_within_bounds x cols_within_bounds`
# (svt_aom_get_block_dimensions, palette.c:217-245) on BOTH the pack side
# (entropy_coding.c:5083) and the RD side (get_palette_params_rate, :569-580);
# the port passed the full block width/height to both. A straddling palette
# block therefore emitted color-index symbols the decoder never reads ->
# whole-tile desync.
#
# Latent until the edge-aware PD1 walk landed the same day: 64-aligned frames
# have no straddling block, and before that walk a partial SB never reached
# palette at presets 0..5. Enabling it produced three DECODE-FAILs in CI --
# screen 56x56 / 120x120 / 65x257 at q20 p0. Note 65x257 and 56x56 were the
# SAME LENGTH as C's stream while undecodable, which is exactly why these are
# decode cells and not byte cells: byte-parity cannot see this class.
decodes "palette-map-clip-56"   screen  56  56 20 0
decodes "palette-map-clip-120"  screen 120 120 20 0
decodes "palette-map-clip-65"   screen  65 257 20 0

# 2026-08-04 — an out-of-set tx type must cost ZERO in the IntraBC coeff rate.
# C's `{intra,inter}_tx_type_fac_bits` are TX-TYPE-indexed and
# `svt_aom_get_syntax_rate_from_cdf(..., av1_ext_tx_inv[set])`
# (md_rate_estimation.c:225-243) SCATTERS costs into only the types belonging to
# that set, leaving every other entry at its zero init. A query for a type
# outside the row's set therefore reads a literal 0 — not a symbol lookup. This
# port keeps the tables SYMBOL-indexed, so it charged symbol 0's (large) rate
# instead. Only the IntraBC coeff cost can query out-of-set (the type comes from
# the INTER search set while the row read is the INTRA set).
#
# OBSERVED before the fix: gb82-sc graph.png 512x512 q63 p2 was C=252B /
# port=252B — the SAME LENGTH with different bytes from OBU offset 160. At block
# mi(8,80), luma txb (16,0) 16x16 V_DCT, C priced the tx type at 0 for a txb
# cost of 2808 while the port charged 2489 for 5297, flipping the TXT winner to
# DCT_DCT/eob=0 where C codes V_DCT/eob=1. Fixed by 71b90b97e.
#
# Needs the real screen corpus: no synthetic content codes an IntraBC block.
if [ -f "$SCREEN_DIR/graph.png" ]; then
  byte "ibc-outofset-txtype" "crop:$SCREEN_DIR/graph.png" 512 512 63 2
else
  skip=$((skip+1)); skipped+=("ibc-outofset-txtype (no $SCREEN_DIR/graph.png)")
fi

# 2026-09-05 — the gb82-sc IntraBC band (presets 0..4) diverged on 78 of 100
# cells since 2026-07-23 ("RD near-ties"). Three mechanisms, one cell each:
#   * mds3.rs: C clamps an IntraBC candidate's tx-depth search with the
#     INTRA caps (its mode is DC_PRED; product_coding_loop.c:6729-6732),
#     depth 2 at presets 0..3 — the port used the inter cap (depth 1);
#   * commit.rs: C's MD-side txfm-context stamp is the chosen tx dims for
#     every winner (:232-241) — the port stored block dims for skip IBC;
#   * context.rs: C's MD-side context skips the palette CDF update for a
#     non-chroma-reference block (md_rate_estimation.c:760-830) — the chain
#     sim adapted on every luma flag.
# OBSERVED (callcount_realimg_2026-09-04): terminal.png 512^2 q40 p2 port
# 4991B vs C 5003B (first diverging op = the depth-0 txfm_partition flag of
# the 16x16 IBC leaf at mi(12,108)); graph.png 512x480 q40 p2 3087B vs 3098B.
# The terminal cell needs the first two fixes (5000B with only the first);
# the graph cell needs the third (an exact filter-DC/PAETH tie at mi(66,0)
# where C priced the DC candidates' no-palette flag 3 units higher).
if [ -f "$SCREEN_DIR/terminal.png" ] && [ -f "$SCREEN_DIR/graph.png" ]; then
  byte "ibc-txdepth-intra-cap+md-txfm-stamp-terminal-p2" "crop:$SCREEN_DIR/terminal.png" 512 512 40 2
  byte "chain-sim-chroma-gated-palette-graph-512x480-p2" "crop:$SCREEN_DIR/graph.png" 512 480 40 2
else
  skip=$((skip+2)); skipped+=("ibc-txdepth-intra-cap+md-txfm-stamp-terminal-p2 (no gb82-sc)" "chain-sim-chroma-gated-palette-graph-512x480-p2 (no gb82-sc)")
fi

# 2026-08-04 — extended partitions (H4/V4/HA/HB/VA/VB) panicked when a
# STRADDLING node's tail sub-blocks fell outside the aligned frame. Such a node
# is NOT a boundary node (has_rows && has_cols are both true) but its block
# still reaches past the extent, so its last H4/V4 children start outside and
# code nothing. The pack's offset table matched only the full child count and
# `panic!("unsupported partition shape (Horz4, 3)")`.
#
# OBSERVED on a 512x481 luma crop of gb82-sc/graph.png at preset 2 — a PUBLIC
# API panic on legal input, which this project's contract forbids outright.
#
# It survived every gate because the identity harness rejects odd dims for
# `crop:` content ("I420 needs even dims"), so no cell could reach an
# odd-height REAL-content frame. It was found by the IntraBC tier-invariance
# test, which builds its own planes and never goes through that check — a
# reminder that a harness precondition is also a coverage hole.
#
# Asserted here on synthetic content at the same geometry (the panic is in the
# PACK and content-independent once the shape is picked); the real-content
# reproducer lives in the tier gate.
noPanic "h4-straddle-tail-481" gradient 512 481 32 2
noPanic "h4-straddle-tail-200" gradient 256 200 32 2

byte "intra-edge-fill"   diag 64 64 20 6
byte "intra-edge-dr-z2"  diag 128 128 32 4

# 2026-08-13 (issue #15) — the palette SEARCH ran over the whole block on a
# block that straddles the aligned frame edge, where C searches only the
# in-frame part (`svt_aom_get_block_dimensions`' rows/cols_within_bounds,
# palette.c:217-245, consumed at :401-439). The padded rows beyond the picture
# edge voted in the colour histogram, the dominant-colour scan and the k-means
# seed range, so a straddling block got different palette COLOURS than C's.
# The rate side and the pack side already cropped; only the search did not.
#
# OBSERVED: gb82-sc/terminal.png cropped to 96x88 (a 24-tall bottom SB) at
# preset 4 qp 33 was C=523B / port=521B, first differing byte at offset 11.
# The Linux `--wrap` op trace (rust/tools/ctrace-linux) put the first divergent
# symbol at op 4626 of 6299 — inside a 37-bit literal run right after a
# `palette_y_size` CDF — i.e. the palette colour literals, with the partition
# and mode symbols before it all matching. Fixed by cropping the search.
#
# Needs the real screen corpus: synthetic content never codes a palette block.
if [ -f "$SCREEN_DIR/terminal.png" ]; then
  byte "palette-straddle-search-96x88" "crop:$SCREEN_DIR/terminal.png" 96 88 33 4
else
  skip=$((skip+1)); skipped+=("palette-straddle-search-96x88 (no $SCREEN_DIR/terminal.png)")
fi

# 2026-08-14 (issue #15, the last 2 cells) — the MDS3 independent-chroma search
# ran where C SKIPS it. C's gate is `perform_ind_uv_search_last_mds`
# (product_coding_loop.c:1472-1504); its second arm zeroes the intra count when
# `best_inter_cost * inter_vs_intra_cost_th < best_intra_cost * 100`
# (th = 100 at chroma_level 4), and `is_inter` there is
# `is_inter_mode(mode) || use_intrabc` — so a winning IntraBC candidate on
# SCREEN CONTENT makes C skip the search, leave `ind_uv_avail = 0`, and code
# every MDS3 candidate's injected uv-follows-luma chroma. The port had no such
# arm and always ran the search, so its per-luma-mode uv table overrode the
# injected pair with UV_DC.
#
# OBSERVED: gb82-sc/terminal.png cropped to 188x256, both cells the same byte
# count as C and a single chroma-mode field flip in the final tree —
#   p2 q55  772 B, 35 differing bytes from 737: uv=D113/aduv=-1 (C) vs UV_DC,
#           mi=(50,42); C MDS1 best intra 97,762,561 vs best IntraBC 84,376,537
#   p4 q12  2698 B, 319 differing bytes from 2377: UV_CFL_PRED (C) vs UV_DC,
#           mi=(46,46); C MDS1 best intra 163,691 vs best IntraBC 148,994
# Both measured on the C side with the `svt_aom_get_intra_uv_fast_rate`
# interposer (`indavail=0`) + the `svt_aom_full_cost` one (the two minima).
#
# Needs the real screen corpus: only screen content wins an IntraBC candidate.
if [ -f "$SCREEN_DIR/terminal.png" ]; then
  byte "ind-uv-ibc-cost-gate-188x256" "crop:$SCREEN_DIR/terminal.png" 188 256 55 2
else
  skip=$((skip+1)); skipped+=("ind-uv-ibc-cost-gate-188x256 (no $SCREEN_DIR/terminal.png)")
fi

# ---------------------------------------------------------------------------
# 2026-08-27 — MONOCHROME partial SBs at preset 6 coded a PARTITION_NONE
# square at a frame edge. The M6 PD0 keeps NSQ geometry on, so a one-false
# edge node is TESTED (rect edge-shape cost) instead of force-split; the
# funnel arm of `encode_fixed_tree` (4:2:0) turned that leaf into the single
# legal HORZ/VERT rect, the MONO arm did not and coded the full square. The
# pack's debug_assert names it ("PARTITION_NONE leaf at a frame edge (64,0)
# 64x64: has_rows=true has_cols=false — illegal per spec 5.11.4"); a release
# build emitted it. Presets >= 7 (NSQ geometry off -> forced SPLIT) were never
# affected, and 4:2:0 is untouched (byte-neutral by construction). Found by
# zenavif's seam canary. MEASURED before (release, aomdec): 96x80 2852B, 128x80
# 3808B, 200x136 8099B all "Corrupt frame detected"; after: 2525B / 3363B /
# 7877B, all decode (and 96x80 round-trips at 56 dB under rav1d-safe on the
# zenavif side). No C oracle: C v4.2.0 cannot encode mono (see CLAUDE.md
# envelope guard 6), so these are decode cells, not byte cells.
SVTAV1_MONO=1 decodes "mono-partial-sb-p6-96x80"   gradient  96  80 10 6
SVTAV1_MONO=1 decodes "mono-partial-sb-p6-128x80"  gradient 128  80 10 6
SVTAV1_MONO=1 decodes "mono-partial-sb-p6-200x136" gradient 200 136 10 6

# ---------------------------------------------------------------------------
# 2026-08-27 — MONOCHROME straddling edge block WRAPPED its recon into the next
# row (the second half of the fix above). Once the edge leaf is coded as the
# single legal rect, a THIN right edge makes it straddle the aligned width (VERT
# 32x64 at x=192 on aligned-200: 8 in-frame columns); `encode_single_block`
# stored the full width at the aligned stride, so the 24 off-aligned columns
# landed in the NEXT row's columns 0..24 and overwrote the already-committed
# top-left SB's recon — the encoder then predicted the second SB row from
# pixels the decoder never had. Decodability cannot see it (aomdec decodes the
# stream) and byte-parity cannot either (C cannot encode mono), so this cell
# uses the recon oracle: the encoder's FINAL reconstruction must equal the
# decoder's output. Content matters: on the synthetic `gradient` the PD0
# resolves that node to SPLIT and nothing straddles (bytes identical with and
# without the clip), so the cell feeds the (x+y) ramp that makes the rect win.
# MEASURED before the clip (release, this exact cell): 14,720 of 27,200 luma
# bytes differ — encoder recon 56.97 dB vs source, aomdec output 27.89 dB;
# after: byte-equal, 56.97 dB both. 96x80 (32-wide edge, no straddle) is
# byte-equal either way, which is the control that proves the oracle live.
ramp_yuv() { # <w> <h> <path>: 8-bit I420, luma (x+y)*255/(w+h), flat chroma
  python3 - "$1" "$2" "$3" <<'PY'
import sys
w, h, p = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
y = bytes((((x + yy) * 255) // (w + h)) for yy in range(h) for x in range(w))
c = ((w + 1) // 2) * ((h + 1) // 2)
open(p, "wb").write(y + bytes([128]) * (2 * c))
PY
}
# monoReconEq <label> <content> <w> <h> <qp> <preset>
# MONO encode; asserts the port's FINAL reconstruction (SVTAV1_FINAL_RECON, luma
# plane at the true dims) equals aomdec's --rawvideo output byte-for-byte.
monoReconEq() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6
  local dec=${AOMDEC:-$(command -v aomdec || true)}
  if [ -z "$dec" ]; then
    skip=$((skip+1)); skipped+=("$label (no aomdec on PATH; set AOMDEC=)")
    return
  fi
  if ! SVTAV1_MONO=1 SVTAV1_FINAL_RECON="$W/rs.recon" $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label rs-err"); return
  fi
  if ! "$dec" --rawvideo -o "$W/rs.dec.yuv" "$W/rs.obu" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label DECODE-FAIL"); return
  fi
  head -c $((w * h)) "$W/rs.recon" > "$W/rs.recon.y"
  head -c $((w * h)) "$W/rs.dec.yuv" > "$W/rs.dec.y"
  if cmp -s "$W/rs.recon.y" "$W/rs.dec.y"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    failed+=("$label RECON!=DECODE ($(cmp -l "$W/rs.recon.y" "$W/rs.dec.y" | wc -l | tr -d ' ') of $((w * h)) luma bytes differ)")
  fi
}
ramp_yuv 200 136 "$W/ramp_200x136.yuv"
monoReconEq "mono-straddle-wrap-p6-200x136" "raw:$W/ramp_200x136.yuv" 200 136 10 6
ramp_yuv 96 80 "$W/ramp_96x80.yuv"
monoReconEq "mono-straddle-control-p6-96x80" "raw:$W/ramp_96x80.yuv" 96 80 10 6

# ---------------------------------------------------------------------------
# 2026-09-03 — the SEQUENCE HEADER underflowed `frame_width_bits_minus_1` at
# width or height 1. `32 - (1 - 1).leading_zeros()` is 0, so `w_bits - 1` wrapped:
# a release build wrote 15 into that 4-bit field ("16 bits of
# max_frame_width_minus_1 follow") and then wrote ZERO bits of it, shifting
# every following SH field. Spec 5.5.1 reads `f(frame_width_bits_minus_1 + 1)`,
# so the minimum legal encoding of width 1 is `0` plus one zero bit.
#
# OBSERVED BEFORE (release, gradient 1x1 q20 p7): the port emitted 21 bytes and
# dav1d said "Error parsing sequence header / Overrun in OBU bit buffer / No
# data decoded"; aomdec said "Corrupt frame detected: Truncated packet". C
# emitted 21 bytes that decode. AFTER: 24 B on both sides, BYTE-IDENTICAL.
# (The 21 -> 24 is the SH growing the bits it always owed.)
#
# It affected the 4:2:0 path as much as the monochrome one and had been there
# the whole time; nothing reached it because no gate encodes a 1-pixel
# dimension. Found while lifting the mono arbitrary-dims refusal, which made
# these sizes reachable on a second path.
#
# 8x1 / 16x1 / 32x1 / 8x2 are deliberately NOT cells: C SIGBUSes on them
# (docs/SUSPECTED-C-BUGS.md #30), so there is no oracle. 64x1 and 1x64 are the
# one-row/one-column geometries C does survive.
byte "sh-width-bits-1x1"   gradient   1   1 20 7
byte "sh-width-bits-1x8"   gradient   1   8 20 7
byte "sh-width-bits-64x1"  gradient  64   1 20 7
byte "sh-width-bits-1x64"  gradient   1  64 20 7
# CONTROL: 2x2 is the smallest size where the old arithmetic was already right
# (`w_bits` = 1 without the clamp), so it passed before and after. It keeps the
# four cells above from being read as "tiny sizes were simply broken".
byte "sh-width-bits-control-2x2" gradient 2 2 20 7

# ---------------------------------------------------------------------------
# 2026-09-03 — MONOCHROME refused every non-8-aligned dimension outright
# ("monochrome encode requires 8-aligned dims (arbitrary-dims padding is wired
# on the 4:2:0 path only)"), which is the AVIF ALPHA case: an alpha plane is a
# monochrome AV1 image at the picture's own, arbitrary size. `AvifEncoder::
# encode_y8` worked around it by pre-padding to a multiple of 64 while still
# reporting the caller's TRUE size, so the coded frame and the announced frame
# disagreed for every non-64-multiple gray image.
#
# OBSERVED BEFORE (release): `identity_run` exits 3 with
# "REFUSED by the encoder: invalid dimensions 100x100: monochrome encode
# requires 8-aligned dims" — so these cells failed as `rs-err`. AFTER: 100x100
# codes 2090 B, 99x77 1710 B, 250x150 6555 B, every one decoding under BOTH
# aomdec and dav1d with the decoder emitting exactly w*h luma bytes (10,000 /
# 7,623 / 37,500), which is what proves the stream announces the TRUE size and
# not the padded one.
#
# No C oracle exists and never will: C v4.2.0 has no monochrome mode at all
# (`verify_settings` rejects any `encoder_color_format` other than EB_YUV420,
# Globals/enc_settings.c:473). These use the recon oracle, like the mono cells
# above.
# ---------------------------------------------------------------------------
# 2026-09-03 — QP 0 (coded-lossless) on SCREEN CONTENT was refused at EVERY
# preset, with the text "not byte-verified against C so far" — a statement
# about effort, not about the encoder. Measured, the envelope is preset >= 6
# and it is byte-identical to C there (48/48 over {screen, screenrep} x
# {64x64, 128x128, 96x80, 200x136}, tools/lossless_gate.sh), which includes
# `AvifEncoder`'s DEFAULT speed 6 -> preset 7. Lossless AVIF of a screenshot
# was refused at the default setting because nobody had run it.
#
# OBSERVED BEFORE: `identity_run screen 64 64 0 7` exits 3 with "REFUSED by the
# encoder: ... QP 0 (coded-lossless) with screen-content tools". AFTER: 163 B,
# byte-identical to C, lossless under aomdec.
#
# The original lower-preset refusal and its reproducer are replaced below
# after the source-access fix and the 2026-09-07 lossless MD CDF correction.
byte "qp0-screen-p6-64x64"   screen  64 64 0 6
byte "qp0-screen-p7-64x64"   screen  64 64 0 7
byte "qp0-screen-p8-96x80"   screen  96 80 0 8
# 2026-09-07: the fixed-tree walk passed a block-relative source to
# IntraBC's absolute-coordinate search. Without the old guard, screen64 p4
# panicked in get_block_hash_value. Retaining the full plane fixes the
# source contract; all 96 screen/screenrep lossless cells now match C.
# Replace the old p4/p5 refusal witnesses with successful C comparisons.
byte "qp0-screen-fixed-source-p4" screen 64 64 0 4
byte "qp0-screen-context-p5" screenrep 128 128 0 5
# screenrep128 does not enable IntraBC at QP0. The repeated-panel witness
# below selects 320 IntraBC blocks in C; require selected blocks on both sides.
losslessIbc "qp0-screen-copy-p4" screencopy 512 128 0 4

# 2026-09-07 native WHT: initially refused; the guard-only experiment at p9
# produced wrong pixels (2699 B vs C 4527 B). Native lossless now uses four
# 4x4 WHTs with per-transform prediction at all presets.
nativeLossless "native-qp0-gradient-p9" gradient 64 64 0 9
# hbd_mds=0 uses the same 8-bit mode-decision path in C and Rust; the
# re-encode must stay byte-identical as well as decoder/source-exact.
SVT_FORK_HBD_MDS=0 nativeLossless "native-qp0-forced-mds0-p9" gradient 64 64 0 9
# Palette MDS0 accidentally used the u8 lambda, admitting the wrong candidates:
# screen64 p4 was 1285 B vs C 1318 B despite decoding source-exactly.
nativeLossless "native-qp0-screen-p4" screen 64 64 0 4
# A residual-bearing lossless IntraBC block wrote an extra tx-partition bit:
# aomdec rejected native screencopy512x128 p4 with "Invalid intrabc dv";
# 11355 B vs C 11349 B, first extra arithmetic symbol at mi=(18,8).
LOSSLESS_IBC_RESIDUAL=1 SVTAV1_HBD_SRC=1 losslessIbc "native-qp0-ibc-residual-p4" screencopy 512 128 0 4 10
# Variance boost produced a plan even though QP0 cannot signal delta-q.
# The port emitted delta-q and used the per-SB quantizer; aomdec rejected
# both depths. C correctly uses the frame quantizer when delta-q is absent.
SVT_FORK_ENABLE_VARIANCE_BOOST=1 byte "qp0-variance-p7" gradient 64 64 0 7 8
SVT_FORK_ENABLE_VARIANCE_BOOST=1 nativeLossless "native-qp0-variance-p7" gradient 64 64 0 7




# 2026-09-07: lossless low-preset partition search and MD context wiring.
# BEFORE: forced 8x8 leaves give gradient64 p3 2966 B vs C 2973;
# PD0 without PD1 gives 2970. Preset depth pruning gives diag64 p3
# 1391 B vs C 1268. Without lossless MD tx-type CDF adaptation,
# gradient128 p0 gives 9560 B vs C 9567. AFTER: byte-identical in each case.
byte "qp0-partition-refine" gradient 64 64 0 3
byte "qp0-depth-override" diag 64 64 0 3
byte "qp0-md-cdf-chain" gradient 128 128 0 0

# INTER frame 2 — the first frame whose list-0 reference is itself an inter
# frame. These used to pin the frame-2 REFUSAL (`refuses_inter3`), which
# named three mechanisms in turn (INTER-ENCODE-PLAN.md 1z25/1z27/1z28) before
# `a33b987` shipped inter frames and deleted it. Both cells now byte-match C
# on all three frames, so the pin is the strongest one available.
byteInter3 "inter-frame2-byte-g64-p8"  gradient  64  64 32 8
byteInter3 "inter-frame2-byte-d128-p6" diag     128 128 40 6

# The MFMV writeback the frame-2 work wired (docs/INTER-ENCODE-PLAN.md 1z28).
# Two cells because the field's SHAPE differs: 64x64 is one superblock and a
# whole-frame block, 128x128 is four superblocks and a real partition tree, so
# the second one exercises `copy_frame_mvs`'s per-block extents rather than one
# call covering the picture.
mfmvField "inter-mfmv-writeback-g64-p8"  gradient  64  64 32 8
mfmvField "inter-mfmv-writeback-d128-p6" diag     128 128 40 6

ramp_yuv 100 100 "$W/ramp_100x100.yuv"
monoReconEq "mono-arbitrary-dims-p7-100x100" "raw:$W/ramp_100x100.yuv" 100 100 20 7
ramp_yuv 98 78 "$W/ramp_98x78.yuv"
monoReconEq "mono-arbitrary-dims-p7-98x78"   "raw:$W/ramp_98x78.yuv"    98  78 20 7
ramp_yuv 250 150 "$W/ramp_250x150.yuv"
monoReconEq "mono-arbitrary-dims-p8-250x150" "raw:$W/ramp_250x150.yuv" 250 150 20 8
# ODD dimensions, which `monoReconEq` cannot express: its `raw:` loader is an
# I420 harness and refuses an odd .yuv layout. `gradient` is generated at any
# size, so the odd half of the lift is asserted as decodability instead — a
# weaker oracle for a case the recon oracle structurally cannot reach, said out
# loud rather than quietly dropped.
SVTAV1_MONO=1 decodes "mono-arbitrary-dims-odd-p7-99x77"  gradient  99  77 20 7
SVTAV1_MONO=1 decodes "mono-arbitrary-dims-odd-p8-171x33" gradient 171  33 20 8

# ---------------------------------------------------------------------------
# 2026-08-28 — MAINLINE tune-IQ chroma delta-q was emitted in the FORK's
# four-delta form, under a sequence header that signalled
# separate_uv_delta_q = 0. Spec 5.9.12 reads `diff_uv_delta` ONLY when that SH
# bit is 1, so the extra bit (and the two extra V deltas) shifted every
# following bit of the frame header. Latent until the mainline chroma-q
# derivation (rc_crf_cqp.c's `#else` arm) was ported and started producing
# non-zero deltas at tune 3.
#
# OBSERVED BEFORE the fix: `tools/variance_boost_recon.sh` 0 passed / 60
# failed, every cell "DECODE FAILED" (CI run 33220828356); a plain tune-IQ
# 128x128 q40 p6 encode was 1069 B and rejected by aomdec AND dav1d. AFTER:
# 60/60, and the same cell is 1067 B and decodes under both.
#
# The fix is a type, not a branch: `entropy::obu::ChromaQSignal` is `Shared`
# (SH bit 0, one dc/ac pair, no diff_uv_delta) or `Separate` (SH bit 1, the
# fork's four), so a frame header that disagrees with its sequence header no
# longer type-checks.
SVTAV1_TUNE=3 decodes "tuneiq-chromaq-fh-128"    gradient 128 128 40 6
SVTAV1_TUNE=3 decodes "tuneiq-chromaq-fh-64-q20" gradient  64  64 20 6

# ---------------------------------------------------------------------------
# 2026-08-31 — the VIDEO-mode key frame took the ALLINTRA CDEF policy. C picks
# the CDEF policy in two steps that both fork on `scs->allintra`: a
# `cdef_search_level` ladder (allintra enc_mode_config.c:2396, video :2083)
# and then `set_cdef_search_controls` (:891), whose `use_qp_strength` selects
# the qp closed form over the RDO search. The port carried only the allintra
# ladder's RESOLVED candidate sets, flattened per preset and gated on
# `is_single_frame`, so a video key frame fell onto the qp fast path at EVERY
# preset — where C searches at every preset (`is_base ? 5 : 6` at M6..M7,
# 7 above).
#
# OBSERVED BEFORE the fix, `uniform 64x64 q40` frames=2 frame 0: DIFFERS at
# presets 0/3/6/8 at IDENTICAL byte counts (28/28/28/30 B) — the divergence is
# the signalled cdef_y/uv strength inside a same-length header, which is
# exactly the shape a size-based gate cannot see. AFTER: identical at all four.
# On `gradient 64x64 q40 p6` the same fix moved cdef_y_pri 1->0 and
# cdef_y_sec 0->2, matching C, and the first diverging FH field to
# cdef_uv_pri_strength[0].
#
# These are the first VIDEO-mode cells in this gate. They are cheap because
# flat content is where the video arm is already byte-clean; the gradient
# cells still differ in the tile payload for reasons upstream of CDEF, so they
# deliberately are NOT here.
byteVideoKey "video-key-cdef-p0"  uniform 64 64 40 0
byteVideoKey "video-key-cdef-p3"  uniform 64 64 40 3
byteVideoKey "video-key-cdef-p6"  uniform 64 64 40 6
byteVideoKey "video-key-cdef-p8"  uniform 64 64 40 8

# --- video-arm screen-content tool ladders (allow_intrabc), 2026-08-31 ------
# `sc_detect.rs` derived the picture-level screen-content tool levels from C's
# ALLINTRA ladders on EVERY frame; C picks per `scs->allintra` and the intra-BC
# ladders disagree at every preset (docs/ibc-port-map.md, "VIDEO-MODE ARM
# WIRED"). A video-mode key frame therefore signalled the wrong
# `frm_hdr->allow_intrabc`, which also suppresses the LF/CDEF/LR parameter
# blocks — so the header did not just carry a wrong bit, it carried a
# different SHAPE.
#
# OBSERVED BEFORE the fix, frames=2 frame 0 (the video-mode key frame):
#   screen 64x64 q40 p6: first diverging FH field `allow_intrabc` C=1 port=0
#                        (C 92 B, port 143 B; fh walk A=28 B=39 fields)
#   screen 64x64 q40 p8: first diverging FH field
#                        `allow_screen_content_tools` C=1 port=0
#                        (C 114 B, port 697 B)
# AFTER: every frame-header field identical on both, port 138 B / 691 B.
#
# PROMOTED to byteVideoKey 2026-09-01 by the palette-arm chunk below, which
# closed its payload. It was fhVideoKey while the tile still differed by a wide
# margin, with the note "promote it when the payload closes". MEASURED here
# after: C 114 B and the port emits C's 114 B to the byte. (The BEFORE figure
# is not this session's — the comment above this block recorded 697 B and
# `docs/INTER-ENCODE-PLAN.md` §1l recorded 568 B at different points in the
# campaign; either way the payload was ~5x. The 72x88 sibling's before/after
# WAS measured here: 911 B against C's 179, now byte-identical.)
byteVideoKey "video-key-ibc-arm-p8" screen 64 64 40 8

# --- the p6 payload CLOSED, 2026-09-01 (the depth-refinement arm chunk)
# `video-key-ibc-arm-p6` was fhVideoKey with the note above ("Promote both to
# byteVideoKey when it closes"). Wiring C's VIDEO arm of
# `pic_block_based_depth_refinement_level` closed it, so it is promoted here
# rather than left as the weaker assertion.
#
# OBSERVED, screen 64x64 frames=2 frame 0, C 92 B at all three qp:
#   q20: before port 119 B — after BYTE-IDENTICAL
#   q40: before port 118 B — after BYTE-IDENTICAL
#   q55: before port 116 B — after BYTE-IDENTICAL
# ("before" = the same build with `DrCtrls::for_arm` forced to its Allintra
# branch, i.e. the pre-chunk `matches!(preset, 0..=5)` refinement gate.)
#
# These are the FIRST byte-identical video-mode key frames on non-degenerate
# content — `uniform` has been identical since the CDEF arm chunk, but it codes
# 28 B and reaches almost nothing.
byteVideoKey "video-key-dr-arm-screen-p6-q20" screen 64 64 20 6
byteVideoKey "video-key-dr-arm-screen-p6-q40" screen 64 64 40 6
byteVideoKey "video-key-dr-arm-screen-p6-q55" screen 64 64 55 6

# --- video-arm partition ladders (max_block_size + nsq geom/search), 2026-08-31
# `pipeline.rs` flattened C's ALLINTRA arm of three partition ladders into
# inline predicates and ran them on every frame:
#   `preset >= 8 && full_sb`  for `get_max_block_size_allintra` (:7042)
#   `preset <= 6`             for `svt_aom_get_nsq_geom_level_allintra` (:8240)
#   NsqCfg's base table       for `svt_aom_get_nsq_search_level_allintra` (:8363)
# A video-mode frame takes the `_default` twins instead, which disagree at
# every preset — NSQ search is OFF from M4 up on the allintra arm and ON to
# M13 on the video arm; NSQ geometry is OFF above M6 on the allintra arm and
# never off on the video arm. See docs/nsq-port-map.md.
#
# The partial-SB cell is the witness: `nsq_geom_enabled` only changes what a
# ONE-FALSE boundary node does, so a 64-aligned frame cannot see it at all
# (MEASURED: gradient 64x64 q40 is byte-identical before and after at p6/p7/p8).
#
# OBSERVED, gradient 72x88 q40, frames=2 frame 0 (the video-mode key frame):
#   preset 4:  before port 1492 B vs C 1403 B = 6.34% off; after 1398 B = 0.36%
#   preset 5:  before port 1499 B vs C 1485 B = 0.94% off; after 1484 B = 0.07%
#   preset 7:  before port 1502 B vs C 1539 B = 2.40% off; after 1511 B = 1.82%
# Each limit sits between that cell's before and after.
#
# ratioVideoKey and not byteVideoKey because the payload is still open on all
# three (the closest, p5, is 1 byte away but not identical).
#
# THE PRESET-7 CELL MOVED CONTENT, 2026-09-01 (the rate-arm chunk). It was
# `gradient 72 88 40 7`, limit 2.0. Wiring the video arm of rdoq_level /
# rate_est_level / update_cdf_level made that cell VACUOUS: with the partition
# arms forced back to Allintra the port emits 1499 B, and with them wired it
# emits 1499 B — the SAME stream, so no limit can make the cell witness the
# partition wiring any more (measured both ways on the same build; the gradient
# p4/p5 cells above still separate 1492/1398 and 1499/1484 and are untouched).
# Per the anti-vacuity rule in `rust/CLAUDE.md`, a gate that would pass without
# the feature is a defect, so the cell is REPLACED — not re-limited — by one
# that does separate, at a TIGHTER bound:
#   screenrep 72x88 q40 p7, C 2388 B: partition arms Allintra 2414 B = 1.089%
#   off; wired 2386 B = 0.084% off. Limit 0.5 sits between.
#
# PROMOTED to byteVideoKey 2026-09-01 — all three payloads CLOSED by the video
# PD0 chunk (docs/INTER-ENCODE-PLAN.md §1i). The ratio form was the weaker
# assertion while the payload was open; §"ratioVideoKey" above says not to
# leave it in place once the stronger one holds, so it does not.
#
# They still separate the partition arms exactly as the ratio cells did — with
# the arms forced back to Allintra the port emits 1492 / 1499 / 2414 B against
# C's 1403 / 1485 / 2388, so a regression fails on the first byte rather than
# on a percentage.
byteVideoKey "video-key-nsq-arm-p4-72x88" gradient 72 88 40 4
byteVideoKey "video-key-nsq-arm-p5-72x88" gradient 72 88 40 5
byteVideoKey "video-key-nsq-arm-p7-screenrep-72x88" screenrep 72 88 40 7

# --- video-arm RATE ladders (rdoq_level + rate_est_level + update_cdf_level),
# 2026-09-01. `pipeline.rs` ran the ALLINTRA arm of all three on every frame:
#   `quant::rdoq_level_allintra(preset.min(9), coeff_lvl)`  for :9904
#   `FunnelCfg::for_preset`'s baked (coeff_rate_est_lvl, real_coeff_ctx) for :9917
#   `matches!(preset, 0..=6)` as the per-SB CDF-chain gate    for :8534
# The video arm assigns a flat rdoq 1 (to M10), a flat rate_est 1, and keeps
# CDF adaptation ON at M7/M8 where the still arm switches it off. See
# `docs/rate-arm-port-map.md`.
#
# OBSERVED, gradient 72x88 q40 p9, frames=2 frame 0 (the video-mode key frame):
#   before port 1630 B vs C 1589 B = 2.580% off; after 1587 B = 0.126%.
# p9 is the cleanest witness because the eff-mode clamp does not move there
# (allintra M9 == video M9), so the whole delta is the two rate ladders.
#
# STAYS ratioVideoKey, and the attempt to promote it is recorded because the
# measurement is the interesting part. Wiring C's
# `cdef_recon_ctrls.zero_fs_cost_bias` (video `cdef_recon_level` 1 at M9..M10,
# unported on both arms) moved this cell from 1586 B to 1589 B — C's EXACT byte
# COUNT — but the payload is still not byte-identical, so byteVideoKey fails
# here where it passes on the three cells above. Same length, different bytes:
# the ratio cell cannot see that, which is exactly why the promotion was tried.
# Promote it when a byteVideoKey run passes, not when the percentage hits zero.
#
# PROMOTED to byteVideoKey 2026-09-01 — a byteVideoKey run passes, which is the
# bar this note set. Wiring C's `pd0_use_src_samples` on the fixed-tree path
# (docs/INTER-ENCODE-PLAN.md §1l) took it 1587 B -> 1589 B, C's exact stream.
# It still separates on its original fix: with the rate arm forced back to
# Allintra the port emits 1630 B against C's 1589.
byteVideoKey "video-key-rate-arm-p9-72x88" gradient 72 88 40 9

# --- video-arm intra EDGE FILTER + the txs ladder, 2026-09-01.
#
# TWO defects, one root: `FunnelCfg::for_preset` baked `edge_filter = (preset
# == 5)` — C's ALLINTRA derivation of `scs->seq_header.enable_intra_edge_filter`
# (enc_mode_config.c:2815) — and ran it on every frame, while
# `speed_config::seq_tools_video` correctly signalled the bit as 1 at EVERY
# preset (C's `else` arm, :2820). So on a video-mode key frame the SEQUENCE
# HEADER told the decoder to edge-filter and upsample directional predictions
# and the encoder predicted UNFILTERED: an encoder/decoder mismatch, not just
# a parity gap. Both now read one function, `intra_arm::intra_edge_filter`.
#
# The second is `frm_hdr->tx_mode`: the writer emitted a literal
# tx_mode_select = 1 (C's allintra rule, "even when txs_level == 0", :10025),
# where the video arm signals it only while `pcs->txs_level != 0` (:9194) —
# false from preset 10 up, so the port declared TX_MODE_SELECT and then coded
# per-block tx_depth symbols TX_MODE_LARGEST forbids.
#
# OBSERVED, frames=2 frame 0 (the video-mode key frame), before -> after,
# measured on ONE build by forcing each fix off:
#   diag 64x64 q40 p11:     port 203 B vs C 401 = 49.377% off -> 398 B = 0.748%
#   gradient 64x64 q40 p11: FH walk 1 diverging field (tx_mode_select C=0
#                           port=1) -> 0; byte count 961 unchanged either way,
#                           so this cell isolates the header bit.
# The p11 ratio limit 2.0 sits between 49.377 and 0.748.
#
# PROMOTED to byteVideoKey 2026-09-01 (the tx_mode-symbol chunk). The ratio form
# was the weaker assertion while the payload was open; it is now byte-identical
# (C 401 B, port 401 B), and the ratioVideoKey doc above says not to leave the
# weaker one in place once the stronger holds. It still witnesses the original
# bug by a mile: with the edge filter forced back to the allintra rule the port
# emits 203 B against C's 401.
byteVideoKey "video-key-edge-filter-diag-p11" diag 64 64 40 11
#
# THIS CELL EARNED ITS KEEP A SECOND TIME, 2026-09-01. The held
# wip/video-md-arms bundle passed all five ratioVideoKey cells and broke THIS
# one, and nobody had re-run it against the bundle. OBSERVED on the bundle head
# 59458226: first diverging FH field `cdef_uv_pri_strength[0]` C=0 port=15
# (C 1024 B, port 1026 B) where main passes. Its coded tree is EXACT there
# (tree_diff: 7 blocks joined, 0 field flips, 0 C-only / 0 port-only), which is
# what said the divergence is downstream of mode decision: C's
# `cdef_recon_ctrls.zero_fs_cost_bias`, unported on BOTH arms. See
# docs/INTER-ENCODE-PLAN.md §1i.
#
# PROMOTED to byteVideoKey 2026-09-01 (the tx_mode-symbol chunk). The header
# half of `frm_hdr->tx_mode` was fixed on 2026-09-01 and the WALK half was not:
# `encode_block_syntax` gated the per-block `tx_size_cdf` symbol on `is_key`
# (the allintra arm's rule) rather than on the bit the header actually wrote, so
# at video preset >= 10 the port announced TX_MODE_LARGEST and then coded one
# tx_depth symbol per block anyway — a stream a decoder cannot parse.
# OBSERVED on ONE build by forcing the gate back to `is_key` (the RDOQ fix
# below left ON, so this isolates the tx_size symbol):
#   gradient 64x64 q40 p11: port 1025 B vs C 1024 -> BYTE-IDENTICAL
#   diag     64x64 q40 p11: port  403 B vs C  401 -> BYTE-IDENTICAL
# With BOTH of the day's fixes forced off — i.e. `main` — the same two cells
# are 1026 B and 403 B.
byteVideoKey "video-key-txs-arm-tx-mode-p11" gradient 64 64 40 11

# --- the RDOQ plane rate weight, 2026-09-01. `svt_av1_optimize_b`'s rdmult is
# `plane_rd_mult[allintra || rtc][is_inter][plane_type]` (full_loop.c:1085), and
# the port hardcoded the ALLINTRA row (17 luma / 13 chroma). A video-mode frame
# takes index 0, where CHROMA is **20** — so C's RDOQ zeroes chroma coefficients
# the port keeps. Luma (17) is the same on both arms, which is why this shows up
# as a chroma-only divergence.
#
# OBSERVED, gradient 64x64 q40 p6 video, frames=2 frame 0, C 961 B: before
# port 965 B (0.416%), after BYTE-IDENTICAL. The port's four coded 32x32 blocks
# already had C's tree, modes, uv modes, angle deltas and LUMA levels; every
# chroma txb differed (C kept at most one DC coefficient of -1, the port kept
# DC + AC). Measured with the C `svt_aom_txb_estimate_coeff_bits` --wrap
# interposer (SVT_CCOEF_OUT) against the port's SVTAV1_PACKTREE_COEFF dump.
byteVideoKey "video-key-rdoq-plane-rd-mult-p6-64x64" gradient 64 64 40 6

# --- the LIGHT-PD0 boundary SHAPE, 2026-09-01. `pd0.rs` priced a one-false
# boundary node as its fitting PART_H/PART_V rectangle only for the LVL_1
# family; LVL_5 (light PD0, the fixed-tree path at preset >= 9) got the SQUARE
# cost, which prices twice the pixels that fit and therefore loses to SPLIT.
# That could not matter on the ALLINTRA arm — `nsq_geom_level` is 0 above M6,
# so an LVL_5 boundary node force-splits before it is costed — and the VIDEO
# arm never turns NSQ geometry off.
#
# C prices the RECTANGLE, measured directly rather than inferred: the
# `svt_aom_full_cost_pd0` --wrap dump (SVT_PD0COST_OUT) on `gradient 72x88 q40
# p9` video reports `32x64`, `16x32` and `8x16` blocks in the x=64 superblock of
# that 72-wide frame and never a square.
#
# OBSERVED, frames=2 frame 0, before -> after on ONE build:
#   screenrep 72x88 q40 p9:  port 2420 B vs C 2402 = 0.749% -> 2405 B = 0.125%
#   screenrep 72x88 q40 p11: port 2438 B vs C 2418 = 0.827% -> 2422 B = 0.165%
#   gradient  72x88 q40 p9:  0.189% -> 0.126%; p10 0.125% -> 0.063%
# The limit 0.5 sits between 0.749 and 0.125.
#
# NOT uniformly closer in BYTES, and the trees say why: gradient 72x88 q40
# p11..p13 move from ~1.04% to ~1.29% off — while that cell's coded tree goes
# from 9 field flips / 7 port-only blocks to **1 flip / 3 port-only**
# (tools/tree_diff.py against C's CTREE, measured both ways). It is the §1f
# pattern — a worse tree that landed nearer in size — so the cells that witness
# this fix are the ones above, not p11.
#
# PROMOTED to byteVideoKey 2026-09-01 by the chunk below, which closed it. The
# ratio form was the weaker assertion while the payload was open. It still
# witnesses the boundary-shape fix by a wide margin: with `prices_edge_shape()`
# forced back to `is_lvl1_family()` the port emits 2420 B against C's 2402.
byteVideoKey "video-key-lpd0-edge-shape-p9-screenrep" screenrep 72 88 40 9

# --- `pd0_use_src_samples` on the FIXED-TREE path, 2026-09-01. C's video PD0
# predicts each block from the RECON it generates per block
# (`ctx->pd0_use_src_samples = allintra || hbd_md`, enc_mode_config.c:7309;
# product_coding_loop.c:8430); the port's LVL_5 predicted from the SOURCE.
#
# This experiment had been run and REJECTED once — over the light-PD0
# boundary-shape defect fixed just above, which was still splitting every edge
# node underneath it. Re-run over the fixed premise it closes six cells.
#
# OBSERVED, 72x88 q40 video frame 0, before -> after on ONE build each side
# (a 45-cell matrix: 28 -> 34 byte-identical, nothing worse):
#   gradient  p11: port 1613 B vs C 1634 = 1.285% -> BYTE-IDENTICAL
#   screenrep p11: port 2422 B vs C 2418 = 0.165% -> BYTE-IDENTICAL
#   gradient  p10: 0.063% -> BYTE-IDENTICAL; screenrep p10 0.125% -> ditto
# p11 is the cell to keep: it is the one whose byte count moved AWAY from C when
# the boundary shape was fixed (1.040% -> 1.285%) while its tree went from 9
# field flips to 1 — so it is the cell that proves the two chunks belong
# together, and it fails loudly if either is reverted.
byteVideoKey "video-key-pd0-recon-pred-p11-72x88" gradient 72 88 40 11
byteVideoKey "video-key-pd0-recon-pred-p11-screenrep" screenrep 72 88 40 11

# --- the VIDEO arm's PALETTE ladder, 2026-09-01. C has a PAIR of palette
# ladders (`enc_mode_config.c:2056-2075` video vs `:2374-2390` allintra) and
# `sc_detect::derive_sc` ran the ALLINTRA one on both arms, by a PORT-NOTE that
# argued it could not move the frame header. That was true and beside the
# point: it moves the TILE, because `palette_level` is what MD searches with.
#
# The M8 row is the cliff — video asks for level 6, allintra for 0 — so a
# video-mode key frame of screen content coded palette blocks in C and NONE in
# the port. A second defect compounded it: `PaletteCtrls::for_level` carried
# only the allintra-reachable rows {0,2,3,4,5,7}, so even a correctly derived
# level 6 fell through to `enabled: false`. All nine C rows are transcribed now,
# and level 1's `cache_based_centroid_refinement` (palette.c:330) with them —
# reached 74 times per frame at video preset 0, counted with a probe.
#
# OBSERVED, screen 72x88 q40 video frame 0, before -> after:
#   p7: C 168 B, port 190 B (13.095%) -> BYTE-IDENTICAL
#   p8: C 179 B, port 911 B (408.939%) -> BYTE-IDENTICAL
# and screen 64x64 q40 p8, C 114 B port 568 B -> BYTE-IDENTICAL (the cell
# promoted from fhVideoKey above). p8 was by a wide margin the worst video-key
# cell in the campaign.
byteVideoKey "video-key-palette-arm-p7-screen-72x88" screen 72 88 40 7
byteVideoKey "video-key-palette-arm-p8-screen-72x88" screen 72 88 40 8

# --- C's per-arm PRESET CLAMP reaching the deblock ladder, 2026-09-01.
# `svt_av1_enc_set_parameter` rewrites `scs->static_config.enc_mode` ONCE
# (`enc_handle.c:4415-4436`): allintra `> M9 -> M9`, video non-RTC
# `> M11 -> M11`. Every downstream ladder then reads the clamped value. The
# port's dlf derivation read the RAW preset, so at 12/13 it fell into
# `get_dlf_level_default`'s `else` arm (level 0, deblock OFF) where C — seeing
# M11 — takes the `<= ENC_M11` arm and returns 6 on a base picture, i.e.
# `sb_based_dlf` and the by-q closed form.
#
# `loop_filter_level[0]` C=3 port=0 was the FIRST diverging frame-header field
# (`tools/fh_fields.py`), and because a zero level also elides
# `loop_filter_level[2..3]` and `loop_filter_delta_enabled`, the port's frame
# came out exactly ONE byte short — on FIVE content classes at two presets at
# once, which is what said one shared cause rather than ten.
#
# OBSERVED, 72x88 q40 video frame 0, before -> after (all ten cells closed):
#   uniform   p12/p13: C 30 B   port 29 B   -> BYTE-IDENTICAL
#   gradient  p12/p13: C 1634 B port 1633 B -> BYTE-IDENTICAL
#   diag      p12/p13: C 643 B  port 642 B  -> BYTE-IDENTICAL
#   screen    p12/p13: C 1144 B port 1143 B -> BYTE-IDENTICAL
#   screenrep p12/p13: C 2418 B port 2417 B -> BYTE-IDENTICAL
# `uniform` is the cheapest witness (a 30-byte frame that is almost all header)
# and `gradient` the one that also carries a real tile.
byteVideoKey "video-key-dlf-preset-clamp-p12-uniform" uniform 72 88 40 12
byteVideoKey "video-key-dlf-preset-clamp-p13-gradient" gradient 72 88 40 13

# --- `disallow_4x4` is ARM-FORKED at exactly M3, 2026-09-01.
# `svt_aom_get_disallow_4x4_allintra` (`:8181`) keeps 4x4 through M3;
# `svt_aom_get_disallow_4x4_default` (`:8169`) drops it from M3. M0..M2 allow
# 4x4 on both arms and M4+ forbid it on both, so preset 3 is the ONLY cell in
# the preset domain where the arms disagree — and the port carried the allintra
# rule flattened as the literal `preset >= 4`, in three places.
#
# OBSERVED, 72x88 q40 video frame 0, before -> after:
#   diag     p3: C 319 B, port 248 B (22.257%) -> BYTE-IDENTICAL
#                coded tree 22 field flips / 10 port-only blocks -> 0 / 0,
#                every bsize flip C's BLOCK_8X8 against the port's BLOCK_4X4
#   gradient p3: C 1413 B, port 1390 B (1.628%) -> 0.212% (1410 B, tree exact)
# `diag` is the cell to keep: it is the one the fork moves by 22%, and it is
# byte-identical at every OTHER preset both before and after, so a regression
# here can only be this fork.
byteVideoKey "video-key-disallow-4x4-arm-p3-diag" diag 72 88 40 3

# --- PD0_LVL_4 on the REFINEMENT path, 2026-09-01. `set_pic_pd0_lvl_default`
# gives the video arm `MIN(MAX_PD0_LVL, 3 + ldp0_lvl_offset[qp_band])` at M8
# (`enc_mode_config.c:8631`) = level 4 at 240p / CLI qp 40, and PD0's OWN
# `rate_est_level` is then 4 -> `coeff_rate_est_lvl` 2 (`:7358-7366` +
# `set_rate_est_ctrls`). `refined_pd0_model` matched only level 3 and returned
# the allintra PD0_LVL_1 model for everything else, and the call sites passed
# the FRAME's `coeff_rate_est_lvl` rather than PD0's.
#
# CONFIRMED, not inferred, by C's own `SVT_PD0CFG_OUT` dump (the
# `svt_aom_sig_deriv_enc_dec_pd0` --wrap) on `gradient 72x88 q40 p8` video:
#   lvl=4 subres=1 exit_th=0 rate_lvl=2 qpoff=0 fastcoef=2 pred_only=1 d4=1
#
# A SECOND defect underneath it, which the first exposed: the `eob < th ?
# 6000 + eob*500` shortcut's `th = (bwidth*bheight)>>5` takes the TRANSFORM's
# height, and at `mds_subres_step == 1` C rewrites TX_NxN -> TX_NxN/2
# (product_coding_loop.c:4332-4344) BEFORE `txbheight` is read. The port used
# the block height, so an 8x8 under subres got `th = 2` instead of 1 and every
# such block took the 6500 shortcut where C prices the real rate. It could not
# matter before PD0_LVL_4 was wired — `th` is read only at
# `coeff_rate_est_lvl >= 2`, which until now only the allintra M7/M8 rows set,
# and those are PD0_LVL_1 with subres 0.
#
# OBSERVED, 72x88 q40 video frame 0:
#   gradient p8: C 1554 B, port 1528 B (1.673%) -> BYTE-IDENTICAL.
#                Coded tree before: 24 C-only blocks / 0 port-only, C coding
#                8x8 and 16x16 where the port coded 32x32.
#   screenrep p8: byte-identical before AND after, but 2401 B against C's 2390
#                (0.460%) on the INTERMEDIATE build that wired PD0_LVL_4
#                without the `th` fix — so it is the cell that witnesses the
#                second defect specifically. Its PD0 block costs then differed
#                on 83 of 130 blocks against C's `SVT_PD0COST_OUT`; with the
#                fix all 130 agree on dist, ybits, cost and lambda.
# A THIRD cell for the `pic_pred_depth_only` half specifically: the
# depth-refinement ladder forks on `sc_class5` at exactly this preset (level 6
# for screen content, level 10 otherwise), so C's early-exit threshold differs
# between these three cells and a single hardcoded value is wrong on one group
# whichever it takes. CONFIRMED per cell by `SVT_PD0CFG_OUT`:
#   gradient  p8: pred_only=1 exit_th=0    (port th 1000)
#   screenrep p8: pred_only=1 exit_th=0    (port th 1000)
#   screen    p8: pred_only=0 exit_th=900  (port th 900)
# `screen` is byte-identical on both sides of this chunk, so it witnesses the
# fork only in company with the two above — it is here so a future change that
# collapses the branch fails on the group it breaks.
byteVideoKey "video-key-pd0-lvl4-arm-p8-gradient" gradient 72 88 40 8
byteVideoKey "video-key-pd0-lvl4-subres-th-p8-screenrep" screenrep 72 88 40 8
byteVideoKey "video-key-pd0-lvl4-predonly-fork-p8-screen" screen 72 88 40 8

# --- video-arm LOOP-RESTORATION ladders: SGR reachable at last, 2026-09-01 --
#
# `svt_aom_get_sg_filter_level_allintra` is 0 at every representable preset, so
# self-guided restoration was unreachable on the still path and the port never
# had it: a two-way {NONE, WIENER} frame RD, a RestUnit with only WienerInfo,
# no SGRPROJ writer, and a `write_lr_for_sb` that debug_asserted WIENER-only.
# The VIDEO ladder (`_default`, enc_mode_config.c:1402) asks for sg level 3
# through M3, and C then picks RESTORE_SGRPROJ for the frame.
#
# OBSERVED BEFORE the fix, 72x88 q40 video frame 0:
#   gradient p3: C 1413 B, port 1410 B (0.212%). The coded TREE was already
#                exact (116 blocks joined, 0 field flips, 0 port-only
#                geometry); the whole residual was a 22-op BOOL+BOOLEQ prefix
#                C emits and the port did not, and `tools/fh_fields.py` named
#                it in the header: `lr_type[0]` C=3 (= RESTORE_SGRPROJ under
#                the spec's Remap_Lr_Type) against the port's 0.
#   AFTER: byte-identical, `lr_type[0]` 3 on both sides.
#
# The Wiener half of the same ladder moved TOO and must move with it: the video
# arm is level 4 at <= M3 (chroma ON) and level 5 at <= M8 (LUMA-ONLY), where
# the all-intra arm is 3 / 4 / off-above-M6. Reachability positive control
# (SVTAV1_LR_DBG unit counts, gradient 72x88 q40), which matches those rows:
#   video p3: 3 SGR units, 3 Wiener units, 9 finish walks (3 planes x 3 types)
#   video p4/p7/p8: 0 SGR, 1 Wiener (luma only), 2 finish walks
#   still p3: 0 SGR, 3 Wiener   |   still p7: 0 SGR, 0 Wiener
# p4..p8 are byte-identical on BOTH sides of this chunk even though the port
# now runs a level-5 search there that it previously did not run at all — i.e.
# C's own level-5 search picks RESTORE_NONE on this content, which is what
# makes them unfit as cells here (they never failed) and why the existing
# `video-key-pd0-lvl4-*-p8-*` trio is what guards that half.
byteVideoKey "video-key-lr-sgr-arm-p3-gradient" gradient 72 88 40 3

# --- video-arm SPATIAL SSE at MDS1 (SSSE_MDS1), 2026-09-01 -----------------
#
# `svt_aom_sig_deriv_mode_decision_config_allintra` pins
# `spatial_sse_full_loop_level = 3` (SSSE_MDS3, enc_mode_config.c:10010) at
# EVERY preset, so MDS1 had always been a frequency-domain stage here. The
# VIDEO ladder (`:9161-9165`) is `enc_mode <= ENC_M2 ? 1 : 3`, and level 1 is
# SSSE_MDS1 — from MD stage 1 onward the distortion is the SPATIAL SSE of the
# reconstruction against the source (`md_stage_1`, product_coding_loop.c:7025;
# SSSE_MDS1 is the FIRST enum value, definitions.h:886, so the test is
# `level == SSSE_MDS1`).
#
# OBSERVED BEFORE the fix, 72x88 q40 video frame 0:
#   diag p0: C 207 B, port 206 B -> BYTE-IDENTICAL.
# and on the 64-ALIGNED cell the chunk was localized on
# (`gradient 128x128 q40`, four complete superblocks):
#   video p2: C 3257, port 3257 but DIFFERING bytes -> BYTE-IDENTICAL
#   video p0: coded-tree field flips 287 -> 201, `bsize` 2 -> 0, `txd` 5 -> 0,
#             port-only geometry 4 -> 0, and every MDS1 candidate's ydist went
#             from differing to EQUAL against C's SVT_FULLCOST_OUT.
# `gradient 72x88 p0` moved 0.447 % -> 0.522 % in BYTES while its tree got
# much closer — the §1f cancellation pattern — so it is not a cell here.
#
# The 128x128 p2 cell is the one that closed on a geometry with no partial
# superblocks, which is why it is here alongside the 72x88 scoreboard cell.
byteVideoKey "video-key-ssse-mds1-p0-diag"      diag     72  88 40 0
byteVideoKey "video-key-ssse-mds1-p2-gradient"  gradient 128 128 40 2

# --- fixed_partition's SECOND conjunct on the `preset >= 9` gate --------------
# docs/INTER-ENCODE-PLAN.md §1z¹⁰. C `md_ctx->fixed_partition =
# md_ctx->pred_depth_only && md_ctx->md_disallow_nsq_search`
# (enc_dec_process.c:3054). §1z⁗ fixed the second conjunct on the `< 9` gate;
# the `>= 9` gate still spelled it `preset >= 9`, which is only the first term.
#
# It is qp-keyed and that is why nothing witnessed it:
# `get_nsq_search_level_default`'s M8+ base is 19 and the seq-QP offset
# SATURATES TO ZERO (`level + n > 19 ? 0 : ...`), so the NSQ search is OFF at
# qp <= 48 — where the whole existing video-key cell set lives, all at qp 40 —
# and ON from 49 up. `video_key_matrix.sh`'s default is 72x88 q40, so it
# reported p9..p13 IDENTICAL both before and after.
#
# OBSERVED BEFORE the fix, video-mode KEY frame at qp 55 (the whole 64x64
# matrix, `VKM_QP=55 VKM_W=64 VKM_H=64 tools/video_key_matrix.sh`):
#   gradient p9  C 289 B, port 412 B  (+42.6 %)
#   diag     p9  C 168 B, port 171 B
#   diag     p10 C 187 B, port 204 B
#   diag     p11 C 219 B, port 234 B   (p12 and p13 identical to p11)
# AFTER: all six byte-identical; that matrix goes 47/60 -> 53/60 with no cell
# leaving IDENTICAL. Two cells here, one per content class, because the
# gradient one is the large deviation and the diag one is the whole p10..p13
# tail of the same cause.
byteVideoKey "video-key-fixed-partition-p9-q55-gradient"  gradient 64 64 55 9
byteVideoKey "video-key-fixed-partition-p11-q55-diag"     diag     64 64 55 11

# The INTER FRAME HEADER (docs/INTER-ENCODE-PLAN.md §1q + §1r).
#
# BEFORE: `identity_run` exited 3 — the port REFUSED frame 1 at the
# `pipeline.rs` entry guards, so there was no header to compare at all.
# AFTER: frame 1's frame header is byte-identical to C's, all 15 bytes
# (30 02 00 80 00 db 3b 40 00 00 04 04 e0 1c 00), and every field walks equal.
#
# This one cell guards the whole chain at once: the reference structure out of
# `av1_generate_rps_info` (refresh_frame_flags 2, ref_frame_idx
# [0,0,0,0,3,3,3]), `primary_ref_frame` 0, the picture-level tool ladders
# (allow_high_precision_mv / is_filter_switchable / is_motion_mode_switchable /
# use_ref_frame_mvs / allow_warped_motion), and the reference-derived CDEF
# strengths (`update_cdef_filters_on_ref_info`). A wrong value in ANY of them
# shifts or changes a header field.
fhInterFrame "inter-frame-header-gradient-p6" gradient 64 64 40 6

# --- The DLF VIDEO ARM: the port signalled loop_filter_level 0 on EVERY inter
# --- frame, 2026-09-02 (docs/INTER-ENCODE-PLAN.md §1z21). -------------------
#
# `pipeline.rs` derived `dlf_level` through the ported ladder and then threw it
# away for anything but a key frame (`else { LfLevels::default() }`), because
# `deblock.rs` carried both pickers specialized to a KEY frame. 20 of the 40
# residual F1DIFF cells differed FIRST at `loop_filter_level[0]`, C writing
# 8/9/12/16/20/24 against the port's 0.
#
# TWO cells because the ladder takes TWO DIFFERENT PICKERS on this flat GOP,
# and a fix to one says nothing about the other:
#
#   p6 -> dlf_level 3 -> sb_based_dlf 0 -> the full-image path, where
#         `dlf_avg` + `use_ref_avg_y/uv` COPY the reference's levels and no
#         search runs. OBSERVED before: C 12, port 0. After: 12.
#   p8 -> dlf_level 6 -> sb_based_dlf 1 -> the by-q closed form with the INTER
#         slope, gated by `me_based_dlf_skip`'s SEPARATE luma and chroma
#         thresholds. `screen 16x16 q40 p8` is picked because C writes luma 9
#         with chroma 0 there — a single-threshold implementation cannot
#         produce that, and every other p8 cell on this grid is all-on or
#         all-off. OBSERVED before: C 9, port 0. After: 9.
#
# Both are HEADER cells rather than byte cells on purpose: `diag 72x72 q40 p6`
# still diverges inside the TILE (it is one of §1z21's 28 survivors), so a byte
# cell could not witness the header fix at all. `tools/inter_byte_gate.sh`
# carries the twelve cells that went fully byte-identical.
#
# NOT cells, and the reason is the rule at the top of this file: `gradient
# 72x72 q40 p6` (where C's `prev_dlf_dist < 5` arm writes 0 after a frame-0
# level of 8) and every `uniform` p8 cell (where `me_based_dlf_skip` zeroes on
# a mean ME SAD of 0) MATCHED before the fix, because the port wrote 0 there
# too — by accident. They cannot witness it. They are in `inter_byte_gate.sh`
# as PASS cells, which is where a regression in the opposite direction (a copy
# without the shut-off) would show up.
fhInterFrame "inter-dlf-video-arm-refavg-diag-72x72-p6"  diag   72 72 40 6
fhInterFrame "inter-dlf-video-arm-byq-screen-16x16-p8"   screen 16 16 40 8

# --- PD0 descended BELOW min_sq on an inter frame, 2026-09-02. --------------
#
# `Pd0Ctx::pick_q` treated "this node has no d1 shape to cost" as "this node
# must SPLIT". C keeps the two apart: `init_md_scan` (enc_dec_process.c:1457)
# sets `mds->split_flag = (sq_size > min_sq_size)` from the SIZE ALONE, while
# `set_blocks_to_test` (:1404) zeroes `tot_shapes` for a both-false boundary
# node. When both hold, C's node is simply INVALID — no cost, no children,
# `svt_aom_pick_partition_pd0` returns false — and its PARENT's split is
# rejected ("all split quadrants must be valid for split to be selected",
# product_coding_loop.c:10481), so the parent keeps its own shape.
#
# The port force-split instead, and on an INTER frame — where
# `depth_removal_ctrls` raises `min_sq` above 8, which an I-slice never does —
# walked past `min_sq` into a node with no cost:
#
# OBSERVED BEFORE (2-frame low-delay P), frame 1:
#   gradient 168x168 q32 p8    PANIC "leaf must be tested (min_sq <= size <=
#                              max_sq)" at sq_size=8 min_sq=16 abs=(160,160)
#   gradient 104x104 q32 p10   same, abs=(96,96)
#   gradient 552x552 q32 p13   same, abs=(544,544)
# 14 of the 64 cells of tools/inter_completion_scan.sh — EVERY size congruent
# to 40 mod 64 at preset 8/10/13, because a 40 px SB remainder is the shape
# `dimensions_require_8x8` calls false, which is what lets
# `disallow_below_16x16` arm.
# AFTER: all three encode both frames. Frame 0 is byte-IDENTICAL to the
# pre-fix build at all three (8192 / 3861 / 36016 B), which is the fix's
# byte-neutrality: a KEY frame's `min_sq` is 8, where the old force-split
# reasoning held.
#
# Three cells, one per preset family, because the PD0 block-cost model differs
# (p8 Lvl3, p10/p13 Lvl5) and the crash was reached through both.
encodesInter "inter-pd0-below-minsq-168-p8"  gradient 168 168 32 8
encodesInter "inter-pd0-below-minsq-104-p10" gradient 104 104 32 10
encodesInter "inter-pd0-below-minsq-552-p13" gradient 552 552 32 13

# --- PD0_LVL_6 on a video KEY frame, 2026-09-02. -----------------------------
#
# `part_arm::video_pd0_params` took the IDENTITY on an I_SLICE, on the reading
# that `pd0_detector` "gates every one of its tests on slice_type != I_SLICE".
# Tests 2-4, yes. Test 1, no: `enc_dec_process.c:2413` is gated ON
# `slice_type == I_SLICE` (or `transition_present`) and demotes `PD0_LVL_6`,
# because VERY_LIGHT_PD0 does INTER compensation only. C's closing
# `assert(IMPLIES(I_SLICE, pd0_level < PD0_LVL_6))` (:2517) holds BECAUSE of
# that demote — and `pd0.rs`'s `video_pd0_mode` carried a doc comment asserting
# the opposite, that "the video ladder never assigns a level whose pd0_level is
# PD0_LVL_6".  It does: `set_pic_pd0_lvl_default`'s M9..M10 row hands out
# `lpd0_lvl` 7 (= `PD0_LVL_6`) for a base picture above the 360p class with
# NORMAL coefficients, which at CLI qp 32 is `MIN(8, 5 + 2)`.
#
# OBSERVED BEFORE, video mode (frames=2), frame 0 — the KEY frame, an ordinary
# still-image configuration:
#   gradient 568x568 q32 p10:  PANIC, rc=101, ZERO frames written
#     "video pic_pd0_lvl 7 selects a PD0 level this port has no block cost for"
#   same at 576, 1024 and 2048 square — 4 of the 64 cells of
#   tools/inter_completion_scan.sh, and every size at or above the boundary.
# AFTER: frame 0 is byte-identical to C at 45 385 B (568), 45 600 B (576).
#
# 560 vs 568 is the class boundary itself (560^2 = 313 600 is R360p, 568^2 =
# 322 624 is R480p) and 560 was already clean, so the pair is the minimal
# separation of the two ladder rows. Both cells are here because a fix that
# demoted unconditionally would keep 568 green and break 560's `lpd0_lvl` 6.
byteVideoKey "video-key-pd0-lvl6-demote-568-p10" gradient 568 568 32 10
byteVideoKey "video-key-pd0-lvl6-boundary-560-p10" gradient 560 560 32 10

# ---------------------------------------------------------------------------
# 2026-09-02 (issue #18) — bd10 INTRA PREDICTION crossed TILE boundaries, so a
# multi-tile 10-bit encode reconstructed differently in the decoder than in the
# encoder. AV1 forces a multi-tile grid once the frame passes MAX_TILE_AREA
# (4096*2304 = 9,437,184 px of SB-aligned area) or MAX_TILE_WIDTH (4096 px), so
# an AVIF caller that never asked for a tile still got two above ~9.44 MP —
# which is why this presented as an "8-12 MP size cliff" (issue #18 measured
# mean SSIMULACRA2 -57.05 at 3000x4000 q90 where the 8-bit control read 86.57).
#
# TWO sites, one per preset band, both now tile-scoped:
#   * preset <= 8: `predict_unit_hbd`'s non-directional arm called
#     `extract_neighbors_hbd`, whose availability was frame-absolute.
#   * preset >= 9: `bd10_reencode_{luma,chroma}_node` hardcoded
#     `TileMi::whole_frame`.
#
# OBSERVED before the fix (encoder FINAL 10-bit recon vs aomdec, the oracle
# below): gradient 4160x64 q20 p6 = 65,054 of 399,360 samples differ, first at
# Y r0 c2122 (tile-column boundary 33 SB * 64 = 2112); gradient 256x256 q20
# with 2 tile rows = 24,169 differ at p6 and 49,606 at p9/p10/p13. bd8 is
# IDENTICAL at every one of those tilings, and 4096x64 (one SB column fewer, so
# a single tile) is identical at bd10 — those are the controls below.
#
# NOT byte cells: byte-parity against C cannot see this class at all (both
# encoders being wrong the same way stays green), and the bd10 x tiles axis has
# a separate, still-open C divergence in the eff-M9 partition search
# (docs/coverage-combos-map.md). The oracle is the reference DECODER.
#
# bd10ReconEq <label> <content> <w> <h> <qp> <preset> <rows_log2> <cols_log2>
# bd10 4:2:0 encode; asserts the port's FINAL 10-bit reconstruction
# (SVTAV1_FINAL_RECON, u16 LE Y|U|V at the true dims) equals aomdec's
# --rawvideo output byte-for-byte.
bd10ReconEq() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 rl=${7:-0} cl=${8:-0}
  local dec=${AOMDEC:-$(command -v aomdec || true)}
  if [ -z "$dec" ]; then
    skip=$((skip+1)); skipped+=("$label (no aomdec on PATH; set AOMDEC=)")
    return
  fi
  if ! SVTAV1_BD=10 SVTAV1_HBD_SRC=1 SVTAV1_TILE_ROWS_LOG2="$rl" \
       SVTAV1_TILE_COLS_LOG2="$cl" SVTAV1_FINAL_RECON="$W/rs.recon" \
       $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label rs-err"); return
  fi
  if ! "$dec" --rawvideo -o "$W/rs.dec.yuv" "$W/rs.obu" >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label DECODE-FAIL"); return
  fi
  # (Y + 2 chroma) samples, 2 bytes each. Even dims only, so chroma is w/2*h/2.
  local nbytes=$(( (w * h + 2 * (w / 2) * (h / 2)) * 2 ))
  head -c "$nbytes" "$W/rs.recon"  > "$W/rs.recon.f"
  head -c "$nbytes" "$W/rs.dec.yuv" > "$W/rs.dec.f"
  if cmp -s "$W/rs.recon.f" "$W/rs.dec.f"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    failed+=("$label RECON!=DECODE ($(cmp -l "$W/rs.recon.f" "$W/rs.dec.f" | wc -l | tr -d ' ') of $nbytes bytes differ)")
  fi
}
# M9 IQ can select a palette leaf on native 10-bit input. The former
# tree guard refused the frame before the level pass could use the source.
palette_pass=$pass
SVT_FORK_TUNE=3 SVTAV1_PACKTREE="$W/m9-palette.tree" \
  bd10ReconEq "bd10-m9-iq-palette" screen 64 64 8 9
if [ "$pass" -gt "$palette_pass" ] && ! grep -q ' pal=[1-9]' "$W/m9-palette.tree"; then
  pass=$((pass-1)); fail=$((fail+1)); failed+=("bd10-m9-iq-palette no selected palette")
fi

# FORCED multi-tile at requested (0,0) — the product path (AvifEncoder never
# requests tiles). sb_cols 65 > max_tile_width_sb 64 => 2 tile columns at
# 0.27 MP.
bd10ReconEq "bd10-tile-intra-forcedcols-4160x64-p6" gradient 4160 64 20 6 0 0
# The re-encode arm (preset >= 9) on the tile-ROW axis.
bd10ReconEq "bd10-tile-intra-rows-256x256-p9"       gradient  256 256 20 9 1 0
bd10ReconEq "bd10-tile-intra-rows-256x256-p6"       gradient  256 256 20 6 1 0
# CONTROL: one SB column narrower => a SINGLE tile. Was always correct and must
# stay correct; without it the three cells above could pass for the wrong reason.
bd10ReconEq "bd10-tile-intra-control-4096x64-p6"    gradient 4096  64 20 6 0 0

# 2026-09-02 (issue #18, ROUND 2) — the same class in the DIRECTIONAL predictor,
# which the cells above could not reach. `intra_edge::dr_predict_hbd` derived
# `have_top`/`have_left` from the FRAME and `right_available`/`bottom_available`
# against `mi_cols`/`mi_rows`, ignoring all four `g.tile` fields its u8 twin
# `dr_predict` honours — so a DrGeom carrying the correct tile was handed in and
# discarded.
#
# WHY THE FIRST ROUND MISSED IT, measured at 256x256 with 2 tile rows, bd10:
# presets 0/2/3/4/5 differ from aomdec on gradient AND diag at every qp in
# {6,12,20,40} (12,480-24,901 of 98,304), while presets 6/7/8/9 read clean and
# `uniform` reads clean everywhere. The first round's cells were preset 6 and 9
# ONLY — the two that pass. `dr_predict_hbd` is reached only when a DIRECTIONAL
# leaf wins, and that is the preset band where the intra candidate set still
# offers one. AvifEncoder speed 4 -> preset 4 and quality 90 -> qp 6, dead
# centre of the failing band; the reported cell was 3000x4000 there
# (6,468,452 of 18,000,000 samples wrong, first Y r2048 = the 32-SB tile-row
# boundary; clean after).
#
# `diag` is the content the harness documents for this predictor
# (identity_run/content.rs: "D45/D135/... that gradient never selects. Used to verify
# the bd10 directional re-encode (dr_predict_hbd)").
bd10ReconEq "bd10-tile-dir-rows-256x256-p2-diag"  diag     256 256  6 2 1 0
bd10ReconEq "bd10-tile-dir-rows-256x256-p4"       gradient 256 256 12 4 1 0
bd10ReconEq "bd10-tile-dir-forcedcols-4160x64-p2" diag    4160  64 12 2 0 0
# CONTROL for the band: identical cells at a SINGLE tile. Keeps the three above
# from passing for "low preset is just broken" reasons, and stops a fix that
# merely disabled directional prediction at bd10 from looking green.
bd10ReconEq "bd10-tile-dir-control-256x256-p2"    diag     256 256  6 2 0 0
bd10ReconEq "bd10-tile-dir-control-256x256-p4"    gradient 256 256 12 4 0 0

# ---------------------------------------------------------------------------
# Film grain (2026-09-07): zero-noise chroma reached C's NaN conversion.
# Before: both 128x128 streams were 153B but AR shift/coefficients differed.
# After: exact C bytes, including ar_coeff_shift=6 and chroma correlation=-128.
SVT_GRAIN_STRENGTH=25 SVT_GRAIN_APPLY=1 byte "grain-zero-chroma-cast" grain 128 128 40 10 8
# Before: 70x66 denoise/apply emitted 154B vs C156B: the SB source repadded
# from the true edge and overwrote C's denoised mi-grid padding. After: 156B exact.
SVT_GRAIN_STRENGTH=25 SVT_GRAIN_APPLY=1 byte "grain-denoised-edge-padding" grain 70 66 40 10 8

# 2026-09-07 — partial cached chroma copied across destination rows (656
# unfiltered bytes wrong at 65x67), and odd native chroma filtered with floor
# bounds (277 post-filter bytes wrong at 65x65). These exact animation witnesses
# also run directly against aomdec, without requiring the AVIF container tools.
# Superres 65x65 / denominator 9 / preset 7 / quality 5 differed first at
# byte 5214. Normative chroma filtering must precede output upscaling too.
# Monochrome low-preset edges: formerly refused; without the guard the
# directional neighbor builder asserted on spare SB storage (16384 % 72 = 40).
# The square edge search and bounded neighbor canvas now decode exactly.
# Public research wrapper formerly rejected the valid 65x67 input before
# encoding. This witness verifies rounded-up chroma and independent decoding.
# Pristine reference: diag64 QP48 p0 formerly used hybrid SAD (71B),
# differing from pristine variance (72B). Pins both sources and depths.
# Zen intra-edge UV ownership: before the fix, 128x128 bd8 q20/two rows
# differed from decoded recon at byte17397; the 36-cell off/on matrix now passes.
for witness in zen_intra_edges_at_partial_frames_and_tiles zen_research_intra_edges_match_decoder pristine_and_hybrid_chroma_reference_matches_c research_wrapper_partial_frame_matches_decoder cached_chroma_at_partial_right_edge native_odd_chroma_filter_bounds superresolution_odd_chroma_reconstruction monochrome_low_presets_partial_blocks native_monochrome_low_presets_match_decoder lossless_monochrome_matches_source native_lossless_matches_source lossless_quantization_options_match_source; do
  if AOMDEC="$AOMDEC" cargo test -p zenav1-svt --test odd_frame_recon "$witness" -- --exact >"$W/$witness.log" 2>&1; then
    pass=$((pass+1))
  else
    fail=$((fail+1)); failed+=("$witness [decoder reconstruction]")
    cat "$W/$witness.log"
  fi
done

# Shared input/grain support checks and explicit refusal of the legacy streaming
# scaffold. Both regressions also run in the workspace nextest gate.
if cargo test -p zenav1-svt --test still_policy support_query_matches_real_grain_mono_and_reference_refusals -- --exact >"$W/still-support-query.log" 2>&1; then
  pass=$((pass+1))
else
  fail=$((fail+1)); failed+=("still-support-query [API agreement]")
  cat "$W/still-support-query.log"
fi
if cargo test -p zenav1-svt --lib tests::unsupported_streaming_api_never_accepts_or_counts_frames -- --exact >"$W/streaming-refusal.log" 2>&1; then
  pass=$((pass+1))
else
  fail=$((fail+1)); failed+=("streaming-refusal [false acceptance]")
  cat "$W/streaming-refusal.log"
fi

# Partial right-edge chroma formerly wrapped into the next source row.
# The same source also exposed omission of partial quadrants from SB128's
# PD0 depth limits: p1 tested larger blocks than C. Exact measured input is
# retained so this gate does not depend on corpus availability or conversion.
# Before / C bytes: q10p1 9524/9542, q30p4 2842/2842 (different payload),
# q30p5 2906/2907. All three now match the pinned C reference byte-for-byte.
if python3 - "$HERE/fixtures" "$W/partial-chroma.yuv" <<'PYCHROMA'
import gzip, hashlib, json, sys
from pathlib import Path
root = Path(sys.argv[1])
data = gzip.decompress((root / 'partial-chroma-376x512.i420.gz').read_bytes())
meta = json.loads((root / 'partial-chroma-376x512.json').read_text())
assert len(data) == meta['bytes']
assert hashlib.sha256(data).hexdigest() == meta['input_sha256']
Path(sys.argv[2]).write_bytes(data)
PYCHROMA
then
  byte "partial-chroma-source-stride-p4" "raw:$W/partial-chroma.yuv" 376 512 30 4 8
  byte "partial-chroma-source-stride-p5" "raw:$W/partial-chroma.yuv" 376 512 30 5 8
  byte "partial-sb128-depth-limits-p1" "raw:$W/partial-chroma.yuv" 376 512 10 1 8
  # 2026-09-17 — the four deferred native-10 cells (deferred-native10-parity
  # .json, "open-parity-divergence") closed byte-identical. Two root causes,
  # both u8-proxies where C reads real u16 data at hbd_md: (1) the CfL
  # complexity detector compared (src8<<2) vs u16 preds and computed RAW u16
  # variance, while C's vf_hbd_10 kernel pre-scales sum/sse to the 8-bit
  # domain — a ~16x over-fire that evaluated CfL where C skipped it;
  # (2) the NSQ skip_sub quadrant gate scored u8 recon distances while C's
  # calc_scr_to_recon_dist_per_quadrant runs svt_full_distortion_kernel16_bits
  # on the u16 source vs u16 cand_bf->recon — u8-domain distances fell under
  # quad_deviation_th and skipped split tests C ran. Native low bits now
  # survive end-to-end (SVTAV1_HBD_SRC=1 generates nonzero low bits).
  # Before: 11462/11718/2831/11913 port bytes vs C 11465/11752/2827/11913.
  SVTAV1_HBD_SRC=1 byte "partial-chroma-native10-p1-q10" "raw:$W/partial-chroma.yuv" 376 512 10 1 10
  SVTAV1_HBD_SRC=1 byte "partial-chroma-native10-p4-q10" "raw:$W/partial-chroma.yuv" 376 512 10 4 10
  SVTAV1_HBD_SRC=1 byte "partial-chroma-native10-p4-q30" "raw:$W/partial-chroma.yuv" 376 512 30 4 10
  SVTAV1_HBD_SRC=1 byte "partial-chroma-native10-p5-q10" "raw:$W/partial-chroma.yuv" 376 512 10 5 10
else
  fail=$((fail+1)); failed+=("partial-chroma fixture integrity")
fi

# 2026-09-08 — research -1 bypassed the full partition-search path because
# its live dispatch matched only 0..=5. Before: Rust 299B / C 283B, different
# reconstruction and restoration. After extending the gate to -1..=5:
# 283B and all 2690 tile operations identical (myzskwqo).
byte "research-full-partition-dispatch" gradient 64 64 40 -1 8
# The native 10-bit cost builders separately retained the normal frame lambda
# weight: Rust 265B / C 277B at this cell. Carrying the signed preset through
# leaf, partition and re-encode costs makes it 277B byte-identical (smqxvntu).
byte "research-native10-lambda-weight" gradient 64 64 40 -1 10
# 2026-09-08 — VertA/B children used PART_NONE directional availability in
# whole-block and transform-overlay prediction. The changed partition at
# mi=(36,4) of the first cell left identical pixels but different adaptation,
# then changed the following SB. Before: 6516/6480 and 3334/3349 Rust/C bytes.
# After parent-partition wiring: byte/op exact (zplqukkq).
byte "research-vertical-asym-neighbors" gradient 192 192 12 -1 8
byte "research-sb128-asym-neighbors" gradient 512 512 48 -1 8
# 2026-09-08 — native10 IBC searched 8-bit pixels (correct) but also priced
# vectors with the 8-bit lambda (wrong: C uses full_lambda_md[hbd_md]). The
# first differing DV at (128,96) changed later TX choices. Before: Rust537B /
# C540B. After native-depth errorperbit:540B /18355 ops exact (vlsuktxv).
byte "native10-ibc-vector-lambda" screen 256 256 48 -1 10

# ---------------------------------------------------------------------------
# 2026-09-25 — hierarchical LD + GM: the (list0, ref0) reference plane for
# `svt_aom_global_motion_estimation`'s search was resolved to `pa_ref` (the
# PREVIOUS frame) instead of `ref_pa_pic_ptr_array[0][0]`, which under a
# hierarchical ref structure is a DIFFERENT picture. On the scroll cell C
# warps a far ref (pic_sad 1879552) and accepts its translation model while
# the port warped the near one (pic_sad 1072640) and rejected the same fit —
# `wmtype=1` on C, `wmtype=0` on the port, plus a `identiy_exit` cascade that
# skipped list1 entirely. Byte-parity here also guards the AUTO hierarchical
# resolution (SVTAV1_HIER_LEVELS unset on both sides -> hl3) and the mds0
# level-1 arm, since M4 non-base is where all three live.
scroll_yuv() { # <w> <h> <frames> <shift> <path>: 8-bit I420, texture scrolled
  python3 - "$1" "$2" "$3" "$4" "$5" <<'PY'
import sys
w, h, n, sh, p = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
out = bytearray()
for f in range(n):
    y = bytearray(w * h)
    for r in range(h):
        for c in range(w):
            src = max(0, c - f * sh)
            y[r * w + c] = ((src * 3) ^ ((r * 5) & 0x3F)) & 0x7F
    out += y + bytes([128]) * (w * h // 2)
open(p, "wb").write(out)
PY
}
# byteLdHier <label> <content> <w> <h> <qp> <preset> <frames>
# UNSET hierarchical_levels on both sides — the port's AUTO sentinel and the
# C driver's untouched config both resolve to 3 under low delay — and assert
# the whole multi-frame stream is byte-identical to C's.
byteLdHier() {
  local label=$1 content=$2 w=$3 h=$4 qp=$5 p=$6 n=$7
  rm -f "$W/rs.obu" "$W/c.obu"
  local rc=0
  env -u SVTAV1_HIER_LEVELS SVTAV1_FRAMES=$n SVTAV1_INTRA_PERIOD=64 \
    $LOWPRI "$RUN" "$content" "$w" "$h" "$qp" "$p" "$W/rs" >/dev/null 2>"$W/err" || rc=$?
  if grep -q "panicked at" "$W/err"; then
    fail=$((fail+1)); failed+=("$label PANICKED: $(grep -m1 'panicked at' "$W/err" | sed 's/.*panicked at //')"); return
  fi
  if [ "$rc" -ne 0 ]; then
    fail=$((fail+1)); failed+=("$label [port failed to encode $n frames, rc=$rc]"); return
  fi
  if ! env -u SVT_HIER_LEVELS SVT_FRAMES=$n SVT_PRED_STRUCT=1 \
       SVT_TRACE_OUT=/dev/null $LOWPRI "$CT" "$w" "$h" "$qp" "$p" \
       "$W/rs.yuv" "$W/c.obu" 8 >/dev/null 2>&1; then
    fail=$((fail+1)); failed+=("$label [C oracle failed]"); return
  fi
  if cmp -s "$W/c.obu" "$W/rs.obu"; then
    pass=$((pass+1))
  else
    fail=$((fail+1))
    failed+=("$label [stream: C=$(wc -c <"$W/c.obu"|tr -d ' ')B port=$(wc -c <"$W/rs.obu"|tr -d ' ')B]")
  fi
}
scroll_yuv 256 256 5 3 "$W/scroll_256.yuv"
byteLdHier "gm-ref-plane-hier-ld-auto-p4" "rawseq:$W/scroll_256.yuv" 256 256 40 4 5
byteLdHier "gm-ref-plane-hier-ld-auto-p5" "rawseq:$W/scroll_256.yuv" 256 256 40 5 5

total=$((pass + fail))
echo
echo "regression spot-check: $pass / $total"
if ((skip)); then
  echo "  SKIPPED (corpus/tool absent — these cells guarded NOTHING this run):"
  printf '    %s\n' "${skipped[@]}"
  # The CALLER decides whether a partial run is acceptable, never this
  # script: a skip fails unless SPOT_ALLOW_SKIP=1 says so out loud.
  if [ "${SPOT_ALLOW_SKIP:-0}" != 1 ]; then
    echo "  FAILING: $skip cell(s) skipped; set SPOT_ALLOW_SKIP=1 to accept a partial run"
    fail=$((fail + skip))
  fi
fi
if ((fail)); then
  echo "  FAILED:"
  printf '    %s\n' "${failed[@]}"
  echo
  echo "  Each line above names the bug it is guarding. Read the comment beside"
  echo "  that cell in this script for the original failure and its fix commit."
fi
((fail == 0))
