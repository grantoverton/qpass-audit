# QPASS

QPASS is a **standalone Pareto measurement & audit tool (`Quality`, `Performance`, `Anti-fragility`, `Speed`, `Size`) that runs locally on any repository whether CI exists or not**, with optional CI gating.

A change passes the gate only when quality checks pass, at least one axis improves beyond its noise band (or holds in `--mode build`), and no other axis regresses beyond its band.

## Install

From a checkout of this repository:

```text
cargo install --path .
```

That installs two binaries, `qpass` and `cargo-qpass`. `cargo qpass …` and `qpass …` take the same arguments.

`audit_type` in `qpass.toml` names what is audited. `software` is implemented; `model` and `ui` are reserved (a config may name them, its metrics run, and the report notes the type is not implemented). Any other name is refused. Every log row carries its type, and the gate never compares rows of two types: `previous` skips runs of another type, and two named runs of different types cannot be judged.

## Quick start in any repository

```text
cd /path/to/repo
qpass init
qpass run --pass daily
qpass gate --base previous --head latest
```

`qpass init` writes `qpass.toml` (without overwriting an existing one) and ensures `.qpass/` is listed in `.gitignore`. It auto-detects the repository ecosystem:

- `Cargo.toml` → Rust config (`cargo fmt`, `cargo test`, panic scan, source size, TODO shadow scan)
- `pyproject.toml` → Python config (`pytest`, source size, TODO shadow scan)
- `package.json` → Node config (`npm test`, source size, TODO shadow scan)
- `go.mod` → Go config (`go vet`, `go test`, source size, TODO shadow scan)
- `Makefile` → Make config (`make test` when a `test:` target exists, otherwise portable `["true"]`)
- Anything else → generic command config (`source_bytes` plus `["true"]` placeholder)

Add further measures in `qpass.toml`. No Rust edits are required.

```toml
[[metrics]]
id = "startup_s"
axis = "speed"
direction = "lower"
tier = 1
kind = "command"
command = ["my-binary", "--version"]
parse = "wall"
```

Parsers are `exit_ok`, `exit_fail`, `wall`, `rss`, `regex`, `json`, and `artifact_bytes`. `wall`, `rss`, and `artifact_bytes` of a command that exited non-zero are `unmeasured`: a build that stops at its first error is not fast or small. A `regex` with `reduce = "count"` counts matches (findings a tool printed); no match from a failed command is `unmeasured`, not zero. Commands are argv arrays, not a shell. A missing optional tool is `unmeasured` with a reason and the run continues. The gate returns "cannot judge" when a metric the base measured is not measured on the head (a timeout, a crash, a missing tool, a removed metric), when an affected axis has no measured metric, or when the two runs are from different machines.

The config is validated on load. A metric on an axis not declared in `[[axes]]`, a repeated metric id, an unknown native, parser, reduce or fallback, a `[[checks]]` entry that is not a known scan, and a plugin path with no `qpass.toml` are refused immediately. A metric whose scope path does not exist is `unmeasured`.

Scope scans walk the root once: a folder below it that holds its own `.git` (a linked worktree or nested clone) is skipped so its files are not counted twice. `--root` may be relative; it is resolved against the current directory before anything is measured.

Logs, the lock, and `REPORT.md` go in `.qpass/` (override with `paths.out`).

One run per checkout: `qpass run` takes `.qpass/run.lock` with an exclusive create before reading state, so two concurrent starters never corrupt the log. A lock whose process is dead on this host or whose expiry (`budget + lock_grace_sec`) has passed is taken over safely and noted in `state.json`. `qpass measure`, `gate`, `status`, and `log append` take no lock; `log append` adds one line with a single append.

## Commands

Every command prints pretty JSON by default, accepts `--json` for a single-line `qpass.cli.v1` envelope, or accepts `--human` for a concise human-readable summary. The gate exits `0` when the change passes, `1` when it fails, and `2` when it cannot judge (including missing run ids). Other commands exit `0` on success and `1` on a broken run or bad invocation (`complain` exits `2` on an empty sentence).

