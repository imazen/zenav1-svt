#!/usr/bin/env python3
"""Diagnostic & pin-progress runner for the SVT-AV1-HDR v4.3.1 ("Ratchet") still grid.

Usage:
  tools/ratchet_still_diag.py                      # full 288-cell ratchet still grid summary
  tools/ratchet_still_diag.py --bd 8 --preset 2    # filtered subset via OSG_* overrides
  tools/ratchet_still_diag.py --gate               # fail if any pinned IDENTICAL cell regressed
  tools/ratchet_still_diag.py --inspect gradient 64 64 20 2 8
"""
import argparse
import csv
import os
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
RS_ROOT = HERE.parent
PINS_PATH = RS_ROOT / "tools" / "pins" / "still_grid.ratchet.tsv"


def run_inspect(content: str, w: int, h: int, qp: int, preset: int, bd: int) -> int:
    with tempfile.TemporaryDirectory(prefix="rsd_", dir=os.environ.get("TMPDIR")) as td:
        td_path = Path(td)
        env = dict(os.environ)
        env["SVT_ORACLE"] = "ratchet"
        env["SVT_TRACE_OUT"] = "/dev/null"
        env["SVTAV1_BD"] = str(bd)
        if bd > 8:
            env["SVTAV1_HBD_SRC"] = "1"
        rs = td_path / "rs"
        c_obu = td_path / "c.obu"
        r1 = subprocess.run(
            [str(HERE / "identity_run"), content, str(w), str(h), str(qp), str(preset), str(rs)],
            env=env,
            capture_output=True,
            text=True,
        )
        if r1.returncode != 0:
            print(f"REFUSED/ERROR identity_run rc={r1.returncode}:\n{r1.stderr.strip()}")
            return 1
        r2 = subprocess.run(
            [
                str(HERE / "capture_c_trace" / "capture_c_trace"),
                str(w),
                str(h),
                str(qp),
                str(preset),
                f"{rs}.yuv",
                str(c_obu),
                str(bd),
            ],
            env=env,
            capture_output=True,
            text=True,
        )
        if r2.returncode != 0:
            print(f"ERROR capture_c_trace rc={r2.returncode}:\n{r2.stderr.strip()}")
            return 2
        rs_b = Path(f"{rs}.obu").read_bytes()
        c_b = c_obu.read_bytes()
        if rs_b == c_b:
            print(f"IDENTICAL: {content} {w}x{h} qp={qp} p={preset} bd={bd} ({len(rs_b)} B)")
            return 0
        print(f"DIFFERS: {content} {w}x{h} qp={qp} p={preset} bd={bd} C={len(c_b)}B Rust={len(rs_b)}B")
        fh = subprocess.run(
            [sys.executable, str(HERE / "fh_fields.py"), str(c_obu), f"{rs}.obu"],
            capture_output=True,
            text=True,
        )
        diff_lines = [l for l in fh.stdout.splitlines() if "DIFFERS" in l or "C!=" in l]
        print(f"fh_fields diff lines ({len(diff_lines)}):")
        for l in diff_lines[:20]:
            print(" ", l)
        return 1


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bd", help="space-separated bit depths, e.g. '8' or '8 10'")
    ap.add_argument("--preset", help="space-separated presets, e.g. '2 4'")
    ap.add_argument("--size", help="space-separated sizes, e.g. '64 128'")
    ap.add_argument("--qp", help="space-separated QPs, e.g. '20 45'")
    ap.add_argument("--jobs", default=os.environ.get("OSG_JOBS", "4"))
    ap.add_argument("--gate", action="store_true", help="exit 1 on any regressed/error cell vs ratchet pin")
    ap.add_argument("--inspect", nargs=6, metavar=("CONTENT", "W", "H", "QP", "PRESET", "BD"))
    args = ap.parse_args()

    if args.inspect:
        c, w, h, qp, p, bd = args.inspect
        return run_inspect(c, int(w), int(h), int(qp), int(p), int(bd))

    pins = {}
    with open(PINS_PATH) as f:
        for row in csv.DictReader(f, delimiter="\t"):
            pins[(row["content"], row["size"], row["preset"], row["qp"], row["bd"])] = row["verdict"]

    with tempfile.TemporaryDirectory(prefix="ratchet_diag_", dir=os.environ.get("TMPDIR")) as td:
        out_tsv = Path(td) / "grid.tsv"
        env = dict(os.environ)
        env["OSG_JOBS"] = str(args.jobs)
        if args.bd:
            env["OSG_BDS"] = args.bd
        if args.preset:
            env["OSG_PRESETS"] = args.preset
        if args.size:
            env["OSG_SIZES"] = args.size
        if args.qp:
            env["OSG_QPS"] = args.qp
        subprocess.run([str(HERE / "oracle_still_grid.sh"), "ratchet", str(out_tsv)], env=env, check=True)
        rows = list(csv.DictReader(open(out_tsv), delimiter="\t"))

    by_bucket = defaultdict(Counter)
    stages = Counter()
    promoted, regressed, errs = [], [], []
    for r in rows:
        k = (r["content"], r["size"], r["preset"], r["qp"], r["bd"])
        v = r["verdict"]
        by_bucket[(int(r["bd"]), int(r["preset"]))][v] += 1
        if v != "IDENTICAL":
            stages[r["stage"]] += 1
        pv = pins.get(k)
        if v == "ERROR":
            errs.append(k)
        elif pv == "IDENTICAL" and v != "IDENTICAL":
            regressed.append((k, r["stage"], r["detail"]))
        elif pv == "DIFFERS" and v == "IDENTICAL":
            promoted.append(k)

    ident = sum(1 for r in rows if r["verdict"] == "IDENTICAL")
    print(f"== ratchet still diagnostic: {ident}/{len(rows)} IDENTICAL | promoted={len(promoted)} regressed={len(regressed)} errors={len(errs)} ==")
    for (bd, p) in sorted(by_bucket):
        c = by_bucket[(bd, p)]
        tot = sum(c.values())
        print(f"  bd={bd:<2d} p={p:<2d}: IDENTICAL={c['IDENTICAL']:>2d}/{tot:<2d} DIFFERS={c['DIFFERS']:>2d}")
    if stages:
        print("Non-identical first-divergence stages:", dict(stages.most_common()))
    if promoted:
        print(f"Promoted ({len(promoted)}):", [" ".join(k) for k in promoted[:20]])
    if regressed:
        print(f"REGRESSED ({len(regressed)}):")
        for k, st, dt in regressed[:20]:
            print(" ", " ".join(k), st, dt)
    if args.gate and (regressed or errs):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
