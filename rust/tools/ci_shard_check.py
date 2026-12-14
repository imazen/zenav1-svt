#!/usr/bin/env python3
"""Static guard for the sharded `gates` job in .github/workflows/rust-gates.yml.

The gates job is split across a `shard` matrix, and every gate step selects its
shard with `if: matrix.shard == N`. That mechanism has one catastrophic failure
mode: if the matrix is removed, or a step is guarded for a shard that is not in
the matrix, the `if` is simply FALSE and the step is SKIPPED -- and a job whose
steps all skip reports SUCCESS. CI would go green while running no gates at all.

This check makes that impossible to land silently. It asserts:
  1. the gates job declares a shard matrix;
  2. every step after the setup block carries exactly one shard guard;
  3. every guard names a shard that is actually in the matrix;
  4. every shard in the matrix owns at least one gate;
  5. every gate guard also says `!cancelled()`, so a red gate does not skip
     the gates after it (a step's default `if` is `success()`; from
     2026-09-25 to 2026-09-26 a red obmc_gate silently switched off the
     rest of shard 3, 24 steps);
  6. the guarded steps partition the gate set -- union == all, no overlap;
  7. `bd10_video_selfcheck_gate.sh` invocations partition the full
     `(256x256, -1..13) | (128x128, -1..5)` grid with zero duplicates and
     zero missing pairs.

Run: python3 rust/tools/ci_shard_check.py [--check]
Exits non-zero with a specific diagnosis on any violation.
"""
from __future__ import annotations
import re, shlex, sys, pathlib

try:
    import yaml
except ImportError:
    sys.exit("ci_shard_check: PyYAML required (pip install pyyaml)")

WF = pathlib.Path(__file__).resolve().parents[2] / ".github" / "workflows" / "rust-gates.yml"
# Steps before this index are shared setup (checkout, toolchain, caches, oracles)
# and MUST run in every shard, so they carry no shard guard.
GATE_START = 13  # -3 2026-11-26: dropped redundant oracles-cache steps (in-tree live oracles)
EXPECTED_BD10_GRID: set[tuple[str, int]] = (
    {("256x256", p) for p in range(-1, 14)}
    | {("128x128", p) for p in range(-1, 6)}
)
DEFAULT_VSG_SIZE = "256x256"
DEFAULT_VSG_PRESETS = "-1 0 1 2 3 4 5 6 7 8 9 10 11 12 13"
SHARD_GUARD_RE = re.compile(
    r"^\$\{\{\s*!cancelled\(\)\s*&&\s*matrix\.shard\s*==\s*(\d+)\s*\}\}$"
)
ENV_ASSIGN_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
BD10_GATE_CMD = "./tools/bd10_video_selfcheck_gate.sh"
BD10_GATE_NAME = "bd10_video_selfcheck_gate.sh"


def _join_shell_continuations(script: str) -> list[str]:
    lines: list[str] = []
    buf: list[str] = []
    for raw in script.splitlines():
        stripped = raw.rstrip()
        if stripped.endswith("\\"):
            buf.append(stripped[:-1])
        else:
            buf.append(raw)
            lines.append(" ".join(buf))
            buf = []
    if buf:
        lines.append(" ".join(buf))
    return lines