A run that stops before it finishes (out of budget) exits `1` with `ok: false`; `--resume` continues it, and `--fresh` starts a clean run without inheriting unfinished state. The budget holds inside the measure step too: each command's timeout is the smaller of `command_timeout_sec` and what remains of the budget. Commands stopped or skipped by the budget are `unmeasured` with `run budget exhausted`, and `--resume` re-measures only those.

`qpass gate --base previous --head latest` judges the newest measured run against the measured run before it from the same pass on the same machine. A daily run on unchanged content after a completed run records a no-op row (`--fresh` and unfinished/budget-exceeded prior runs always measure); `latest` skips no-op rows, and passing a no-op run id or `--base latest --head latest` cannot judge and names the measured run or flag to use instead.

```text
qpass init [--json | --human]
qpass run --pass daily|full [--resume] [--fresh] [--budget-sec N] [--jobs N] [--tokens N] [--offline] [--json | --human]
qpass scope [--json | --human]
qpass measure [--axis AXIS] [--tier N] [--json | --human]
qpass gate --base RUN|previous --head RUN|latest [--mode audit|build] [--json | --human]
qpass log append --kind finding|metrics    # one JSON object on stdin
qpass log compact
qpass status [--json | --human]
qpass check-outputs [--json | --human]
qpass route [--facts FILE] [--json | --human]
qpass disprove --id FINDING [--json | --human]
qpass replay --candidate thresholds.toml [--json | --human]
qpass complain "SENTENCE" [--session ID] [--project TAG] [--json | --human]
```

## What is measured

Native, with no extra tools: wall time of a command, peak resident memory of that command, source bytes, file counts, Rust panic/unwrap sites outside tests, TODO/FIXME comments (`//`, `/*`, `*`, `#`), and the size of executables a cargo build produced.

Binary size (`artifact_bytes`) inspects `cargo build --message-format json-render-diagnostics` output and sums only `compiler-artifact` executables whose `target.kind` contains `"bin"` and `profile.test == false`, avoiding test harnesses, examples, and build scripts regardless of `CARGO_TARGET_DIR`.

The Rust lexical scanner strips line comments, nested `/* ... */` block comments (without truncating trailing code on the same line), string/raw-string/byte/c-string literals, char literals (preserving lifetimes), and `#[cfg(test)]` / `#[cfg(all(test, ...))]` items. Test files (`tests/`, `benches/`, `examples/`, `test.rs`, `tests.rs`, `test_helpers.rs`, `*_test.rs`, `*_tests.rs`, `test_*.rs`) are excluded consistently across `panic_count`, `module_edges`, and `module_cycle_members`; `panic_count` also excludes `build.rs` and `src/bin/`.

Workspace crate coupling (`crate_edges`, `crate_fan_in_max`, `crate_fan_out_max`, `crate_cycle_members`) comes from `cargo metadata --no-deps`. Intra-crate coupling (`module_edges`, `module_cycle_members`) scans non-test Rust code for `crate::b::…` paths between top-level modules, ignoring comments, string/char literals, `$crate`, `src/bin/`, test/bench/example files, and `super::` paths.

Cargo policy handles `+toolchain` overrides (e.g. `cargo +nightly build`) and only injects `--locked` / `--offline` for built-in Cargo subcommands that accept them (`build`, `check`, `test`, `run`, `bench`, `doc`, `clippy`, `metadata`, `tree`, `update`, `fetch`, `vendor`, `package`, `publish`, `install`, `rustc`, `rustdoc`, etc.), leaving `cargo fmt` and third-party subcommands like `cargo audit`, `cargo deny`, `cargo machete`, and `cargo bloat` untouched.

### Incremental build timing with `touch`

`touch = "<file>"` on a command metric makes each repeat measure the same incremental rebuild: QPASS runs one untimed warm-up build, then updates the file's mtime without changing its contents before each timed repeat. Metrics sharing the same command and `touch` file share the runs.

