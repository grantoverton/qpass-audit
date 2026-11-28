---
name: qpass-audit
description: "Run a two-part QPASS continuous improvement audit on any repository (with or without CI): (1) systematic per-domain Pareto discovery hunting bloat, collapsible implicit state machines, duplicated logic, dead code, redundant serialization/allocations/locks, and slow paths across Quality, Performance, Anti-fragility, Speed, and Size; and (2) quantitative before/after gating via qpass init, qpass run, and qpass gate. Use for daily/full audits, codebase slimming or speedup passes, or checking what got slower, bigger, or more fragile."
---

# QPASS Audit

QPASS is a **two-part continuous improvement system** across **Quality**, **Performance**, **Anti-fragility**, **Speed**, and **Size** — working locally on any repository with or without CI:

1. **Part 1 — Discovery Audit (Finding Pareto Improvements):** Hunt per-domain code and architecture waste — bloat, implicit state machines that can be collapsed/simplified, duplicated logic, dead code, redundant serialization/allocations/locks, and slow build or runtime paths — to surface concrete improvements that shrink and speed up the system without regressing quality or anti-fragility.
2. **Part 2 — Quantitative Gate (`qpass init`, `qpass run`, `qpass gate`):** Prove empirically, before and after changes, that at least one axis improves beyond its noise band, zero guarded axes regress beyond their bands, and quality checks pass.

`audit_type` in `qpass.toml` is `software` (`model` and `ui` are reserved and not implemented; the gate never compares runs of two types). See [README.md](../../README.md) and `qpass --help` for full CLI and schema details.

## Tools

- Shell for `qpass` (or `cargo qpass`), plus file read and search tools.
- Fresh read-only subagents for parallel per-domain discovery sweeps when auditing multiple domains/scopes.
- Optional house skills named in `qpass.toml` under `[skills]` (`sweep`, `fix`, `escalate_via`, `lesson`).

## Commands

`--json` prints `qpass.cli.v1`; `--human` prints a concise summary. Global flags `--root <PATH>` and `--offline` apply to any subcommand. `qpass gate` exits `0` pass, `1` fail, `2` cannot judge.

```text
qpass init [--root PATH] [--json | --human]
qpass run [--pass daily|full] [--resume] [--fresh] [--budget-sec N] [--jobs N] [--tokens N] [--offline] [--json | --human]
qpass scope [--json | --human]
qpass measure [--axis AXIS] [--tier N] [--jobs N] [--offline] [--json | --human]
qpass gate --base <run-id>|previous --head <run-id>|latest [--mode audit|build] [--json | --human]
qpass log append --kind finding|metrics
qpass log compact
qpass status [--json | --human]
qpass check-outputs [--json | --human]
qpass route [--facts FILE] [--json | --human]
qpass disprove --id <finding-id> [--json | --human]
qpass replay --candidate <thresholds.toml> [--json | --human]
qpass complain "<sentence>" [--session ID] [--project TAG] [--json | --human]
```

## Workflow

### Part 2a — Initialize & Baseline

1. **Init (if needed).** If the repo has no `qpass.toml`, run `qpass init` to auto-detect the ecosystem and generate a baseline config.
2. **Scope.** Run `qpass scope`. In a `daily` pass, if no scoped files changed since the last completed run and you are not forcing a fresh audit, stop cleanly (it is a no-op).
3. **Baseline run.** Run `qpass run --pass daily` (or `--pass full`). It automatically resumes an unfinished run, safely takes over a stale lock, and checkpoints each step. `qpass gate` needs at least two measured runs to compare before vs. after (locally across runs/branches, or in CI).

### Part 1 — Discovery Audit (Finding Pareto Improvements)

4. **Per-domain sweep.**
   - If `skills.sweep` is set in `qpass.toml`, run those house skills on the triggered scopes (brief each read-only subagent with one checklist focus, the target file list, and the `qpass.finding.v1` schema).
   - Otherwise — and alongside configured sweeps — systematically audit each domain/module in scope for concrete Pareto candidates, prioritizing **smaller Size and faster Speed without regressing Quality or Anti-fragility**:
     - **Bloat & dead code:** unused modules, unreachable branches, redundant compatibility shims, oversized dependencies or build artifacts.
     - **Collapsible implicit state machines:** scattered booleans, ad-hoc phase/flag combinations, or duplicate state tracking that simplify into a single explicit enum or linear flow.
     - **Duplicated logic:** copy-pasted parsers, validators, error mappers, or handlers that can share one helper.
     - **Redundant serialization, allocations & locks:** repeated JSON/TOML parse-serialize roundtrips, avoidable `.clone()`/heap allocations, coarse or nested locks, N+1 I/O or subprocess spawns.
     - **Slow build & runtime paths:** heavy compile-time fan-out (`crate_edges`, `module_edges`, slow incremental rebuild targets) and hot-path bottlenecks.
   - Record concrete candidates via `qpass log append --kind finding` with a reproduction command (`repro`) and predicted per-axis effect (`axes`).
5. **Disprove.** Run `qpass disprove --id <id>` to re-run each finding's reproduction command. Any finding that no longer reproduces is marked refuted rather than chased.
6. **Route.** Run `qpass route`. Apply routine improvements directly; escalate architectural, forbidden-glob, or threshold-sensitive changes through `skills.escalate_via` (or to the repo owner if unset) with predicted effects across all five axes. Never auto-edit gate thresholds or escalation rules.

### Part 2b — Apply & Quantitative Gate

7. **Fix & re-measure.** Apply routine improvements (using `skills.fix` in order if configured, or minimal targeted edits) and run `qpass run --pass daily` (or `--pass full`) to record the post-change measurement row.
8. **Gate.** Run `qpass gate --base previous --head latest` (or `--base <run-id> --head <run-id>` across branches/runs on the same machine).
   - **Audit mode** (default): quality checks must pass, at least one axis must improve beyond its noise band, and no guarded axis may regress beyond its band. A fail or `cannot judge` does not land.
   - **Build mode** (`--mode build`): for feature merges where `report_only_in_build` size metrics intentionally grow; quality checks and all other gating metrics still apply.
9. **Record & verify.** Validate outputs with `qpass check-outputs`. Pass `--tokens` on `qpass run` when tracking token cost.
10. **Close.** Report the verdict, improved/held/regressed metrics, and findings resolved or escalated. If `skills.lesson` is configured and a repeatable rule should catch the pattern, invoke it.

## Never

- Land a regression beyond noise, or a failed quality check.
- Treat an `unmeasured` metric as zero or as a passing measurement.
- Compare runs from different machines (`same_machine` fingerprint mismatch) or different `audit_type`s.
- Auto-apply a promotion, noise-threshold edit, or escalation-rule edit without escalation/replay verification.