def _extract_bd10_invocations(
    step: dict,
    workflow_env: dict | None = None,
    job_env: dict | None = None,
) -> list[tuple[str, list[int]]]:
    """Return [(VSG_SIZE, [presets...])] for each bd10_video_selfcheck_gate.sh call in step."""
    run_script = step.get("run")
    if not isinstance(run_script, str):
        return []
    step_env: dict[str, str] = {}
    for mapping in (workflow_env, job_env, step.get("env")):
        if mapping:
            step_env.update(
                {str(k): "" if v is None else str(v) for k, v in mapping.items()}
            )
    name = step.get("name") or step.get("uses") or "<unnamed>"
    out: list[tuple[str, list[int]]] = []
    bare_vsg_frames: str | None = None
    for line in _join_shell_continuations(run_script):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        lexer = shlex.shlex(line, posix=True, punctuation_chars=True)
        lexer.whitespace_split = True
        tokens = list(lexer)
        if any(BD10_GATE_NAME in t for t in tokens):
            bad_toks = [t for t in tokens if t and set(t) <= set("();<>|&")]
            if bad_toks:
                raise ValueError(
                    f"step {name!r}: compound shell token(s) {bad_toks!r} not allowed with {BD10_GATE_NAME} in {line!r}"
                )
        seg_start = 0
        for idx, tok in enumerate([*tokens, ";"]):
            if tok not in (";", "&&", "||", "|"):
                continue
            seg = tokens[seg_start:idx]
            seg_start = idx + 1
            if not seg:
                continue
            if seg[0] == "export":
                for assign in seg[1:]:
                    if BD10_GATE_NAME in assign:
                        raise ValueError(
                            f"step {name!r}: unexpected {BD10_GATE_NAME} in export {assign!r}"
                        )
                    if ENV_ASSIGN_RE.match(assign):
                        k, _, v = assign.partition("=")
                        step_env[k] = v
                continue
            cmd_idx = next(
                (i for i, t in enumerate(seg) if not ENV_ASSIGN_RE.match(t)),
                None,
            )
            if cmd_idx is None:
                for assign in seg:
                    if BD10_GATE_NAME in assign:
                        raise ValueError(
                            f"step {name!r}: unexpected {BD10_GATE_NAME} in assignment {assign!r}"
                        )
                    k, _, v = assign.partition("=")
                    if k == "VSG_FRAMES":
                        bare_vsg_frames = v
                continue
            cmd = seg[cmd_idx]
            if cmd == BD10_GATE_CMD:
                if any(
                    BD10_GATE_NAME in t for i, t in enumerate(seg) if i != cmd_idx
                ):
                    raise ValueError(
                        f"step {name!r}: {BD10_GATE_NAME} appears in non-leading position in {seg!r}"
                    )
                env = dict(step_env)
                for assign in seg[:cmd_idx]:
                    k, _, v = assign.partition("=")
                    env[k] = v
                frames = env.get("VSG_FRAMES")
                for label, val in (("VSG_FRAMES", frames), ("VSG_FRAMES", bare_vsg_frames)):
                    if val is not None and val != "8":
                        raise ValueError(
                            f"step {name!r}: {label}={val!r} is not allowed (must be unset or '8')"
                        )
                size = env.get("VSG_SIZE", DEFAULT_VSG_SIZE)
                presets_raw = env.get("VSG_PRESETS", DEFAULT_VSG_PRESETS)
                try:
                    presets = [int(p) for p in presets_raw.split()]
                except ValueError as e:
                    raise ValueError(
                        f"step {name!r}: invalid VSG_PRESETS={presets_raw!r}: {e}"
                    ) from e
                if not presets:
                    raise ValueError(f"step {name!r}: empty VSG_PRESETS")
                out.append((size, presets))
            elif any(BD10_GATE_NAME in t for t in seg):
                raise ValueError(
                    f"step {name!r}: {BD10_GATE_NAME} must be leading command {BD10_GATE_CMD!r} (got {seg!r})"
                )
    return out


def check_bd10_video_selfcheck_split(
    steps: list[dict],
    workflow_env: dict | None = None,
    job_env: dict | None = None,
) -> bool:
    """Assert bd10_video_selfcheck_gate.sh steps form an exact partition of the 22-cell grid."""
    seen: dict[tuple[str, int], list[str]] = {}
    invocations = 0
    for s in steps:
        name = s.get("name") or s.get("uses") or "<unnamed>"
        try:
            calls = _extract_bd10_invocations(
                s, workflow_env=workflow_env, job_env=job_env
            )
        except ValueError as e:
            print(f"ci_shard_check: {e}", file=sys.stderr)
            return False
        for size, presets in calls:
            invocations += 1
            for p in presets:
                seen.setdefault((size, p), []).append(name)

    if invocations == 0:
        print("ci_shard_check: no step invokes bd10_video_selfcheck_gate.sh", file=sys.stderr)
        return False

    dups = {pair: owners for pair, owners in seen.items() if len(owners) > 1}
    unexpected = sorted(set(seen) - EXPECTED_BD10_GRID)
    missing = sorted(EXPECTED_BD10_GRID - set(seen))
    if dups or unexpected or missing:
        print("ci_shard_check: bd10_video_selfcheck_gate.sh grid mismatch:", file=sys.stderr)
        if dups:
            print(f"  duplicate pairs ({len(dups)}): {sorted(dups.items())}", file=sys.stderr)
        if unexpected:
            print(f"  unexpected pairs ({len(unexpected)}): {unexpected}", file=sys.stderr)
        if missing:
            print(f"  missing pairs ({len(missing)}): {missing}", file=sys.stderr)
        return False
    return True