```toml
[[metrics]]
id = "rebuild_s"
axis = "speed"
direction = "lower"
repeats = 3
touch = "src/lib.rs"
command = ["cargo", "build", "--workspace", "--message-format", "json-render-diagnostics"]
parse = "wall"
```

Optional tools (`hyperfine`, `cargo-nextest`, `cargo-llvm-cov`, `cargo-mutants`, `cargo-deny`, `cargo-audit`, `cargo-machete`, `cargo-bloat`, `cargo-llvm-lines`, `sccache`, etc.) are detected at spawn time; if missing, that metric is `unmeasured` and the rest of the run continues.

## Host detection and memory

On macOS, QPASS reads performance/efficiency cores (`hw.perflevel0.*`, `hw.perflevel1.*`), unified memory (`hw.memsize`), and memory pressure (`kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning, 4 critical). Default `--jobs` scales from performance cores and memory (dropping to 1 under warning/critical pressure). Peak memory uses `/usr/bin/time -l` (taking the max of peak memory footprint and maximum RSS), preserving the trailing `rusage` block even when stderr exceeds the capture cap and stripping only the trailing `rusage` block from captured stderr. Linux samples `/proc/<pid>/status` (`VmHWM`) across thread children and reads `/proc/pressure/memory`.

Each metrics row stores a `same_machine` fingerprint hashing OS, architecture, CPU model/chip, memory, and CPU counts.

## Gate

Counts use a zero band. Continuous timings and sizes use `max(spread, percent of the baseline, tolerance)` where the percentage applies strictly to the baseline value (default 5%). Movement must be strictly beyond the band, and a noisy row (memory pressure or load above logical CPU count) cannot pass the gate on its own.

- **Audit mode** (`--mode audit`, default): quality checks must pass, at least one axis must improve beyond noise, and no axis may regress.
- **Build mode** (`--mode build`, optional for CI or feature branches): metrics marked `report_only_in_build = true` are shown with `"gates": false` without failing the verdict; quality checks and all other gating metrics still apply.

`qpass replay --candidate thresholds.toml` evaluates a candidate `noise_percent` against historical non-noop, same-`audit_type`, same-machine pairs using the same baseline-band gate; widening the band so a prior regression passes fails the replay.

## Routing

`[routing]` in `qpass.toml` defines file/line/crate limits, forbidden globs, and escalation rules against `git diff HEAD`. An empty diff routes as `none`.

## Extending QPASS

Most new measures need no Rust code—add a `[[metrics]]` entry using `exit_ok`, `exit_fail`, `wall`, `rss`, `regex`, `json`, or `artifact_bytes`. To extend the binary itself:

- **Parser** (`src/parse.rs`): add to `PARSERS` and `parse_output`.
- **Native** (`src/natives.rs`): add to `NATIVES` and `measure`.
- **Audit type** (`src/audit_type.rs`): add a row or enable a reserved type, and add an init template in `src/init.rs` if applicable.

## Layout

```text
src/bin/qpass.rs            user-facing binary
src/bin/cargo-qpass.rs      cargo subcommand
src/gate.rs                 noise bands and the Pareto verdict
src/engine.rs               run loop, resume, lock, record
src/machine.rs              identity, sysctl, job cap
src/process.rs              timeouts, wall time, peak RSS, cargo policy
src/natives.rs              Rust lexical scanner, panic/TODO scans, crate & module graphs
src/parse.rs                exit, wall, rss, regex, json, artifact_bytes
src/audit_type.rs           supported and reserved audit types
src/init.rs                 ecosystem detection, templates, .gitignore management
src/lock.rs                 one run per checkout
src/config.rs               qpass.toml
skill/qpass-audit/          generic audit skill
tests/fixtures/rust-tiny    Rust daily fixture
tests/fixtures/plain        command-plugin fixture
```

There is no `unsafe` code (`#![forbid(unsafe_code)]`). Licensed under `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`).
