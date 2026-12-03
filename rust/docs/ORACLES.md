# C oracles — which C encoder the port matches, and how to switch

The port claims byte identity against a **named, pinned C build**, never
against "C" in general. Every C-facing tool resolves one oracle name, and
the Rust encoder's `SvtReference` is selected from that same name, so the
two sides cannot silently disagree about the target.

## The registry

`rust/oracles/oracles.tsv` is the single source of truth. Each row gives:
- the oracle's **name**;
- the **source** (a submodule path);
- the pinned **commit**;
- the **cmake flags**;
- the **API** the C driver compiles against (`fork` or `mainline`), and
  the **driver defines** that bridge each C API difference the wrappers
  must handle (`ZEN_ORACLE_MAINLINE_API`, `ZEN_ORACLE_NO_MDS0_DIST_TYPE`,
  `ZEN_ORACLE_MV_BY_VALUE`, each documented where `wrap_recon.c` tests it);
- the Rust **`SvtReference`** it pairs with, and its **HDR mode**.

| name | C source | pairs with (Rust) | status |
|---|---|---|---|
| `mainline-4.3.1` | `reference/svt-av1` @ `462771f87` (upstream tag `v4.3.1`) | `Mainline431` | pristine mainline target (default) |
| `ratchet` | `reference/svt-av1-hdr` @ `421c65909` (SVT-AV1-HDR v4.3.1 "Ratchet", `pgo-build-2026-11-04-421c659`) | `Ratchet` | fork target (`HdrFork`) |

Historically the port also tracked `hybrid-3115*` (`3115c0c1b`), `mainline-4.2.0`
(`9292ec8e3`), and `ghost-robot` (`9dabe3ca`); those rows are retired now that
both live targets sit on `v4.3.1`.

## Switching

```sh
SVT_ORACLE=ratchet tools/capture_c_trace/capture_c_trace ...   # C side
SVT_ORACLE=ratchet target/release/examples/identity_run ...    # Rust side
tools/oracle list                   # names, pins, build state
tools/oracle build ratchet          # ensure submodule build is current
tools/oracle libdir ratchet         # where libSvtAv1Enc.a lives
```

`SVT_ORACLE` unset means `mainline-4.3.1`, and the port defaults to
`Mainline431` to match; `SVT_HDR_MODE=1` maps to `ratchet`. A gate that pins
byte-identity numbers must name its oracle explicitly in its header and its
output, the way refusal strings carry their date.

`just cparity-oracle <name>` builds in `target/oracle-<name>` inside the
checkout. Never point two jj workspaces at one `CARGO_TARGET_DIR`: cargo
names a workspace member's artifacts by its path relative to the workspace
root, so one workspace silently runs the other's binaries (measured
2026-09-26: a "main" Ghost Robot count was the sibling workspace's).

Under a `mainline`-API oracle the driver has no svt-av1-hdr config fields,
so a fork knob such as `SVT_FORK_TX_BIAS` is refused (exit 2), never
ignored. On the Rust side, `SvtReference::validate_hdr_config` refuses the
same knobs for `Mainline431`, and `Ratchet` refuses the mainline mode,
because the fork has none.

Where each oracle stands (measured **2026-12-03**, `Core Ultra 7 265K`). Re-measure a row in
the change that moves it.

| oracle | still grid, 288 cells (`tools/oracle_still_grid.sh`) | function-level C parity (`just cparity-oracle`) | additional still gates |
|---|---|---|---|
| `mainline-4.3.1` | **288/288**; also `identity_full_8bit` 1100/1100, `bd10_photo_gate` 191/191, `bd10_nonflat_gate` 309/309 under `SVT_ORACLE=mainline-4.3.1` | **866/866**, 8 fork-only tests excluded by the caller | — |
| `ratchet` | **288/288** (`tools/still_grid_gate.sh ratchet` in CI shard 1) | **874/874, 0 divergent** (`oracles/divergent/ratchet.txt` empty, checked by `tools/cparity_ratchet.sh` in CI shard 1) | `ratchet_444_still_gate.sh` **14/14**, `ratchet_lossless_still_gate.sh` **40/40**, `hdr_bd10_gate.sh` **64/64** |

## How an oracle is built

Both live oracles (`mainline-4.3.1` in `reference/svt-av1` and `ratchet` in
`reference/svt-av1-hdr`) build directly from their checked-out submodule trees
into `Bin/Release/` and `Bin/ReleaseHdr/` (so `zenav1-svt-cref` and
`tools/capture_c_trace` share the same CMake/Ninja artifacts). Temporary C
instrumentation during debugging is allowed there and must be reverted before
landing, per `AGENTS.md`.

## Bumping a pin

1. Change the commit in `oracles.tsv` and the submodule gitlink, in one change.
2. Run `tools/oracle build <name>`, then the pin gate
   (`just pins`). Port output does
   not depend on the oracle, so it must not move.
3. Re-run every gate that names that oracle. Record the new pass counts in
   the gate headers, with the date and host.
4. `tools/citations.py check --base <old> --to <new> --tsv out.tsv`. Its
   `changed` rows are the Rust functions and the shim copies whose C moved
   on: refresh the shim copies, and review the Rust arms against the new C.
5. `tools/citations.py remap --base <old> --to <new>` rewrites the `moved`
   line numbers; review the diff.

The fork rebases each release. Its tags reuse mainline names (`v4.2.0`
points at the fork's own release), so pin by **commit**, never by branch or
tag. Mirror the pinned fork commits into `imazen/zenav1-svt-c` so a
force-push upstream cannot make a pin unfetchable. That is an open action
in the plan.

The program that uses this is [PLAN-ORACLES-AND-CLEANUP.md](PLAN-ORACLES-AND-CLEANUP.md).