def main() -> int:
    if not WF.is_file():
        print(f"ci_shard_check: missing {WF}", file=sys.stderr)
        return 2
    doc = yaml.safe_load(WF.read_text())
    job = doc.get("jobs", {}).get("gates")
    if job is None:
        print("ci_shard_check: no `gates` job", file=sys.stderr)
        return 1

    matrix = (job.get("strategy") or {}).get("matrix") or {}
    shards = matrix.get("shard")
    if not shards:
        print("ci_shard_check: the `gates` job declares NO shard matrix, but its "
              "steps are guarded on `matrix.shard`. Every guard would evaluate "
              "false, every gate would SKIP, and the job would still report "
              "success. Restore `strategy.matrix.shard`.", file=sys.stderr)
        return 1
    shards = [int(s) for s in shards]

    steps = job.get("steps") or []
    setup, gates = steps[:GATE_START], steps[GATE_START:]

    bad = []
    for s in setup:
        cond = s.get("if")
        if isinstance(cond, str) and "matrix.shard" in cond:
            bad.append(s.get("name") or s.get("uses"))
    if bad:
        print(f"ci_shard_check: setup steps must run in EVERY shard but are "
              f"shard-guarded: {bad}", file=sys.stderr)
        return 1

    owned: dict[int, list[str]] = {n: [] for n in shards}
    unguarded = []
    for s in gates:
        name = s.get("name") or s.get("uses") or "<unnamed>"
        cond = s.get("if")
        m = SHARD_GUARD_RE.match(cond) if isinstance(cond, str) else None
        if m is None:
            unguarded.append((name, cond))
            continue
        n = int(m.group(1))
        if n not in owned:
            print(f"ci_shard_check: step {name!r} is guarded for shard {n}, which "
                  f"is NOT in the matrix {shards}. It would never run.", file=sys.stderr)
            return 1
        owned[n].append(name)

    if unguarded:
        print("ci_shard_check: these gate steps do not match canonical shard guard "
              "`${{ !cancelled() && matrix.shard == N }}`, so they would run in "
              "EVERY shard or, with a malformed condition, in none:", file=sys.stderr)
        for name, cond in unguarded:
            print(f"    {name!r}  if={cond!r}", file=sys.stderr)
        return 1

    empty = [n for n, v in owned.items() if not v]
    if empty:
        print(f"ci_shard_check: shards {empty} own no gates -- they burn a runner "
              f"doing only setup. Rebalance or shrink the matrix.", file=sys.stderr)
        return 1

    total = sum(len(v) for v in owned.values())
    if total != len(gates):
        print(f"ci_shard_check: partition is not exact: {total} guarded vs "
              f"{len(gates)} gate steps.", file=sys.stderr)
        return 1

    no_cancel = [s.get("name", "?") for s in gates
                 if "!cancelled()" not in str(s.get("if", ""))]
    if no_cancel:
        print("ci_shard_check: these gate steps lack `!cancelled()` in their `if`, so "
              "an earlier red gate would silently skip them: " + ", ".join(no_cancel),
              file=sys.stderr)
        return 1
    if not check_bd10_video_selfcheck_split(
        steps, workflow_env=doc.get("env"), job_env=job.get("env")
    ):
        return 1
    print(f"ci_shard_check: OK — {len(gates)} gate steps partitioned across "
          f"shards {shards}: " + ", ".join(f"{n}:{len(owned[n])}" for n in shards))
    return 0

if __name__ == "__main__":
    sys.exit(main())
