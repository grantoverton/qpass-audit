---
name: qpass-audit
description: Use when running this repo's QPASS audit. Push Quality, Performance, Anti-fragility, Speed, and smaller Size. A change lands only when one axis improves beyond noise, no axis regresses beyond noise, and the quality checks pass. The mechanical work is the qpass command. House-skill names, budgets, and routing live in this repo's qpass.toml. Use for the daily audit, a full audit, "audit what changed", or "what got slower, bigger, or more fragile".
---

# QPASS-audit

A change lands only on measured numbers. The `qpass` binary (or `cargo qpass`) does the measuring, the log, the resume, and the gate. This skill decides what the numbers mean and which other skills to call. It does not restate those skills.

`audit_type` in `qpass.toml` is `software`. `model` and `ui` are reserved and not implemented; the gate never compares runs of two types.

Load a reference only when a step names it. The tool's own README and `qpass --help` are the command reference.

## Tools

A shell for `qpass`. Read and search. One fresh read-only subagent per sweep batch. The skill named by `skills.escalate_via` in `qpass.toml` when a change escalates.

## Commands

`--json` prints `qpass.cli.v1`. The gate exits 0 pass, 1 fail, 2 cannot judge.

```text
qpass init
qpass run --pass daily|full [--resume] [--json]
qpass scope
qpass measure [--axis AXIS] [--tier N]
qpass gate --base <run-id>|previous --head <run-id>|latest [--mode audit|build]
qpass log append --kind finding|metrics
qpass status
qpass check-outputs
qpass route [--facts FILE]
qpass disprove --id <finding-id>
qpass replay --candidate <thresholds.toml>
```

## Steps

1. **Scope.** `qpass scope`. Daily with no changed scope is a no-op; stop.
2. **Run.** `qpass run --pass daily` or `--pass full`. It resumes an unfinished run, takes a stale lock, and checkpoints each step.
3. **Sweep.** Read `qpass.toml` `skills.sweep` and run those skills on the triggered scopes. Brief each subagent with one checklist line, the file list, and the findings schema. Do not paste the other skills into the brief.
4. **Disprove.** `qpass disprove --id <id>` re-runs a reproduction command. A finding that no longer reproduces is refuted.
5. **Route.** `qpass route`. Routine work can be planned and applied. Escalate through `skills.escalate_via`, with the predicted effect on each axis. Never apply a change to the gate or the escalation rules.
6. **Fix routine groups.** Use the skills named in `skills.fix`, in the order listed. Then `qpass gate` (audit mode, the default). A fail or a cannot-judge does not land. After a feature merge, judge it with `qpass gate --base previous --head latest --mode build`: size marked `report_only_in_build` is reported, not judged, and everything else still gates.
7. **Record.** The run already appends findings, metrics, its own wall time, tokens if you passed `--tokens`, and peak memory. `qpass check-outputs` must pass.
8. **Close.** Post the five-line summary. If `skills.lesson` is set and a rule should catch the pattern, use that skill.

## Never

- Land a regression beyond noise, or a failed quality check.
- Treat an unmeasured metric as a number.
- Compare runs from different machines. The gate refuses that.
- Auto-apply a promotion, a threshold edit, or an escalation-rule edit. Those are proposals, or they go to the person named by the escalate path.
