//! The run loop: scope, measure, checks, disprove, route, record, resume.
//! Domain behavior comes from config and from natives. This file does not name a language.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::atomic::{self, read_jsonl, write_atomic_text};
use crate::config::{scope_dirs, Config};
use crate::gate::{self, Compared, GateInput, GateMode, Verdict};
use crate::improve::{self, HistMetric};
use crate::lock::RunLock;
use crate::machine::{self, Machine};
use crate::model::{
    parse_finding, parse_metrics, parse_state, AuditCost, CheckStatRow, Finding, LockInfo,
    MetricValue, MetricsRow, State, SCHEMA_FINDING, SCHEMA_METRICS, SCHEMA_STATE, SCHEMA_THRESHOLD,
};
use crate::natives::{self, Site};
use crate::parse::{self, ParseSpec};
use crate::process::{self, Captured};
use crate::router::{self, FactOverlay};
use crate::scope::hash_scopes;
use crate::util::{self, msg, now_rfc3339, sha256_hex, Result};

const STEPS: &[&str] = &[
    "scope",
    "reconcile",
    "measure",
    "checks",
    "disprove",
    "route",
    "record",
    "close",
];

#[derive(Debug, Clone)]
pub struct RunOpts {
    pub root: PathBuf,
    pub pass: String,
    pub resume: bool,
    pub fresh: bool,
    pub jobs: Option<usize>,
    pub budget_sec: Option<u64>,
    pub tokens: Option<u64>,
    pub offline: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub run_id: String,
    pub finished: bool,
    pub noop: bool,
    pub budget_exceeded: bool,
    pub invalid_output: bool,
    pub quality: String,
    pub resumed: bool,
    pub out: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScopeReport {
    pub hashes: BTreeMap<String, String>,
    pub changed: Vec<String>,
    pub head: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MeasureReport {
    pub values: Vec<MetricValue>,
    pub quality: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GateReport {
    pub verdict: String,
    /// `audit` (every metric gates, one axis must improve) or `build`.
    pub mode: String,
    pub exit: u8,
    pub improved: Vec<String>,
    pub reasons: Vec<String>,
    /// Run ids actually compared (after `previous` and `latest` resolve). Empty for replay.
    pub base: String,
    pub head: String,
    /// Each metric's base, head, band and movement. Empty for replay.
    pub rows: Vec<GateRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GateRow {
    pub id: String,
    pub axis: String,
    pub base: Option<f64>,
    pub head: Option<f64>,
    pub band: f64,
    /// `improved`, `regressed`, `unchanged`, `unmeasured`, or `shadow`.
    pub movement: String,
    /// False when this row is a report only: a shadow metric, or a
    /// `report_only_in_build` metric under `--mode build`.
    pub gates: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub run_id: String,
    pub step: String,
    pub finished: bool,
    pub budget_exceeded: bool,
    pub lock: Option<String>,
    pub noop: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteReport {
    pub route: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DisproveReport {
    pub id: String,
    pub verdict: String,
    pub status: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactReport {
    pub kept: usize,
    pub archived: usize,
}

pub fn run(opts: &RunOpts) -> Result<RunReport> {
    let cfg = load_cfg(&opts.root)?;
    let machine = Machine::detect();
    let out = opts.root.join(&cfg.paths.out);
    fs::create_dir_all(&out).map_err(|err| util::io_err(&out, err))?;
    // The lock comes before the state is read: a run that read the state first
    // could resume a run that finished while it waited.
    let hold = opts
        .budget_sec
        .unwrap_or_else(|| cfg.budgets.daily_sec.max(cfg.budgets.full_sec))
        .saturating_add(cfg.budgets.lock_grace_sec);
    let run_lock = RunLock::acquire(&out, &machine.stamp.hostname, hold)?;
    let state_path = out.join("state.json");
    let prior = read_state(&state_path)?;
    if let Some(prior) = &prior {
        if prior.finished && opts.resume && !opts.fresh {
            return Ok(report_from(prior, &out, true, Vec::new()));
        }
    }
    let prior_snapshot = prior.clone();
    let resumed = prior
        .as_ref()
        .map(|state| !state.finished && !opts.fresh)
        .unwrap_or(false);
    let mut state = if resumed {
        prior.expect("resumed state")
    } else {
        new_state(&cfg, &machine, opts)
    };
    let jobs = machine::job_cap(&machine, opts.jobs);
    let budget_sec = opts
        .budget_sec
        .unwrap_or_else(|| cfg.budget_for(&state.pass));
    state.budget_sec = budget_sec;
    state.budget_exceeded = false;
    if let Some(note) = &run_lock.takeover {
        state.takeover.push(note.clone());
    }
    acquire_lock(&mut state, &machine, budget_sec, cfg.budgets.lock_grace_sec)?;
    save_state(&state_path, &state)?;
    let started = Instant::now();
    let budget = Duration::from_secs(budget_sec);
    let mut notes = Vec::new();
    if crate::audit_type::find(&cfg.audit_type).is_some_and(|kind| !kind.implemented) {
        notes.push(format!(
            "audit_type {} is reserved and not implemented; configured checks still run",
            cfg.audit_type
        ));
    }

    for step in STEPS {
        if state.steps.get(*step).copied().unwrap_or(false) {
            continue;
        }
        if started.elapsed() > budget && *step != "record" && *step != "close" {
            state.budget_exceeded = true;
            // This process stops here, so the lock it recorded is no longer held.
            state.lock = None;
            save_state(&state_path, &state)?;
            break;
        }
        if state.noop
            && matches!(
                *step,
                "reconcile" | "measure" | "checks" | "disprove" | "route"
            )
        {
            state.steps.insert((*step).to_string(), true);
            state.step = (*step).to_string();
            save_state(&state_path, &state)?;
            continue;
        }
        match *step {
            "scope" => step_scope(
                &opts.root,
                &cfg,
                &mut state,
                prior_snapshot.as_ref(),
                opts.fresh,
            )?,
            "reconcile" => step_reconcile(&opts.root, &out, &cfg, &state)?,
            "measure" => {
                let deadline = started + budget;
                let cut = step_measure(
                    &opts.root, &out, &cfg, &machine, &state, jobs, opts, deadline,
                )?;
                if cut {
                    // Left undone, so `--resume` measures what the budget stopped.
                    state.budget_exceeded = true;
                    state.lock = None;
                    save_state(&state_path, &state)?;
                    break;
                }
            }
            "checks" => step_checks(&opts.root, &out, &cfg, &state)?,
            "disprove" => step_disprove(&opts.root, &out, &cfg, &state)?,
            "route" => step_route(&opts.root, &out, &cfg)?,
            "record" => step_record(
                &out,
                &cfg,
                &machine,
                &mut state,
                opts,
                (&started, jobs),
                &notes,
            )?,
            "close" => step_close(&out, &mut state)?,
            _ => {}
        }
        state.steps.insert((*step).to_string(), true);
        state.step = (*step).to_string();
        save_state(&state_path, &state)?;
    }
    if state.steps.get("close").copied().unwrap_or(false) {
        state.finished = !state.invalid_output;
        state.lock = None;
        save_state(&state_path, &state)?;
    }
    if state.invalid_output {
        return Err(msg("schema self-check failed"));
    }
    Ok(report_from(&state, &out, resumed, notes))
}

pub fn scope_at(root: &Path) -> Result<ScopeReport> {
    let cfg = load_cfg(root)?;
    let hashes = scope_hashes(root, &cfg)?;
    let prior = read_state(&root.join(&cfg.paths.out).join("state.json"))?;
    let changed = changed_keys(&hashes, prior.as_ref().map(|state| &state.hashes));
    Ok(ScopeReport {
        hashes,
        changed,
        head: git_head(root),
    })
}

pub fn measure_at(
    root: &Path,
    axis: Option<&str>,
    tier: Option<u8>,
    offline: bool,
    jobs: Option<usize>,
) -> Result<MeasureReport> {
    let cfg = load_cfg(root)?;
    let machine = Machine::detect();
    let job_count = machine::job_cap(&machine, jobs);
    let metrics = selected_metrics(&cfg, "full", axis, tier);
    let values = measure_metrics(
        root,
        &cfg,
        &machine,
        &metrics,
        job_count,
        offline,
        Limits::command_only(&cfg),
    )?;
    let quality = quality_of(&values);
    Ok(MeasureReport { values, quality })
}

/// `head` may be `latest`: the newest measured row. `base` may be `previous`:
/// the newest measured row before the head from the same pass on the same
/// machine, so each build is judged against the build before it.
pub fn gate_at(root: &Path, base: &str, head: &str, mode: &str) -> Result<GateReport> {
    let cfg = load_cfg(root)?;
    let mode = gate_mode(&cfg, mode)?;
    let rows = load_metric_rows(&root.join(&cfg.paths.out).join("metrics.jsonl"))?;
    let head_index = measured_index(&rows, head)?;
    let head_row = &rows[head_index];
    let base_row = if base == "previous" {
        rows[..head_index]
            .iter()
            .rev()
            .find(|row| {
                measured_run(row)
                    && row.audit_type == head_row.audit_type
                    && row.pass == head_row.pass
                    && row.machine.fingerprint == head_row.machine.fingerprint
            })
            .ok_or_else(|| {
                msg(format!(
                    "no measured run before {} from the same pass on this machine: pass a base run id",
                    head_row.run_id
                ))
            })?
    } else {
        let base_index = measured_index(&rows, base)?;
        if base == "latest" && base_index == head_index {
            return Err(msg(format!(
                "--base latest is the head run itself ({}): pass --base previous to judge it \
                 against the run before it, or a base run id",
                head_row.run_id
            )));
        }
        &rows[base_index]
    };
    let mut report = verdict_report(&judge_rows_in(&cfg, base_row, head_row, &mode));
    report.mode = mode.name().to_string();
    report.base = base_row.run_id.clone();
    report.head = head_row.run_id.clone();
    report.rows = compared_rows(base_row, head_row, &mode);
    Ok(report)
}

/// A run that found its content unchanged records only a `noop` value.
fn measured_run(row: &MetricsRow) -> bool {
    !row.values.iter().all(|value| value.id == "noop")
}

/// The row a gate side names: `latest` (the newest measured run) or a run id. A run id whose
/// run measured nothing is refused with the run that holds its metrics, not judged as empty.
fn measured_index(rows: &[MetricsRow], name: &str) -> Result<usize> {
    if name == "latest" {
        return rows
            .iter()
            .rposition(measured_run)
            .ok_or_else(|| msg("no measured run in the log yet: run qpass run first"));
    }
    let index = rows
        .iter()
        .rposition(|row| row.run_id == name)
        .ok_or_else(|| msg(format!("no metrics for {name}")))?;
    if measured_run(&rows[index]) {
        return Ok(index);
    }
    Err(msg(match rows[..index].iter().rev().find(|row| measured_run(row)) {
        Some(earlier) => format!(
            "run {name} measured nothing (its content was unchanged): pass {}, the run that holds its metrics",
            earlier.run_id
        ),
        None => format!("run {name} measured nothing and no earlier run in the log did: pass a measured run id"),
    }))
}

fn gate_mode(cfg: &Config, name: &str) -> Result<GateMode> {
    match name {
        "audit" => Ok(GateMode::Audit),
        "build" => Ok(GateMode::Build {
            report_only: cfg
                .metrics
                .iter()
                .filter(|metric| metric.report_only_in_build)
                .map(|metric| metric.id.clone())
                .collect(),
        }),
        other => Err(msg(format!("gate mode {other} is not audit or build"))),
    }
}

/// One line per metric so a person sees what moved, not only the verdict.
fn compared_rows(base: &MetricsRow, head: &MetricsRow, mode: &GateMode) -> Vec<GateRow> {
    compare_metrics(base, head)
        .into_iter()
        .map(|metric| {
            let band = metric.base_band.max(metric.head_band);
            let movement = match (metric.base, metric.head) {
                _ if metric.shadow => "shadow",
                (Some(base), Some(head))
                    if metric.base_src != "unmeasured" && metric.head_src != "unmeasured" =>
                {
                    match gate::movement(base, head, band, metric.higher) {
                        gate::Movement::Improved => "improved",
                        gate::Movement::Regressed => "regressed",
                        gate::Movement::Unchanged => "unchanged",
                    }
                }
                _ => "unmeasured",
            };
            let gates = !metric.shadow && mode.gates(&metric.id);
            GateRow {
                id: metric.id,
                axis: metric.axis,
                base: metric.base,
                head: metric.head,
                band,
                movement: movement.to_string(),
                gates,
            }
        })
        .collect()
}

pub fn status_at(root: &Path) -> Result<StatusReport> {
    let cfg = load_cfg(root)?;
    let path = root.join(&cfg.paths.out).join("state.json");
    let Some(state) = read_state(&path)? else {
        return Err(msg("no run yet"));
    };
    Ok(StatusReport {
        run_id: state.run_id,
        step: state.step,
        finished: state.finished,
        budget_exceeded: state.budget_exceeded,
        lock: state
            .lock
            .map(|lock| format!("pid {} until {}", lock.pid, lock.expires)),
        noop: state.noop,
    })
}

pub fn check_outputs(root: &Path) -> Result<CheckReport> {
    let cfg = load_cfg(root)?;
    let out = root.join(&cfg.paths.out);
    let mut errors = Vec::new();
    if let Some(text) = read_optional(&out.join("state.json"))? {
        if let Err(err) = parse_state(&text) {
            errors.push(err.to_string());
        }
    }
    for line in read_jsonl(&out.join("findings.jsonl"))? {
        if let Err(err) = parse_finding(&line) {
            errors.push(err.to_string());
        }
    }
    for line in read_jsonl(&out.join("metrics.jsonl"))? {
        if let Err(err) = parse_metrics(&line) {
            errors.push(err.to_string());
        }
    }
    Ok(CheckReport {
        ok: errors.is_empty(),
        errors,
    })
}

pub fn log_append(root: &Path, kind: &str, line: &str) -> Result<()> {
    let cfg = load_cfg(root)?;
    let out = root.join(&cfg.paths.out);
    fs::create_dir_all(&out).map_err(|err| util::io_err(&out, err))?;
    match kind {
        "finding" => {
            parse_finding(line)?;
            atomic::append_jsonl(&out.join("findings.jsonl"), line)?;
        }
        "metrics" => {
            parse_metrics(line)?;
            atomic::append_jsonl(&out.join("metrics.jsonl"), line)?;
        }
        other => return Err(msg(format!("unknown log kind {other}"))),
    }
    Ok(())
}

pub fn log_compact(root: &Path) -> Result<CompactReport> {
    let cfg = load_cfg(root)?;
    let out = root.join(&cfg.paths.out);
    let findings = load_findings(&out.join("findings.jsonl"))?;
    let mut latest: BTreeMap<String, Finding> = BTreeMap::new();
    for finding in findings {
        latest.insert(finding.id.clone(), finding);
    }
    let mut keep = Vec::new();
    let mut archive = Vec::new();
    for finding in latest.into_values() {
        if finding.status == "fixed" && finding.held >= 5 {
            archive.push(finding);
        } else {
            keep.push(finding);
        }
    }
    write_findings(&out.join("findings.jsonl"), &keep)?;
    if !archive.is_empty() {
        let year = now_rfc3339().chars().take(4).collect::<String>();
        let path = out.join("archive").join(format!("findings-{year}.jsonl"));
        fs::create_dir_all(path.parent().unwrap_or(&out)).map_err(|err| util::io_err(&out, err))?;
        for finding in &archive {
            let line = serde_json::to_string(finding).map_err(|err| msg(format!("json: {err}")))?;
            atomic::append_jsonl(&path, &line)?;
        }
    }
    Ok(CompactReport {
        kept: keep.len(),
        archived: archive.len(),
    })
}

pub fn route_at(root: &Path, overlay: Option<&Path>) -> Result<RouteReport> {
    let cfg = load_cfg(root)?;
    let mut facts = router::facts_from_diff(root, &cfg.routing);
    if let Some(path) = overlay {
        let text = util::read_to_string(path)?;
        let extra: FactOverlay =
            serde_json::from_str(&text).map_err(|err| msg(format!("facts: {err}")))?;
        if extra.adds_test {
            facts.adds_test = true;
        }
        for (key, value) in extra.flags {
            if value {
                facts.flags.insert(key, true);
            }
        }
    }
    let decision = router::decide(&facts, &cfg);
    Ok(RouteReport {
        route: decision.route,
        reasons: decision.reasons,
    })
}

pub fn disprove_at(root: &Path, id: &str) -> Result<DisproveReport> {
    let cfg = load_cfg(root)?;
    let path = root.join(&cfg.paths.out).join("findings.jsonl");
    let mut findings = load_findings(&path)?;
    let finding = findings
        .iter_mut()
        .find(|finding| finding.id == id)
        .ok_or_else(|| msg(format!("no finding {id}")))?;
    if finding.repro.starts_with("scan:") || finding.repro.is_empty() {
        return Ok(DisproveReport {
            id: id.to_string(),
            verdict: finding.verdict.clone(),
            status: -1,
        });
    }
    let argv = split_argv(&finding.repro);
    let captured = process::run_argv(
        &argv,
        root,
        Duration::from_secs(cfg.budgets.command_timeout_sec),
        &[],
    )?;
    if captured.missing {
        finding.verdict = "candidate".into();
    } else if captured.success {
        finding.verdict = "refuted".into();
    } else {
        finding.verdict = "confirmed".into();
    }
    let verdict = finding.verdict.clone();
    let status = captured.status.unwrap_or(-1);
    write_findings(&path, &findings)?;
    Ok(DisproveReport {
        id: id.to_string(),
        verdict,
        status,
    })
}

pub fn replay_at(root: &Path, candidate: &Path) -> Result<GateReport> {
    let cfg = load_cfg(root)?;
    let text = util::read_to_string(candidate)?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|err| msg(format!("candidate: {err}")))?;
    let schema = value
        .get("schema")
        .and_then(|item| item.as_str())
        .unwrap_or("");
    if schema != SCHEMA_THRESHOLD {
        return Err(msg(format!(
            "unknown schema {schema}; this tool reads {SCHEMA_THRESHOLD}"
        )));
    }
    let new_percent = value
        .get("noise_percent")
        .and_then(|item| item.as_float())
        .ok_or_else(|| msg("candidate needs noise_percent"))?;
    let rows = load_metric_rows(&root.join(&cfg.paths.out).join("metrics.jsonl"))?;
    let filtered: Vec<&MetricsRow> = rows
        .iter()
        .filter(|row| {
            row.scope == "workspace" && measured_run(row) && row.audit_type == cfg.audit_type
        })
        .collect();
    let mut pairs = Vec::new();
    if cfg.machine.require_same {
        let mut by_machine: BTreeMap<&str, Vec<&MetricsRow>> = BTreeMap::new();
        for row in filtered {
            by_machine
                .entry(row.machine.fingerprint.as_str())
                .or_default()
                .push(row);
        }
        for group in by_machine.into_values() {
            for window in group.windows(2) {
                let pair = hist_pair(window[0], window[1]);
                if !pair.is_empty() {
                    pairs.push(pair);
                }
            }
        }
    } else {
        for window in filtered.windows(2) {
            let pair = hist_pair(window[0], window[1]);
            if !pair.is_empty() {
                pairs.push(pair);
            }
        }
    }
    if pairs.is_empty() {
        return Ok(verdict_report(&Verdict::CannotJudge {
            reasons: vec!["not enough metrics rows to replay".into()],
        }));
    }
    Ok(verdict_report(&improve::replay_percent(
        &pairs,
        cfg.noise.percent,
        new_percent,
    )))
}

fn hist_pair(base: &MetricsRow, head: &MetricsRow) -> Vec<HistMetric> {
    let mut out = Vec::new();
    for base_value in &base.values {
        if base_value.shadow || !base_value.is_measured() {
            continue;
        }
        let Some(head_value) = head.values.iter().find(|value| value.id == base_value.id) else {
            continue;
        };
        if head_value.shadow || !head_value.is_measured() {
            continue;
        }
        out.push(HistMetric {
            id: base_value.id.clone(),
            axis: base_value.axis.clone(),
            higher: base_value.direction == "higher",
            counted: base_value.counted,
            quality_check: base_value.quality_check,
            base: base_value.v.unwrap_or(0.0),
            head: head_value.v.unwrap_or(0.0),
            spread: base_value.spread.max(head_value.spread),
            tolerance: base_value.tolerance.max(head_value.tolerance),
        });
    }
    out
}

#[cfg(test)]
fn judge_rows(cfg: &Config, base: &MetricsRow, head: &MetricsRow) -> Verdict {
    judge_rows_in(cfg, base, head, &GateMode::Audit)
}

fn judge_rows_in(cfg: &Config, base: &MetricsRow, head: &MetricsRow, mode: &GateMode) -> Verdict {
    if base.audit_type != head.audit_type {
        return Verdict::CannotJudge {
            reasons: vec![format!(
                "different audit types: {} and {}",
                base.audit_type, head.audit_type
            )],
        };
    }
    let same = !cfg.machine.require_same || base.machine.fingerprint == head.machine.fingerprint;
    gate::judge_in(
        &GateInput {
            same_machine: same,
            metrics: compare_metrics(base, head),
        },
        mode,
    )
}

fn compare_metrics(base: &MetricsRow, head: &MetricsRow) -> Vec<Compared> {
    let mut ids = BTreeSet::new();
    for value in base.values.iter().chain(head.values.iter()) {
        ids.insert(value.id.clone());
    }
    let mut metrics = Vec::new();
    for id in ids {
        let base_value = base.values.iter().find(|value| value.id == id);
        let head_value = head.values.iter().find(|value| value.id == id);
        let sample = base_value.or(head_value);
        let Some(sample) = sample else { continue };
        metrics.push(Compared {
            id,
            axis: sample.axis.clone(),
            higher: sample.direction == "higher",
            quality_check: sample.quality_check,
            shadow: sample.shadow,
            base: base_value.and_then(|value| value.v),
            head: head_value.and_then(|value| value.v),
            // The percent term is a share of the baseline only. The head adds its
            // own run-to-run spread and tolerance, never a percent of itself, which
            // would widen the band exactly when the head got worse.
            base_band: base_value.map(|value| value.band).unwrap_or(0.0),
            head_band: head_value
                .filter(|value| !value.counted)
                .map(|value| value.spread.max(value.tolerance))
                .unwrap_or(0.0),
            noisy: base_value.map(|value| value.noisy).unwrap_or(false)
                || head_value.map(|value| value.noisy).unwrap_or(false),
            base_src: base_value
                .map(|value| value.src.clone())
                .unwrap_or_else(|| "unmeasured".into()),
            head_src: head_value
                .map(|value| value.src.clone())
                .unwrap_or_else(|| "unmeasured".into()),
        });
    }
    metrics
}

fn verdict_report(verdict: &Verdict) -> GateReport {
    let (improved, reasons) = match verdict {
        Verdict::Pass { improved } => (improved.clone(), Vec::new()),
        Verdict::Fail { reasons } | Verdict::CannotJudge { reasons } => {
            (Vec::new(), reasons.clone())
        }
    };
    GateReport {
        verdict: verdict.name().to_string(),
        mode: GateMode::Audit.name().to_string(),
        exit: verdict.code(),
        improved,
        reasons,
        base: String::new(),
        head: String::new(),
        rows: Vec::new(),
    }
}

pub fn load_cfg(root: &Path) -> Result<Config> {
    let path = root.join("qpass.toml");
    if !path.is_file() {
        return Err(msg("no qpass.toml; run `qpass init` in this repo"));
    }
    let mut cfg = Config::load(&path)?;
    let plugins = cfg.plugins.clone();
    for plugin in plugins {
        if plugin.path.is_empty() {
            continue;
        }
        let file = root.join(&plugin.path);
        let file = if file.is_file() {
            file
        } else {
            file.join("qpass.toml")
        };
        if !file.is_file() {
            // Skipping it would drop every metric and check the plugin names, silently.
            return Err(msg(format!(
                "plugin {} path {} has no qpass.toml",
                plugin.id, plugin.path
            )));
        }
        let extra = Config::load(&file)?;
        cfg.metrics.extend(extra.metrics);
        cfg.checks.extend(extra.checks);
    }
    cfg.validate()?;
    Ok(cfg)
}

fn new_state(cfg: &Config, machine: &Machine, opts: &RunOpts) -> State {
    State {
        schema: SCHEMA_STATE.to_string(),
        audit_type: cfg.audit_type.clone(),
        run_id: new_run_id(),
        pass: if opts.pass.is_empty() {
            "daily".into()
        } else {
            opts.pass.clone()
        },
        step: "start".into(),
        started: now_rfc3339(),
        head: None,
        last_run_sha: None,
        steps: BTreeMap::new(),
        lock: None,
        hashes: BTreeMap::new(),
        finished: false,
        budget_sec: cfg.budget_for(if opts.pass.is_empty() {
            "daily"
        } else {
            &opts.pass
        }),
        budget_exceeded: false,
        invalid_output: false,
        machine: machine.stamp.clone(),
        takeover: Vec::new(),
        noop: false,
    }
}

fn new_run_id() -> String {
    let stamp = now_rfc3339();
    let day: String = stamp.chars().take(10).collect::<String>().replace('-', "");
    let raw = sha256_hex(format!("{stamp}-{}", std::process::id()).as_bytes());
    format!("q-{day}-{}", &raw[..6])
}

/// The lock record in `state.json` is what `status` shows, and what a qpass
/// built before `run.lock` existed checks. `run.lock` is the lock itself.
fn acquire_lock(state: &mut State, machine: &Machine, budget: u64, grace: u64) -> Result<()> {
    if let Some(lock) = &state.lock {
        let mine = lock.pid == std::process::id();
        if !mine && !lock_stale(lock) {
            return Err(msg(format!(
                "lock held by pid {} on {} until {}",
                lock.pid, lock.host, lock.expires
            )));
        }
        if !mine {
            state.takeover.push(format!(
                "took over a stale lock from pid {} on {}",
                lock.pid, lock.host
            ));
        }
    }
    let expires =
        util::add_secs(&now_rfc3339(), budget.saturating_add(grace)).unwrap_or_else(now_rfc3339);
    state.lock = Some(LockInfo {
        pid: std::process::id(),
        host: machine.stamp.hostname.clone(),
        expires,
    });
    Ok(())
}

fn lock_stale(lock: &LockInfo) -> bool {
    let expired = util::parse_rfc3339(&lock.expires)
        .map(|secs| util::unix_now() >= secs)
        .unwrap_or(true);
    expired || !process::pid_alive(lock.pid)
}

fn step_scope(
    root: &Path,
    cfg: &Config,
    state: &mut State,
    prior: Option<&State>,
    fresh: bool,
) -> Result<()> {
    state.hashes = scope_hashes(root, cfg)?;
    state.head = git_head(root);
    // An unfinished or budget-exceeded prior run never completed measuring that tree,
    // and `--fresh` explicitly requests a new measurement, so neither may become a no-op.
    let valid_prior = prior.filter(|prev| prev.finished && !prev.budget_exceeded);
    let prior_hashes = valid_prior
        .map(|prev| &prev.hashes)
        .filter(|hashes| !hashes.is_empty());
    let changed = changed_keys(&state.hashes, prior_hashes);
    state.noop = !fresh && state.pass != "full" && prior_hashes.is_some() && changed.is_empty();
    Ok(())
}

fn scope_hashes(root: &Path, cfg: &Config) -> Result<BTreeMap<String, String>> {
    let mut names = BTreeSet::new();
    names.insert(".".to_string());
    for metric in &cfg.metrics {
        for dir in scope_dirs(&metric.scope) {
            names.insert(dir);
        }
    }
    let mut hashes = BTreeMap::new();
    for name in names {
        let hash = hash_scopes(root, std::slice::from_ref(&name), &cfg.scope.ignore)?;
        hashes.insert(name, hash);
    }
    Ok(hashes)
}

fn changed_keys(
    current: &BTreeMap<String, String>,
    prior: Option<&BTreeMap<String, String>>,
) -> Vec<String> {
    let Some(prior) = prior else {
        return current.keys().cloned().collect();
    };
    if prior.is_empty() {
        return current.keys().cloned().collect();
    }
    current
        .iter()
        .filter(|(key, hash)| prior.get(*key) != Some(*hash))
        .map(|(key, _)| key.clone())
        .collect()
}

fn step_reconcile(root: &Path, out: &Path, cfg: &Config, state: &State) -> Result<()> {
    let path = out.join("findings.jsonl");
    let mut findings = load_findings(&path)?;
    if findings.is_empty() {
        return Ok(());
    }
    let sites = natives::measure(root, "panic_count", ".", &cfg.scope.ignore)?.sites;
    let fps: HashSet<String> = sites.into_iter().map(|site| site_fp(&site)).collect();
    let changed = !state.hashes.is_empty();
    for finding in &mut findings {
        if finding.status == "fixed" && changed {
            if fps.contains(&finding.fp) {
                finding.status = "regressed".into();
            } else {
                finding.held = finding.held.saturating_add(1);
            }
        }
    }
    write_findings(&path, &findings)
}

/// Returns true when the run budget stopped a measurement. Values from an
/// earlier, budget-stopped attempt of this run are kept, and only the metrics
/// the budget stopped are measured again.
#[allow(clippy::too_many_arguments)] // one call site; each argument is a distinct input of the step
fn step_measure(
    root: &Path,
    out: &Path,
    cfg: &Config,
    machine: &Machine,
    state: &State,
    jobs: usize,
    opts: &RunOpts,
    deadline: Instant,
) -> Result<bool> {
    let path = run_dir(out, &state.run_id).join("values.json");
    let mut kept: Vec<MetricValue> = match read_optional(&path)? {
        Some(text) => serde_json::from_str(&text).map_err(|err| msg(format!("values: {err}")))?,
        None => Vec::new(),
    };
    kept.retain(|value| !stopped_by_budget(value));
    let metrics: Vec<_> = selected_metrics(cfg, &state.pass, None, None)
        .into_iter()
        .filter(|metric| !kept.iter().any(|value| value.id == metric.id))
        .collect();
    let limits = Limits {
        command: Duration::from_secs(cfg.budgets.command_timeout_sec),
        deadline: Some(deadline),
    };
    let fresh = measure_metrics(root, cfg, machine, &metrics, jobs, opts.offline, limits)?;
    let cut = fresh.iter().any(stopped_by_budget);
    kept.extend(fresh);
    fs::create_dir_all(path.parent().unwrap_or(out)).map_err(|err| util::io_err(out, err))?;
    let text = serde_json::to_string_pretty(&kept).map_err(|err| msg(format!("json: {err}")))?;
    write_atomic_text(&path, &text)?;
    Ok(cut)
}

/// Why-prefix of a value the run budget stopped; `--resume` measures those again.
const BUDGET_WHY: &str = "run budget exhausted";

fn stopped_by_budget(value: &MetricValue) -> bool {
    value.v.is_none()
        && value
            .why
            .as_deref()
            .is_some_and(|why| why.starts_with(BUDGET_WHY))
}

/// The per-command timeout, and the end of the run budget when there is one.
#[derive(Debug, Clone, Copy)]
struct Limits {
    command: Duration,
    deadline: Option<Instant>,
}

impl Limits {
    fn command_only(cfg: &Config) -> Self {
        Self {
            command: Duration::from_secs(cfg.budgets.command_timeout_sec),
            deadline: None,
        }
    }

    /// The timeout for a command starting now, and whether the budget (not
    /// the per-command timeout) is what sets it. `None` when the budget is spent.
    fn next(&self) -> Option<(Duration, bool)> {
        let Some(deadline) = self.deadline else {
            return Some((self.command, false));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            None
        } else if left < self.command {
            Some((left, true))
        } else {
            Some((self.command, false))
        }
    }
}

fn step_checks(root: &Path, out: &Path, cfg: &Config, state: &State) -> Result<()> {
    let mut findings = Vec::new();
    for check in &cfg.checks {
        if !state_tiers(cfg, &state.pass).contains(&check.tier) {
            continue;
        }
        let shadow = check.mode == "shadow";
        if check.kind == "scan" || check.scan == "todo" || check.scan == "panic_count" {
            let native = if check.scan.is_empty() {
                check.kind.as_str()
            } else {
                check.scan.as_str()
            };
            let measured = natives::measure(root, native, &check.scope, &cfg.scope.ignore)?;
            for site in measured.sites {
                findings.push(finding_from_site(
                    cfg,
                    &check.id,
                    &check.rule,
                    &site,
                    shadow,
                ));
            }
        }
    }
    let path = run_dir(out, &state.run_id).join("check-findings.json");
    fs::create_dir_all(path.parent().unwrap_or(out)).map_err(|err| util::io_err(out, err))?;
    let text =
        serde_json::to_string_pretty(&findings).map_err(|err| msg(format!("json: {err}")))?;
    write_atomic_text(&path, &text)
}

fn step_disprove(root: &Path, out: &Path, cfg: &Config, state: &State) -> Result<()> {
    let path = run_dir(out, &state.run_id).join("check-findings.json");
    if !path.exists() {
        return Ok(());
    }
    let text = util::read_to_string(&path)?;
    let mut findings: Vec<Finding> =
        serde_json::from_str(&text).map_err(|err| msg(format!("checks: {err}")))?;
    for finding in &mut findings {
        if finding.shadow || finding.repro.starts_with("scan:") {
            continue;
        }
        let argv = split_argv(&finding.repro);
        if argv.is_empty() {
            continue;
        }
        let captured = process::run_argv(
            &argv,
            root,
            Duration::from_secs(cfg.budgets.command_timeout_sec),
            &[],
        )?;
        if captured.success {
            finding.verdict = "refuted".into();
        } else if !captured.missing {
            finding.verdict = "confirmed".into();
        }
    }
    let text =
        serde_json::to_string_pretty(&findings).map_err(|err| msg(format!("json: {err}")))?;
    write_atomic_text(&path, &text)
}

fn step_route(root: &Path, out: &Path, cfg: &Config) -> Result<()> {
    let facts = router::facts_from_diff(root, &cfg.routing);
    let decision = router::decide(&facts, cfg);
    let text =
        serde_json::to_string_pretty(&decision).map_err(|err| msg(format!("json: {err}")))?;
    write_atomic_text(&out.join("route.json"), &text)
}

fn step_record(
    out: &Path,
    cfg: &Config,
    machine: &Machine,
    state: &mut State,
    opts: &RunOpts,
    clock: (&Instant, usize),
    notes: &[String],
) -> Result<()> {
    let (started, jobs) = clock;
    let values_path = run_dir(out, &state.run_id).join("values.json");
    let mut values: Vec<MetricValue> = if values_path.exists() {
        let text = util::read_to_string(&values_path)?;
        serde_json::from_str(&text).map_err(|err| msg(format!("values: {err}")))?
    } else {
        Vec::new()
    };
    if state.noop {
        values.push(noop_value());
    }
    let check_path = run_dir(out, &state.run_id).join("check-findings.json");
    let fresh: Vec<Finding> = if check_path.exists() {
        serde_json::from_str(&util::read_to_string(&check_path)?)
            .map_err(|err| msg(format!("checks: {err}")))?
    } else {
        Vec::new()
    };
    let log_path = out.join("findings.jsonl");
    let mut existing = load_findings(&log_path)?;
    let known: HashSet<String> = existing.iter().map(|finding| finding.fp.clone()).collect();
    let day = now_rfc3339().chars().take(10).collect::<String>();
    for mut finding in fresh {
        if known.contains(&finding.fp) {
            if let Some(prior) = existing.iter_mut().find(|item| item.fp == finding.fp) {
                if !prior.seen.iter().any(|seen| seen == &day) {
                    prior.seen.push(day.clone());
                }
            }
            continue;
        }
        finding.id = format!("{}-{:03}", state.run_id, existing.len() + 1);
        finding.seen = vec![day.clone()];
        existing.push(finding);
    }
    write_findings(&log_path, &existing)?;
    let check_rows: Vec<CheckStatRow> = improve::stats(&existing)
        .into_iter()
        .map(|stat| CheckStatRow {
            check: stat.check,
            precision: stat.precision,
            confirmed: stat.confirmed,
            refuted: stat.refuted,
            held: stat.held,
            regressed: stat.regressed,
        })
        .collect();
    let proposals = improve::proposals(&improve::stats(&existing), &cfg.checks);
    if !proposals.is_empty() {
        let text =
            serde_json::to_string_pretty(&proposals).map_err(|err| msg(format!("json: {err}")))?;
        write_atomic_text(&out.join("proposals.json"), &text)?;
    }
    let quality = if state.noop {
        "pass".to_string()
    } else {
        quality_of(&values)
    };
    let row = MetricsRow {
        schema: SCHEMA_METRICS.to_string(),
        audit_type: cfg.audit_type.clone(),
        run_id: state.run_id.clone(),
        scope: "workspace".into(),
        at: now_rfc3339(),
        pass: state.pass.clone(),
        machine: machine.stamp.clone(),
        values,
        quality: quality.clone(),
        audit: AuditCost {
            wall_s: started.elapsed().as_secs_f64(),
            tokens: opts.tokens,
            peak_rss_kb: process::self_rss_kb(),
            jobs: u32::try_from(jobs).unwrap_or(u32::MAX),
            checks: check_rows,
        },
    };
    let line = serde_json::to_string(&row).map_err(|err| msg(format!("json: {err}")))?;
    atomic::append_jsonl(&out.join("metrics.jsonl"), &line)?;
    write_report(out, cfg, state, &row, notes)?;
    Ok(())
}

fn step_close(out: &Path, state: &mut State) -> Result<()> {
    let check = check_outputs_from(out)?;
    state.invalid_output = !check.ok;
    state.last_run_sha = state.head.clone();
    if !check.ok {
        return Err(msg(check.errors.join("; ")));
    }
    Ok(())
}

fn check_outputs_from(out: &Path) -> Result<CheckReport> {
    let mut errors = Vec::new();
    if let Some(text) = read_optional(&out.join("state.json"))? {
        // The state on disk still has the lock; validate after this step's caller saves.
        let _ = text;
    }
    for line in read_jsonl(&out.join("findings.jsonl"))? {
        if let Err(err) = parse_finding(&line) {
            errors.push(err.to_string());
        }
    }
    for line in read_jsonl(&out.join("metrics.jsonl"))? {
        if let Err(err) = parse_metrics(&line) {
            errors.push(err.to_string());
        }
    }
    Ok(CheckReport {
        ok: errors.is_empty(),
        errors,
    })
}

fn selected_metrics(
    cfg: &Config,
    pass: &str,
    axis: Option<&str>,
    tier: Option<u8>,
) -> Vec<crate::config::MetricCfg> {
    let tiers = cfg.tiers_for(pass);
    cfg.metrics
        .iter()
        .filter(|metric| tiers.contains(&metric.tier))
        .filter(|metric| axis.map(|name| metric.axis == name).unwrap_or(true))
        .filter(|metric| tier.map(|level| metric.tier == level).unwrap_or(true))
        .cloned()
        .collect()
}

fn state_tiers(cfg: &Config, pass: &str) -> Vec<u8> {
    cfg.tiers_for(pass)
}

fn measure_metrics(
    root: &Path,
    cfg: &Config,
    machine: &Machine,
    metrics: &[crate::config::MetricCfg],
    jobs: usize,
    offline: bool,
    limits: Limits,
) -> Result<Vec<MetricValue>> {
    let (parallel, exclusive): (Vec<_>, Vec<_>) = metrics
        .iter()
        .cloned()
        .partition(|metric| !is_exclusive(metric));
    let mut values = Vec::new();
    let chunk = jobs.max(1);
    let mut index = 0;
    while index < parallel.len() {
        let end = (index + chunk).min(parallel.len());
        let slice = &parallel[index..end];
        thread::scope(|scope| {
            let mut handles = Vec::new();
            for metric in slice {
                let metric = metric.clone();
                handles.push(scope.spawn(move || {
                    measure_one(root, cfg, machine, &metric, offline, limits, jobs)
                }));
            }
            for handle in handles {
                match handle.join() {
                    Ok(result) => values.extend(result?),
                    Err(_) => return Err(msg("a measurement worker panicked")),
                }
            }
            Ok(())
        })?;
        index = end;
    }
    let mut grouped: BTreeMap<String, Vec<crate::config::MetricCfg>> = BTreeMap::new();
    let mut natives = Vec::new();
    for metric in exclusive {
        if metric.kind == "command" && !metric.command.is_empty() {
            // Metrics share a run only when they run the same command the same way.
            grouped
                .entry(format!(
                    "{}\u{2}{}",
                    metric.command.join("\u{1}"),
                    metric.touch
                ))
                .or_default()
                .push(metric);
        } else {
            natives.push(metric);
        }
    }
    for metric in natives {
        values.extend(measure_one(
            root, cfg, machine, &metric, offline, limits, jobs,
        )?);
    }
    for group in grouped.into_values() {
        values.extend(measure_command_group(
            root, cfg, machine, &group, offline, limits, jobs,
        )?);
    }
    Ok(values)
}

/// A metric runs alone when the config says so, when it is a cargo command, or
/// when it times or weighs its command: a neighbour would add its own load.
fn is_exclusive(metric: &crate::config::MetricCfg) -> bool {
    if let Some(flag) = metric.exclusive {
        return flag;
    }
    let cargo = metric
        .command
        .first()
        .map(|program| program == "cargo" || program.ends_with("/cargo"))
        .unwrap_or(false);
    cargo || matches!(parse_spec(&metric.parse).kind.as_str(), "wall" | "rss")
}

fn measure_one(
    root: &Path,
    cfg: &Config,
    machine: &Machine,
    metric: &crate::config::MetricCfg,
    offline: bool,
    limits: Limits,
    jobs: usize,
) -> Result<Vec<MetricValue>> {
    if metric.kind == "command" {
        return measure_command_group(
            root,
            cfg,
            machine,
            std::slice::from_ref(metric),
            offline,
            limits,
            jobs,
        );
    }
    if limits.next().is_none() {
        return Ok(vec![unmeasured(
            metric,
            format!("{BUDGET_WHY} before it started"),
        )]);
    }
    if metric.kind == "file" {
        return measure_file(root, cfg, machine, metric);
    }
    let native = if metric.kind == "scan" {
        metric.scan.as_str()
    } else {
        metric.native.as_str()
    };
    // Sites become findings only through a `[[checks]]` scan, so a metric keeps the count.
    let measured = natives::measure(root, native, &metric.scope, &cfg.scope.ignore)?;
    Ok(vec![metric_value(
        cfg,
        machine,
        metric,
        measured.value,
        measured.spread,
        measured.why,
    )])
}

fn measure_file(
    root: &Path,
    cfg: &Config,
    machine: &Machine,
    metric: &crate::config::MetricCfg,
) -> Result<Vec<MetricValue>> {
    let path = root.join(&metric.file);
    if !path.is_file() {
        return Ok(vec![unmeasured(
            metric,
            format!("file missing: {}", metric.file),
        )]);
    }
    let text = util::read_to_string(&path)?;
    let captured = Captured {
        program: metric.file.clone(),
        status: Some(0),
        success: true,
        stdout: text,
        stderr: String::new(),
        wall_secs: 0.0,
        peak_rss_kb: None,
        rss_source: None,
        timed_out: false,
        missing: false,
    };
    let spec = parse_spec(&metric.parse);
    let parsed = parse::parse_output(&spec, &captured)?;
    Ok(vec![metric_value(
        cfg,
        machine,
        metric,
        parsed.value,
        0.0,
        parsed.why,
    )])
}

fn measure_command_group(
    root: &Path,
    cfg: &Config,
    machine: &Machine,
    metrics: &[crate::config::MetricCfg],
    offline: bool,
    limits: Limits,
    jobs: usize,
) -> Result<Vec<MetricValue>> {
    let Some(first) = metrics.first() else {
        return Ok(Vec::new());
    };
    let mut repeats = 1_u32;
    for metric in metrics {
        repeats = repeats.max(repeat_count(metric));
    }
    let lock = root.join("Cargo.lock").is_file();
    let argv = process::cargo_policy(&first.command, lock, offline);
    let jobs_text = jobs.to_string();
    let env = [("CARGO_BUILD_JOBS", jobs_text.as_str())];
    let touch = first.touch.trim();
    let touch_path = root.join(touch);
    if !touch.is_empty() {
        if !touch_path.is_file() {
            return Ok(all_unmeasured(
                metrics,
                &format!("touch file missing: {touch}"),
            ));
        }
        // Untimed: bring the build up to date, so every timed repeat does the same work.
        let Some((timeout, by_budget)) = limits.next() else {
            return Ok(all_unmeasured(
                metrics,
                &format!("{BUDGET_WHY} before it started"),
            ));
        };
        let warm = process::run_argv(&argv, root, timeout, &env)?;
        let failed = if warm.missing {
            Some(format!("tool missing: {}", warm.program))
        } else if warm.timed_out && by_budget {
            Some(format!("{BUDGET_WHY} during the warm-up run"))
        } else if warm.timed_out {
            Some("timeout in the warm-up run".to_string())
        } else if !warm.success {
            Some(format!(
                "warm-up run failed (exit {})",
                warm.status
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "by signal".into())
            ))
        } else {
            None
        };
        if let Some(why) = failed {
            return Ok(all_unmeasured(metrics, &why));
        }
    }
    let mut captures = Vec::new();
    for _ in 0..repeats {
        if !touch.is_empty() {
            if let Err(err) = touch_now(&touch_path) {
                return Ok(all_unmeasured(
                    metrics,
                    &format!("could not touch {touch}: {err}"),
                ));
            }
        }
        let Some((timeout, by_budget)) = limits.next() else {
            return Ok(all_unmeasured(
                metrics,
                &format!("{BUDGET_WHY} before it started"),
            ));
        };
        let captured = process::run_argv(&argv, root, timeout, &env)?;
        if captured.timed_out && by_budget {
            return Ok(all_unmeasured(
                metrics,
                &format!(
                    "{BUDGET_WHY}: stopped after {:.1} s; --resume measures it again",
                    captured.wall_secs
                ),
            ));
        }
        captures.push(captured);
    }
    let mut values = Vec::new();
    for metric in metrics {
        values.push(reduce_captures(cfg, machine, metric, &captures)?);
    }
    Ok(values)
}

/// Set a file's modification time to now without changing its content.
fn touch_now(path: &Path) -> std::io::Result<()> {
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

fn all_unmeasured(metrics: &[crate::config::MetricCfg], why: &str) -> Vec<MetricValue> {
    metrics
        .iter()
        .map(|metric| unmeasured(metric, why))
        .collect()
}

fn reduce_captures(
    cfg: &Config,
    machine: &Machine,
    metric: &crate::config::MetricCfg,
    captures: &[Captured],
) -> Result<MetricValue> {
    if captures.iter().any(|captured| captured.missing) {
        let program = captures
            .first()
            .map(|captured| captured.program.as_str())
            .unwrap_or("tool");
        return Ok(unmeasured(metric, format!("tool missing: {program}")));
    }
    if captures.iter().any(|captured| captured.timed_out) {
        return Ok(unmeasured(metric, "timeout"));
    }
    let spec = parse_spec(&metric.parse);
    let mut samples = Vec::new();
    let mut why = None;
    for captured in captures {
        let parsed = parse::parse_output(&spec, captured)?;
        match parsed.value {
            Some(value) => samples.push(value),
            // One repeat that failed makes the others a partial sample, not a number.
            None => {
                return Ok(unmeasured(
                    metric,
                    parsed.why.unwrap_or_else(|| "parser did not match".into()),
                ))
            }
        }
        why = parsed.why;
    }
    if samples.is_empty() {
        return Ok(unmeasured(metric, "no samples"));
    }
    let mean = samples.iter().sum::<f64>() / samples.len() as f64;
    let spread =
        samples.iter().copied().fold(mean, f64::max) - samples.iter().copied().fold(mean, f64::min);
    Ok(metric_value(cfg, machine, metric, Some(mean), spread, why))
}

fn repeat_count(metric: &crate::config::MetricCfg) -> u32 {
    if metric.repeats > 0 {
        return metric.repeats;
    }
    if metric.counted || metric.quality_check || metric.kind != "command" {
        1
    } else {
        2
    }
}

fn parse_spec(parse: &crate::config::ParseCfg) -> ParseSpec {
    match parse {
        crate::config::ParseCfg::Simple(kind) => ParseSpec::from_kind(kind),
        crate::config::ParseCfg::Table(table) => ParseSpec {
            kind: table.kind.clone(),
            pattern: table.pattern.clone(),
            group: table.group,
            path: table.path.clone(),
            reduce: table.reduce.clone(),
            fallback: table.fallback.clone(),
        },
    }
}

fn metric_value(
    cfg: &Config,
    machine: &Machine,
    metric: &crate::config::MetricCfg,
    value: Option<f64>,
    spread: f64,
    why: Option<String>,
) -> MetricValue {
    let measured = value.is_some() && why.as_deref() != Some("timeout");
    let noisy = measured && !metric.counted && machine::timings_noisy(machine);
    let baseline = value.unwrap_or(0.0);
    let band = if measured {
        gate::noise_band(
            spread,
            baseline,
            metric.tolerance,
            cfg.noise.percent,
            metric.counted,
        )
    } else {
        0.0
    };
    let src = if value.is_some() {
        "measured"
    } else {
        "unmeasured"
    };
    MetricValue {
        id: metric.id.clone(),
        axis: metric.axis.clone(),
        direction: metric_direction(cfg, metric),
        counted: metric.counted,
        quality_check: metric.quality_check,
        shadow: metric.shadow,
        v: value,
        band,
        spread,
        src: src.to_string(),
        why,
        noisy,
        tolerance: metric.tolerance,
    }
}

fn metric_direction(cfg: &Config, metric: &crate::config::MetricCfg) -> String {
    if !metric.direction.is_empty() {
        return metric.direction.clone();
    }
    if cfg.higher(&metric.axis, "") {
        "higher".to_string()
    } else {
        "lower".to_string()
    }
}

fn unmeasured(metric: &crate::config::MetricCfg, why: impl Into<String>) -> MetricValue {
    MetricValue {
        id: metric.id.clone(),
        axis: metric.axis.clone(),
        direction: if metric.direction.is_empty() {
            "higher".into()
        } else {
            metric.direction.clone()
        },
        counted: metric.counted,
        quality_check: metric.quality_check,
        shadow: metric.shadow,
        v: None,
        band: 0.0,
        spread: 0.0,
        src: "unmeasured".into(),
        why: Some(why.into()),
        noisy: false,
        tolerance: metric.tolerance,
    }
}

fn quality_of(values: &[MetricValue]) -> String {
    let checks: Vec<&MetricValue> = values
        .iter()
        .filter(|value| value.quality_check && !value.shadow)
        .collect();
    if checks.is_empty() {
        return "pass".into();
    }
    if checks.iter().any(|value| !value.is_measured()) {
        return "unmeasured".into();
    }
    let failed = checks.iter().any(|value| {
        let number = value.v.unwrap_or(0.0);
        if value.direction == "lower" {
            number > 0.0
        } else {
            number < 1.0
        }
    });
    if failed {
        "fail".into()
    } else {
        "pass".into()
    }
}

fn noop_value() -> MetricValue {
    MetricValue {
        id: "noop".into(),
        axis: "quality".into(),
        direction: "higher".into(),
        counted: true,
        quality_check: false,
        shadow: true,
        v: Some(1.0),
        band: 0.0,
        spread: 0.0,
        src: "measured".into(),
        why: Some("no scoped content changed".into()),
        noisy: false,
        tolerance: 0.0,
    }
}

fn finding_from_site(cfg: &Config, check: &str, rule: &str, site: &Site, shadow: bool) -> Finding {
    let mut axes = BTreeMap::new();
    for axis in &cfg.axes {
        axes.insert(axis.id.clone(), 0);
    }
    Finding {
        schema: SCHEMA_FINDING.to_string(),
        audit_type: cfg.audit_type.clone(),
        id: String::new(),
        fp: site_fp(site),
        rule: if rule.is_empty() {
            check.to_string()
        } else {
            rule.to_string()
        },
        check: check.to_string(),
        path: site.path.clone(),
        line: site.line,
        severity: "low".into(),
        verdict: if shadow {
            "shadow".into()
        } else {
            "candidate".into()
        },
        status: if shadow {
            "shadow".into()
        } else {
            "open".into()
        },
        axes,
        metric: site.kind.clone(),
        predicted: "0".into(),
        repro: format!("scan:{}", site.kind),
        route: if shadow {
            "shadow".into()
        } else {
            "none".into()
        },
        seen: Vec::new(),
        fix: None,
        held: 0,
        waiver: None,
        shadow,
    }
}

fn site_fp(site: &Site) -> String {
    let snippet = site
        .snippet
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    sha256_hex(format!("{}|{}|{snippet}", site.path, site.kind).as_bytes())
}

fn write_report(
    out: &Path,
    cfg: &Config,
    state: &State,
    row: &MetricsRow,
    notes: &[String],
) -> Result<()> {
    let mut text = String::new();
    text.push_str(&format!("# QPASS {}\n\n", state.run_id));
    text.push_str(&format!("audit_type: {}\n", cfg.audit_type));
    text.push_str(&format!("pass: {}\n", state.pass));
    text.push_str(&format!(
        "machine: {} {} {} cpus {} memory_bytes {}\n\n",
        row.machine.chip,
        row.machine.arch,
        row.machine.os,
        row.machine.logical_cpus,
        row.machine
            .memory_bytes
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unknown".into())
    ));
    text.push_str("## Numbers\n\n");
    text.push_str("| metric | axis | value | band | src |\n");
    text.push_str("| --- | --- | --- | --- | --- |\n");
    for value in &row.values {
        let shown = value
            .v
            .map(|number| number.to_string())
            .unwrap_or_else(|| "-".into());
        text.push_str(&format!(
            "| {} | {} | {shown} | {} | {} |\n",
            value.id, value.axis, value.band, value.src
        ));
    }
    text.push_str("\n## Audit cost\n\n");
    text.push_str(&format!(
        "wall_s: {}\ntokens: {}\npeak_rss_kb: {}\njobs: {}\n",
        row.audit.wall_s,
        row.audit
            .tokens
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into()),
        row.audit
            .peak_rss_kb
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into()),
        row.audit.jobs
    ));
    text.push_str("\n## Quality\n\n");
    text.push_str(&row.quality);
    text.push_str("\n\n## Notes\n\n");
    if notes.is_empty() {
        text.push_str("none\n");
    } else {
        for note in notes {
            text.push_str("- ");
            text.push_str(note);
            text.push('\n');
        }
    }
    if !cfg.skills.sweep.is_empty() || !cfg.skills.fix.is_empty() {
        text.push_str("\n## Skills named by this repo\n\n");
        text.push_str(&format!("sweep: {}\n", cfg.skills.sweep.join(", ")));
        text.push_str(&format!("fix: {}\n", cfg.skills.fix.join(", ")));
        text.push_str(&format!("escalate_via: {}\n", cfg.skills.escalate_via));
    }
    text.push_str("\n## Verdict\n\n");
    text.push_str(
        "Measurements are above. Judge a change with `qpass gate --base <run> --head <run>`.\n",
    );
    write_atomic_text(&out.join("REPORT.md"), &text)
}

fn report_from(state: &State, out: &Path, resumed: bool, notes: Vec<String>) -> RunReport {
    // This run's own row, never the last row in the log: a run that stopped
    // before its record step must not report an older run's quality.
    let quality = read_jsonl(&out.join("metrics.jsonl"))
        .unwrap_or_default()
        .iter()
        .rev()
        .filter_map(|line| parse_metrics(line).ok())
        .find(|row| row.run_id == state.run_id)
        .map(|row| row.quality)
        .unwrap_or_else(|| "unmeasured".to_string());
    RunReport {
        run_id: state.run_id.clone(),
        finished: state.finished,
        noop: state.noop,
        budget_exceeded: state.budget_exceeded,
        invalid_output: state.invalid_output,
        quality,
        resumed,
        out: out.display().to_string(),
        notes,
    }
}

fn run_dir(out: &Path, run_id: &str) -> PathBuf {
    out.join("runs").join(run_id)
}

fn save_state(path: &Path, state: &State) -> Result<()> {
    let text = serde_json::to_string_pretty(state).map_err(|err| msg(format!("json: {err}")))?;
    write_atomic_text(path, &text)
}

fn read_state(path: &Path) -> Result<Option<State>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = util::read_to_string(path)?;
    Ok(Some(parse_state(&text)?))
}

fn load_findings(path: &Path) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for line in read_jsonl(path)? {
        out.push(parse_finding(&line)?);
    }
    Ok(out)
}

fn load_metric_rows(path: &Path) -> Result<Vec<MetricsRow>> {
    let mut out = Vec::new();
    for line in read_jsonl(path)? {
        out.push(parse_metrics(&line)?);
    }
    Ok(out)
}

fn write_findings(path: &Path, findings: &[Finding]) -> Result<()> {
    let mut text = String::new();
    for finding in findings {
        let line = serde_json::to_string(finding).map_err(|err| msg(format!("json: {err}")))?;
        text.push_str(&line);
        text.push('\n');
    }
    write_atomic_text(path, &text)
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    if path.exists() {
        Ok(Some(util::read_to_string(path)?))
    } else {
        Ok(None)
    }
}

fn git_head(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn split_argv(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(mark) = quote {
            if ch == mark {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{run, split_argv, RunOpts};
    use std::fs;

    #[test]
    fn quotes_split_without_a_shell() {
        assert_eq!(
            split_argv("cargo test -- --exact \"name with spaces\""),
            vec!["cargo", "test", "--", "--exact", "name with spaces"]
        );
    }

    #[test]
    fn resume_after_a_finished_run_is_a_noop() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            crate::init::template_generic(),
        )
        .expect("cfg");
        fs::write(dir.path().join("readme.txt"), b"hello").expect("file");
        let opts = RunOpts {
            root: dir.path().to_path_buf(),
            pass: "daily".into(),
            resume: false,
            fresh: false,
            jobs: Some(1),
            budget_sec: Some(60),
            tokens: Some(3),
            offline: true,
        };
        let first = run(&opts).expect("run");
        assert!(first.finished, "{first:?}");
        let mut again = opts.clone();
        again.resume = true;
        let second = run(&again).expect("resume");
        assert_eq!(first.run_id, second.run_id);
        let metrics =
            fs::read_to_string(dir.path().join(".qpass").join("metrics.jsonl")).expect("metrics");
        assert_eq!(metrics.lines().filter(|line| !line.is_empty()).count(), 1);
    }

    fn metrics_row(
        run_id: &str,
        values: Vec<crate::model::MetricValue>,
    ) -> crate::model::MetricsRow {
        let machine = crate::machine::Machine::detect().stamp;
        crate::model::MetricsRow {
            schema: crate::model::SCHEMA_METRICS.into(),
            audit_type: "software".into(),
            run_id: run_id.into(),
            scope: "workspace".into(),
            at: "2026-11-09T00:00:00Z".into(),
            pass: "full".into(),
            machine,
            values,
            quality: "pass".into(),
            audit: crate::model::AuditCost {
                wall_s: 1.0,
                tokens: None,
                peak_rss_kb: None,
                jobs: 1,
                checks: Vec::new(),
            },
        }
    }

    fn value(id: &str, axis: &str, counted: bool, v: f64, band: f64) -> crate::model::MetricValue {
        crate::model::MetricValue {
            id: id.into(),
            axis: axis.into(),
            direction: "lower".into(),
            counted,
            quality_check: false,
            shadow: false,
            v: Some(v),
            band,
            spread: 0.0,
            src: "measured".into(),
            why: None,
            noisy: false,
            tolerance: 0.0,
        }
    }

    #[test]
    fn the_band_is_a_percent_of_the_baseline_not_of_the_head() {
        // 5% of the 100 s baseline is 5 s. Head took 105.2 s: a regression, even
        // though 5% of the slower head (5.26 s) would cover it.
        let cfg = crate::config::Config::load_str("schema = \"qpass.config.v1\"\n").expect("cfg");
        let base = metrics_row(
            "base",
            vec![
                value("build_s", "speed", false, 100.0, 5.0),
                value("bytes", "size", true, 100.0, 0.0),
            ],
        );
        let head = metrics_row(
            "head",
            vec![
                value("build_s", "speed", false, 105.2, 5.26),
                value("bytes", "size", true, 90.0, 0.0),
            ],
        );
        let verdict = super::judge_rows(&cfg, &base, &head);
        assert!(
            matches!(verdict, crate::gate::Verdict::Fail { .. }),
            "{verdict:?}"
        );
    }

    #[test]
    fn runs_of_different_audit_types_are_not_compared() {
        let cfg = crate::config::Config::load_str("schema = \"qpass.config.v1\"\n").expect("cfg");
        let base = metrics_row("base", vec![value("bytes", "size", true, 100.0, 0.0)]);
        let mut head = metrics_row("head", vec![value("bytes", "size", true, 90.0, 0.0)]);
        head.audit_type = "ui".into();
        let verdict = super::judge_rows(&cfg, &base, &head);
        assert!(
            matches!(verdict, crate::gate::Verdict::CannotJudge { ref reasons } if reasons.iter().any(|r| r.contains("audit type"))),
            "{verdict:?}"
        );
    }

    #[test]
    fn previous_skips_a_run_of_another_audit_type() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            "schema = \"qpass.config.v1\"\n",
        )
        .expect("cfg");
        let out = dir.path().join(".qpass");
        fs::create_dir_all(&out).expect("out");
        let older = metrics_row("older", vec![value("bytes", "size", true, 100.0, 0.0)]);
        let mut other = metrics_row("other", vec![value("bytes", "size", true, 100.0, 0.0)]);
        other.audit_type = "ui".into();
        let head = metrics_row("head", vec![value("bytes", "size", true, 90.0, 0.0)]);
        let mut text = String::new();
        for row in [&older, &other, &head] {
            text.push_str(&serde_json::to_string(row).expect("json"));
            text.push('\n');
        }
        fs::write(out.join("metrics.jsonl"), text).expect("log");
        let report = super::gate_at(dir.path(), "previous", "latest", "audit").expect("gate");
        assert_eq!(report.base, "older", "{report:?}");
        assert_eq!(report.verdict, "pass", "{report:?}");
    }

    #[test]
    fn timed_and_memory_metrics_run_alone() {
        let cfg = crate::config::Config::load_str(
            "schema = \"qpass.config.v1\"\n\
             [[metrics]]\nid = \"startup_s\"\naxis = \"speed\"\ncommand = [\"my-binary\", \"--version\"]\nparse = \"wall\"\n\
             [[metrics]]\nid = \"startup_kb\"\naxis = \"size\"\ncommand = [\"my-binary\", \"--version\"]\nparse = \"rss\"\n\
             [[metrics]]\nid = \"lint_ok\"\naxis = \"quality\"\ncommand = [\"my-linter\"]\nparse = \"exit_ok\"\n",
        )
        .expect("cfg");
        assert!(super::is_exclusive(&cfg.metrics[0]));
        assert!(super::is_exclusive(&cfg.metrics[1]));
        assert!(!super::is_exclusive(&cfg.metrics[2]));
    }

    #[test]
    fn measuring_does_not_grow_a_pending_sites_file() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            "schema = \"qpass.config.v1\"\n\
             [[metrics]]\nid = \"panic_count\"\naxis = \"anti_fragility\"\ncounted = true\nkind = \"native\"\nnative = \"panic_count\"\n",
        )
        .expect("cfg");
        fs::write(
            dir.path().join("lib.rs"),
            "fn f(v: Option<u8>) -> u8 { v.unwrap() }\n",
        )
        .expect("src");
        super::measure_at(dir.path(), None, None, true, Some(1)).expect("measure");
        assert!(!dir
            .path()
            .join(".qpass")
            .join("pending-sites.json")
            .exists());
    }

    #[test]
    fn a_plugin_path_that_does_not_exist_is_an_error() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            "schema = \"qpass.config.v1\"\n[[plugins]]\nid = \"desktop\"\nkind = \"command\"\npath = \"apps/desktpo\"\n",
        )
        .expect("cfg");
        let err = super::load_cfg(dir.path()).expect_err("missing plugin path");
        assert!(err.to_string().contains("apps/desktpo"), "{err}");
    }

    #[test]
    fn stale_lock_is_taken_over() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            "schema = \"qpass.config.v1\"\n",
        )
        .expect("cfg");
        let opts = RunOpts {
            root: dir.path().to_path_buf(),
            pass: "daily".into(),
            resume: false,
            fresh: false,
            jobs: Some(1),
            budget_sec: Some(30),
            tokens: None,
            offline: true,
        };
        let first = run(&opts).expect("run");
        assert!(first.finished, "{first:?}");
        let state_path = dir.path().join(".qpass").join("state.json");
        let mut text = fs::read_to_string(&state_path).expect("state");
        text = text.replace("\"finished\": true", "\"finished\": false");
        text = text.replace("\"lock\": null", "\"lock\": {\"pid\": 4294967294, \"host\": \"old\", \"expires\": \"1970-01-01T00:00:00Z\"}");
        // Steps stay done, so resume finishes without new metrics. Clear close so it re-closes.
        text = text.replace("\"close\": true", "\"close\": false");
        fs::write(&state_path, text).expect("rewrite");
        let second = run(&opts).expect("takeover");
        assert!(second.finished);
        let state = fs::read_to_string(&state_path).expect("state");
        assert!(state.contains("took over"));
    }

    #[test]
    fn step_scope_does_not_noop_after_unfinished_prior_or_fresh() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            crate::init::template_generic(),
        )
        .expect("cfg");
        fs::write(dir.path().join("readme.txt"), b"hello").expect("file");
        let cfg = super::load_cfg(dir.path()).expect("load");
        let hashes = super::scope_hashes(dir.path(), &cfg).expect("hashes");
        let machine = crate::machine::Machine::detect();
        let opts = RunOpts {
            root: dir.path().to_path_buf(),
            pass: "daily".into(),
            resume: false,
            fresh: false,
            jobs: Some(1),
            budget_sec: Some(60),
            tokens: None,
            offline: true,
        };

        let mut unfinished = super::new_state(&cfg, &machine, &opts);
        unfinished.hashes = hashes.clone();
        unfinished.finished = false;
        let mut s1 = super::new_state(&cfg, &machine, &opts);
        super::step_scope(dir.path(), &cfg, &mut s1, Some(&unfinished), false).expect("scope");
        assert!(!s1.noop, "unfinished prior must not cause noop");

        let mut budget_hit = super::new_state(&cfg, &machine, &opts);
        budget_hit.hashes = hashes.clone();
        budget_hit.finished = true;
        budget_hit.budget_exceeded = true;
        let mut s2 = super::new_state(&cfg, &machine, &opts);
        super::step_scope(dir.path(), &cfg, &mut s2, Some(&budget_hit), false).expect("scope");
        assert!(!s2.noop, "budget-exceeded prior must not cause noop");

        let mut finished = super::new_state(&cfg, &machine, &opts);
        finished.hashes = hashes;
        finished.finished = true;
        let mut s3 = super::new_state(&cfg, &machine, &opts);
        super::step_scope(dir.path(), &cfg, &mut s3, Some(&finished), true).expect("scope");
        assert!(!s3.noop, "--fresh must not cause noop");

        let mut s4 = super::new_state(&cfg, &machine, &opts);
        super::step_scope(dir.path(), &cfg, &mut s4, Some(&finished), false).expect("scope");
        assert!(s4.noop, "finished prior with unchanged hashes should noop");
    }

    #[test]
    fn replay_filters_noops_audit_types_and_machines() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(
            dir.path().join("qpass.toml"),
            "schema = \"qpass.config.v1\"\n",
        )
        .expect("cfg");
        let cand = dir.path().join("thresholds.toml");
        fs::write(
            &cand,
            "schema = \"qpass.thresholds.v1\"\nnoise_percent = 20.0\n",
        )
        .expect("cand");
        let out = dir.path().join(".qpass");
        fs::create_dir_all(&out).expect("out");

        // Interleave a noop row, another audit_type, and another machine between two
        // valid software runs on the same machine where widening 5% -> 20% loosens a fail.
        let r1 = metrics_row(
            "r1",
            vec![
                value("lat", "speed", false, 100.0, 5.0),
                crate::model::MetricValue {
                    direction: "higher".into(),
                    ..value("ops", "performance", true, 100.0, 5.0)
                },
            ],
        );
        let noop = metrics_row("r-noop", vec![super::noop_value()]);
        let mut other_type = metrics_row("r-ui", vec![value("lat", "speed", false, 50.0, 2.5)]);
        other_type.audit_type = "ui".into();
        let mut other_machine = metrics_row(
            "r-other-box",
            vec![value("lat", "speed", false, 200.0, 10.0)],
        );
        other_machine.machine.fingerprint = "other-machine-fp".into();
        let r2 = metrics_row(
            "r2",
            vec![
                value("lat", "speed", false, 110.0, 0.0),
                crate::model::MetricValue {
                    direction: "higher".into(),
                    ..value("ops", "performance", true, 140.0, 0.0)
                },
            ],
        );
        let mut text = String::new();
        for row in [&r1, &noop, &other_type, &other_machine, &r2] {
            text.push_str(&serde_json::to_string(row).expect("json"));
            text.push('\n');
        }
        fs::write(out.join("metrics.jsonl"), text).expect("log");

        let report = super::replay_at(dir.path(), &cand).expect("replay");
        assert_eq!(report.verdict, "fail", "{report:?}");

        // Cross-machine-only rows must not pair against each other.
        let mut m1 = r1;
        m1.machine.fingerprint = "fp-1".into();
        let mut m2 = r2;
        m2.machine.fingerprint = "fp-2".into();
        let text = format!(
            "{}\n{}\n",
            serde_json::to_string(&m1).expect("json"),
            serde_json::to_string(&m2).expect("json")
        );
        fs::write(out.join("metrics.jsonl"), text).expect("log");
        let report = super::replay_at(dir.path(), &cand).expect("replay");
        assert_eq!(report.verdict, "cannot_judge", "{report:?}");
    }
}
