//! Versioned JSON records. Readers accept the current schema and refuse a newer one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const SCHEMA_FINDING: &str = "qpass.finding.v1";
pub const SCHEMA_METRICS: &str = "qpass.metrics.v1";
pub const SCHEMA_STATE: &str = "qpass.state.v1";
pub const SCHEMA_CLI: &str = "qpass.cli.v1";
pub const SCHEMA_CONFIG: &str = "qpass.config.v1";
pub const SCHEMA_PROPOSAL: &str = "qpass.proposal.v1";
pub const SCHEMA_THRESHOLD: &str = "qpass.thresholds.v1";

use crate::util::{msg, Result};

pub fn require_schema(found: &str, expected: &str) -> Result<()> {
    if found == expected {
        Ok(())
    } else {
        Err(msg(format!(
            "unknown schema {found}; this tool reads {expected}"
        )))
    }
}

/// Identity recorded with every metrics row. The fingerprint ignores load and pressure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineStamp {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub chip: String,
    pub os_version: String,
    pub logical_cpus: u32,
    #[serde(default)]
    pub perf_logical: Option<u32>,
    #[serde(default)]
    pub perf_physical: Option<u32>,
    #[serde(default)]
    pub eff_logical: Option<u32>,
    #[serde(default)]
    pub eff_physical: Option<u32>,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    pub pressure: String,
    #[serde(default)]
    pub load: Option<f64>,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockInfo {
    pub pid: u32,
    pub host: String,
    pub expires: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditCost {
    pub wall_s: f64,
    #[serde(default)]
    pub tokens: Option<u64>,
    #[serde(default)]
    pub peak_rss_kb: Option<f64>,
    pub jobs: u32,
    /// Precision inputs for each check: confirmed, refuted, fixes that held, later regressions.
    #[serde(default)]
    pub checks: Vec<CheckStatRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckStatRow {
    pub check: String,
    #[serde(default)]
    pub precision: Option<f64>,
    pub confirmed: u32,
    pub refuted: u32,
    pub held: u32,
    pub regressed: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricValue {
    pub id: String,
    pub axis: String,
    /// `higher` or `lower`.
    pub direction: String,
    pub counted: bool,
    pub quality_check: bool,
    #[serde(default)]
    pub shadow: bool,
    pub v: Option<f64>,
    pub band: f64,
    pub spread: f64,
    /// `measured`, `cache`, or `unmeasured`.
    pub src: String,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub noisy: bool,
    #[serde(default)]
    pub tolerance: f64,
}

impl MetricValue {
    pub fn is_measured(&self) -> bool {
        matches!(self.src.as_str(), "measured" | "cache") && self.v.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsRow {
    pub schema: String,
    pub audit_type: String,
    pub run_id: String,
    pub scope: String,
    pub at: String,
    pub pass: String,
    pub machine: MachineStamp,
    pub values: Vec<MetricValue>,
    /// `pass`, `fail`, or `unmeasured`.
    pub quality: String,
    pub audit: AuditCost,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub schema: String,
    pub audit_type: String,
    pub id: String,
    pub fp: String,
    pub rule: String,
    pub check: String,
    pub path: String,
    pub line: u32,
    pub severity: String,
    pub verdict: String,
    pub status: String,
    pub axes: BTreeMap<String, i8>,
    pub metric: String,
    pub predicted: String,
    pub repro: String,
    pub route: String,
    pub seen: Vec<String>,
    #[serde(default)]
    pub fix: Option<String>,
    pub held: u32,
    #[serde(default)]
    pub waiver: Option<String>,
    #[serde(default)]
    pub shadow: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub schema: String,
    pub audit_type: String,
    pub run_id: String,
    pub pass: String,
    pub step: String,
    pub started: String,
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub last_run_sha: Option<String>,
    pub steps: BTreeMap<String, bool>,
    #[serde(default)]
    pub lock: Option<LockInfo>,
    pub hashes: BTreeMap<String, String>,
    pub finished: bool,
    pub budget_sec: u64,
    pub budget_exceeded: bool,
    pub invalid_output: bool,
    pub machine: MachineStamp,
    #[serde(default)]
    pub takeover: Vec<String>,
    #[serde(default)]
    pub noop: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub schema: String,
    pub check: String,
    pub action: String,
    pub escalate: bool,
    pub apply: bool,
    pub reason: String,
}

pub fn parse_finding(line: &str) -> Result<Finding> {
    let finding: Finding =
        serde_json::from_str(line).map_err(|err| msg(format!("finding: {err}")))?;
    require_schema(&finding.schema, SCHEMA_FINDING)?;
    validate_finding(&finding)?;
    Ok(finding)
}

pub fn parse_metrics(line: &str) -> Result<MetricsRow> {
    let row: MetricsRow =
        serde_json::from_str(line).map_err(|err| msg(format!("metrics: {err}")))?;
    require_schema(&row.schema, SCHEMA_METRICS)?;
    if !matches!(row.quality.as_str(), "pass" | "fail" | "unmeasured") {
        return Err(msg(format!("metrics quality {}", row.quality)));
    }
    for value in &row.values {
        if !matches!(value.direction.as_str(), "higher" | "lower") {
            return Err(msg(format!("metric {} direction", value.id)));
        }
        if !matches!(value.src.as_str(), "measured" | "cache" | "unmeasured") {
            return Err(msg(format!("metric {} src", value.id)));
        }
    }
    Ok(row)
}

pub fn parse_state(text: &str) -> Result<State> {
    let state: State = serde_json::from_str(text).map_err(|err| msg(format!("state: {err}")))?;
    require_schema(&state.schema, SCHEMA_STATE)?;
    Ok(state)
}

fn validate_finding(finding: &Finding) -> Result<()> {
    if !matches!(
        finding.verdict.as_str(),
        "candidate" | "confirmed" | "refuted" | "shadow"
    ) {
        return Err(msg(format!("finding {} verdict", finding.id)));
    }
    if !matches!(
        finding.status.as_str(),
        "open"
            | "waived"
            | "wontfix"
            | "planned"
            | "escalated"
            | "fixed"
            | "fix_failed"
            | "regressed"
            | "shadow"
    ) {
        return Err(msg(format!("finding {} status", finding.id)));
    }
    if !matches!(
        finding.route.as_str(),
        "routine" | "escalate" | "none" | "shadow"
    ) {
        return Err(msg(format!("finding {} route", finding.id)));
    }
    for (axis, score) in &finding.axes {
        if !(-1..=1).contains(score) {
            return Err(msg(format!(
                "finding {} axis {axis} score {score}",
                finding.id
            )));
        }
    }
    if finding.repro.is_empty() && finding.metric.is_empty() {
        return Err(msg(format!(
            "finding {} needs a repro or a metric",
            finding.id
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        parse_finding, parse_metrics, parse_state, AuditCost, Finding, MachineStamp, MetricValue,
        MetricsRow, State, SCHEMA_FINDING, SCHEMA_METRICS, SCHEMA_STATE,
    };
    use std::collections::BTreeMap;

    fn machine() -> MachineStamp {
        MachineStamp {
            hostname: "host".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            chip: "test".into(),
            os_version: "1".into(),
            logical_cpus: 4,
            perf_logical: None,
            perf_physical: None,
            eff_logical: None,
            eff_physical: None,
            memory_bytes: Some(1024),
            pressure: "normal".into(),
            load: None,
            fingerprint: "abc".into(),
        }
    }

    fn finding() -> Finding {
        let mut axes = BTreeMap::new();
        axes.insert("quality".into(), 0);
        axes.insert("size".into(), -1);
        Finding {
            schema: SCHEMA_FINDING.into(),
            audit_type: "software".into(),
            id: "q-1".into(),
            fp: "fp".into(),
            rule: "r".into(),
            check: "c".into(),
            path: "src/lib.rs".into(),
            line: 3,
            severity: "low".into(),
            verdict: "confirmed".into(),
            status: "open".into(),
            axes,
            metric: "bytes".into(),
            predicted: "+1 byte".into(),
            repro: "scan:panic_count".into(),
            route: "none".into(),
            seen: vec!["2026-11-08".into()],
            fix: None,
            held: 0,
            waiver: None,
            shadow: false,
        }
    }

    #[test]
    fn records_round_trip() {
        let finding = finding();
        let text = serde_json::to_string(&finding).expect("ser");
        assert_eq!(parse_finding(&text).expect("de"), finding);

        let row = MetricsRow {
            schema: SCHEMA_METRICS.into(),
            audit_type: "software".into(),
            run_id: "q-1".into(),
            scope: "workspace".into(),
            at: "2026-11-08T00:00:00Z".into(),
            pass: "daily".into(),
            machine: machine(),
            values: vec![MetricValue {
                id: "bytes".into(),
                axis: "size".into(),
                direction: "lower".into(),
                counted: true,
                quality_check: false,
                shadow: false,
                v: Some(10.0),
                band: 0.0,
                spread: 0.0,
                src: "measured".into(),
                why: None,
                noisy: false,
                tolerance: 0.0,
            }],
            quality: "pass".into(),
            audit: AuditCost {
                wall_s: 0.1,
                tokens: None,
                peak_rss_kb: Some(12.0),
                jobs: 1,
                checks: Vec::new(),
            },
        };
        let text = serde_json::to_string(&row).expect("ser");
        assert_eq!(parse_metrics(&text).expect("de"), row);

        let state = State {
            schema: SCHEMA_STATE.into(),
            audit_type: "software".into(),
            run_id: "q-1".into(),
            pass: "daily".into(),
            step: "scope".into(),
            started: "2026-11-08T00:00:00Z".into(),
            head: None,
            last_run_sha: None,
            steps: BTreeMap::new(),
            lock: None,
            hashes: BTreeMap::new(),
            finished: false,
            budget_sec: 10,
            budget_exceeded: false,
            invalid_output: false,
            machine: machine(),
            takeover: Vec::new(),
            noop: false,
        };
        let text = serde_json::to_string(&state).expect("ser");
        assert_eq!(parse_state(&text).expect("de"), state);
    }

    #[test]
    fn unknown_schema_and_field_are_refused() {
        let mut sample = finding();
        sample.schema = "qpass.finding.v9".into();
        let text = serde_json::to_string(&sample).expect("ser");
        assert!(parse_finding(&text).is_err());

        let mut value = serde_json::to_value(finding()).expect("value");
        value
            .as_object_mut()
            .expect("obj")
            .insert("extra".into(), serde_json::json!(1));
        assert!(parse_finding(&value.to_string()).is_err());
    }
}
