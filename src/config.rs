//! `qpass.toml`. Axes, budgets, plugins, and routing rules are data. Missing pieces
//! fall back to the five QPASS axes and the built-in escalation list.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::model::SCHEMA_CONFIG;
use crate::util::{msg, read_to_string, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_schema")]
    pub schema: String,
    #[serde(default = "default_audit_type")]
    pub audit_type: String,
    #[serde(default)]
    pub budgets: Budgets,
    #[serde(default)]
    pub noise: Noise,
    #[serde(default)]
    pub machine: MachinePolicy,
    #[serde(default)]
    pub paths: PathsCfg,
    #[serde(default)]
    pub scope: ScopeCfg,
    #[serde(default)]
    pub passes: PassesCfg,
    #[serde(default)]
    pub axes: Vec<AxisCfg>,
    #[serde(default)]
    pub routing: RoutingCfg,
    #[serde(default)]
    pub skills: SkillsCfg,
    #[serde(default)]
    pub plugins: Vec<PluginCfg>,
    #[serde(default)]
    pub metrics: Vec<MetricCfg>,
    #[serde(default)]
    pub checks: Vec<CheckCfg>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    #[serde(default = "default_daily")]
    pub daily_sec: u64,
    #[serde(default = "default_full")]
    pub full_sec: u64,
    #[serde(default = "default_grace")]
    pub lock_grace_sec: u64,
    #[serde(default = "default_timeout")]
    pub command_timeout_sec: u64,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            daily_sec: default_daily(),
            full_sec: default_full(),
            lock_grace_sec: default_grace(),
            command_timeout_sec: default_timeout(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Noise {
    #[serde(default = "default_percent")]
    pub percent: f64,
}

impl Default for Noise {
    fn default() -> Self {
        Self {
            percent: default_percent(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachinePolicy {
    /// Refuse to compare rows whose machine fingerprint differs.
    #[serde(default = "default_true")]
    pub require_same: bool,
}

impl Default for MachinePolicy {
    fn default() -> Self {
        Self { require_same: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathsCfg {
    #[serde(default = "default_out")]
    pub out: String,
}

impl Default for PathsCfg {
    fn default() -> Self {
        Self { out: default_out() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeCfg {
    #[serde(default = "default_ignore")]
    pub ignore: Vec<String>,
}

impl Default for ScopeCfg {
    fn default() -> Self {
        Self {
            ignore: default_ignore(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PassesCfg {
    #[serde(default = "default_daily_tiers")]
    pub daily_tiers: Vec<u8>,
    #[serde(default = "default_full_tiers")]
    pub full_tiers: Vec<u8>,
}

impl Default for PassesCfg {
    fn default() -> Self {
        Self {
            daily_tiers: default_daily_tiers(),
            full_tiers: default_full_tiers(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AxisCfg {
    pub id: String,
    #[serde(default = "default_true")]
    pub higher_is_better: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutingCfg {
    #[serde(default = "default_max_files")]
    pub max_files: u64,
    #[serde(default = "default_max_lines")]
    pub max_lines: u64,
    #[serde(default = "default_max_crates")]
    pub max_crates: u64,
    #[serde(default = "default_true")]
    pub require_test: bool,
    #[serde(default)]
    pub forbid: Vec<String>,
    #[serde(default)]
    pub escalate: Vec<EscalateRule>,
    #[serde(default)]
    pub facts: FactGlobs,
}

impl Default for RoutingCfg {
    fn default() -> Self {
        Self {
            max_files: default_max_files(),
            max_lines: default_max_lines(),
            max_crates: default_max_crates(),
            require_test: true,
            forbid: Vec::new(),
            escalate: Vec::new(),
            facts: FactGlobs::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct FactGlobs {
    #[serde(default)]
    pub security: Vec<String>,
    #[serde(default)]
    pub model_input: Vec<String>,
    #[serde(default)]
    pub hot_path: Vec<String>,
    #[serde(default)]
    pub gate: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EscalateRule {
    pub id: String,
    pub when: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SkillsCfg {
    #[serde(default)]
    pub sweep: Vec<String>,
    #[serde(default)]
    pub fix: Vec<String>,
    #[serde(default)]
    pub escalate_via: String,
    #[serde(default)]
    pub lesson: String,
    /// Repo-specific pointers (a budgets note, a replay command). The tool stores them; it does not interpret them.
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginCfg {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricCfg {
    pub id: String,
    pub axis: String,
    /// `higher`, `lower`, or empty to use the axis default.
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub tier: u8,
    #[serde(default)]
    pub counted: bool,
    #[serde(default)]
    pub quality_check: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub shadow: bool,
    /// Under `qpass gate --mode build` this metric is shown but not judged:
    /// source size that a feature build grows on purpose. Audit mode ignores it.
    #[serde(default)]
    pub report_only_in_build: bool,
    /// `Some(true)` forces a solo run. `None` means cargo commands run solo.
    #[serde(default)]
    pub exclusive: Option<bool>,
    /// `command`, `native`, `file`, or `scan`.
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub native: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub scan: String,
    #[serde(default)]
    pub parse: ParseCfg,
    /// Comma-separated paths relative to the repo root. Empty means the whole repo.
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub plugin: String,
    /// `0` selects the automatic repeat count.
    #[serde(default)]
    pub repeats: u32,
    /// A file, relative to the repo root, whose modification time is set to
    /// now before each timed repeat, after one untimed warm-up run. On a build
    /// command this times an incremental rebuild: that file's crate and every
    /// crate that depends on it recompile, each repeat the same work.
    #[serde(default)]
    pub touch: String,
    #[serde(default)]
    pub tolerance: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckCfg {
    pub id: String,
    /// `active` or `shadow`.
    #[serde(default = "default_mode")]
    pub mode: String,
    pub axis: String,
    #[serde(default)]
    pub tier: u8,
    #[serde(default = "default_kind_scan")]
    pub kind: String,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub scan: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub parse: ParseCfg,
    #[serde(default)]
    pub rule: String,
    /// Promoting or demoting this check would change what the gate counts.
    #[serde(default)]
    pub gates: bool,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub exclusive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParseCfg {
    Simple(String),
    Table(ParseTable),
}

impl Default for ParseCfg {
    fn default() -> Self {
        Self::Simple(String::new())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParseTable {
    pub kind: String,
    #[serde(default)]
    pub pattern: String,
    #[serde(default = "default_group")]
    pub group: usize,
    #[serde(default)]
    pub path: String,
    /// `sum` or `first`.
    #[serde(default = "default_reduce")]
    pub reduce: String,
    /// `exit_ok` or `exit_fail` when the pattern does not match.
    #[serde(default)]
    pub fallback: String,
}

fn default_schema() -> String {
    SCHEMA_CONFIG.to_string()
}
fn default_audit_type() -> String {
    "software".to_string()
}
fn default_daily() -> u64 {
    1200
}
fn default_full() -> u64 {
    5400
}
fn default_grace() -> u64 {
    600
}
fn default_timeout() -> u64 {
    180
}
fn default_percent() -> f64 {
    5.0
}
fn default_true() -> bool {
    true
}
fn default_out() -> String {
    ".qpass".to_string()
}
fn default_ignore() -> Vec<String> {
    ["target", ".git", "node_modules", ".qpass", "dist"]
        .into_iter()
        .map(str::to_string)
        .collect()
}
fn default_daily_tiers() -> Vec<u8> {
    vec![0, 1]
}
fn default_full_tiers() -> Vec<u8> {
    vec![0, 1, 2]
}
fn default_max_files() -> u64 {
    3
}
fn default_max_lines() -> u64 {
    150
}
fn default_max_crates() -> u64 {
    1
}
fn default_kind() -> String {
    "command".to_string()
}
fn default_kind_scan() -> String {
    "scan".to_string()
}
fn default_mode() -> String {
    "active".to_string()
}
fn default_group() -> usize {
    1
}
fn default_reduce() -> String {
    "sum".to_string()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read_to_string(path)?;
        Self::load_str(&text).map_err(|err| msg(format!("{}: {err}", path.display())))
    }

    pub fn load_str(text: &str) -> Result<Self> {
        let mut cfg: Self = toml::from_str(text).map_err(|err| msg(format!("config: {err}")))?;
        if cfg.schema != SCHEMA_CONFIG {
            return Err(msg(format!("unknown config schema {}", cfg.schema)));
        }
        cfg.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn normalize(&mut self) {
        if self.audit_type.is_empty() {
            self.audit_type = default_audit_type();
        }
        if self.axes.is_empty() {
            self.axes = default_axes();
        }
        if self.routing.escalate.is_empty() {
            self.routing.escalate = default_escalate();
        }
        if self.routing.forbid.is_empty() {
            self.routing.forbid = vec!["**/Cargo.toml".into(), "**/Cargo.lock".into()];
        }
        if self.plugins.is_empty() {
            self.plugins.push(PluginCfg {
                id: "command".into(),
                kind: "command".into(),
                path: String::new(),
            });
        }
        for metric in &mut self.metrics {
            if metric.direction.is_empty() {
                metric.direction = default_direction(&metric.axis, &self.axes);
            }
        }
    }

    /// Refuse a config whose mistakes would otherwise read as numbers: an
    /// undeclared axis (its direction would default to higher-is-better), a
    /// repeated id (the gate would compare only the first), and a native,
    /// parser or check this tool cannot run (it would never report).
    pub(crate) fn validate(&self) -> Result<()> {
        if crate::audit_type::find(&self.audit_type).is_none() {
            let known: Vec<String> = crate::audit_type::AUDIT_TYPES
                .iter()
                .map(|kind| {
                    let reserved = if kind.implemented { "" } else { "reserved: " };
                    format!("{} ({reserved}{})", kind.id, kind.summary)
                })
                .collect();
            return Err(msg(format!(
                "audit_type {} is not known; known: {}",
                self.audit_type,
                known.join("; ")
            )));
        }
        let mut ids = std::collections::BTreeSet::new();
        for metric in &self.metrics {
            check_direction(&metric.direction, &metric.id)?;
            check_kind(&metric.kind, &metric.id)?;
            if !self.axes.iter().any(|axis| axis.id == metric.axis) {
                return Err(msg(format!(
                    "metric {} axis {} is not declared in [[axes]]",
                    metric.id, metric.axis
                )));
            }
            if !ids.insert(metric.id.as_str()) {
                return Err(msg(format!("metric id {} is used twice", metric.id)));
            }
            let native = match metric.kind.as_str() {
                "native" => Some(metric.native.as_str()),
                "scan" => Some(metric.scan.as_str()),
                _ => None,
            };
            if let Some(native) = native {
                if let Some((_, why)) = crate::natives::REMOVED
                    .iter()
                    .find(|(name, _)| *name == native)
                {
                    return Err(msg(format!(
                        "metric {} native {native} was removed: {why}",
                        metric.id
                    )));
                }
                if !crate::natives::NATIVES.contains(&native) {
                    return Err(msg(format!(
                        "metric {} native {native} is not known",
                        metric.id
                    )));
                }
            }
            check_parse(&metric.parse, &metric.id)?;
        }
        for check in &self.checks {
            if !matches!(check.mode.as_str(), "active" | "shadow") {
                return Err(msg(format!(
                    "check {} mode must be active or shadow",
                    check.id
                )));
            }
            if check.kind != "scan" || !crate::natives::SCANS.contains(&check.scan.as_str()) {
                return Err(msg(format!(
                    "check {} must be kind = \"scan\" with scan one of {}; got kind {} scan {}. \
                     Run a command as a metric with quality_check instead",
                    check.id,
                    crate::natives::SCANS.join(", "),
                    check.kind,
                    check.scan
                )));
            }
        }
        if self.noise.percent < 0.0 {
            return Err(msg("noise.percent must be >= 0"));
        }
        Ok(())
    }

    pub fn tiers_for(&self, pass: &str) -> Vec<u8> {
        if pass == "full" {
            self.passes.full_tiers.clone()
        } else {
            self.passes.daily_tiers.clone()
        }
    }

    pub fn budget_for(&self, pass: &str) -> u64 {
        if pass == "full" {
            self.budgets.full_sec
        } else {
            self.budgets.daily_sec
        }
    }

    pub fn higher(&self, axis: &str, direction: &str) -> bool {
        if direction == "lower" {
            return false;
        }
        if direction == "higher" {
            return true;
        }
        self.axes
            .iter()
            .find(|item| item.id == axis)
            .map(|item| item.higher_is_better)
            .unwrap_or(true)
    }
}

fn check_direction(direction: &str, id: &str) -> Result<()> {
    if matches!(direction, "higher" | "lower") {
        Ok(())
    } else {
        Err(msg(format!(
            "metric {id} direction must be higher or lower"
        )))
    }
}

fn check_kind(kind: &str, id: &str) -> Result<()> {
    if matches!(kind, "command" | "native" | "file" | "scan") {
        Ok(())
    } else {
        Err(msg(format!("metric {id} kind {kind} is not known")))
    }
}

fn check_parse(parse: &ParseCfg, id: &str) -> Result<()> {
    let (kind, reduce, fallback) = match parse {
        ParseCfg::Simple(kind) => (kind.as_str(), "sum", ""),
        ParseCfg::Table(table) => (
            table.kind.as_str(),
            table.reduce.as_str(),
            table.fallback.as_str(),
        ),
    };
    if !crate::parse::PARSERS.contains(&kind) {
        return Err(msg(format!("metric {id} parser {kind} is not known")));
    }
    if !matches!(reduce, "sum" | "first" | "count") {
        return Err(msg(format!("metric {id} reduce {reduce} is not known")));
    }
    if !matches!(fallback, "" | "exit_ok" | "exit_fail") {
        return Err(msg(format!("metric {id} fallback {fallback} is not known")));
    }
    Ok(())
}

pub fn default_direction(axis: &str, axes: &[AxisCfg]) -> String {
    let higher = axes
        .iter()
        .find(|item| item.id == axis)
        .map(|item| item.higher_is_better)
        .unwrap_or(true);
    if higher {
        "higher".to_string()
    } else {
        "lower".to_string()
    }
}

pub fn default_axes() -> Vec<AxisCfg> {
    vec![
        AxisCfg {
            id: "quality".into(),
            higher_is_better: true,
        },
        AxisCfg {
            id: "performance".into(),
            higher_is_better: true,
        },
        AxisCfg {
            id: "anti_fragility".into(),
            higher_is_better: false,
        },
        AxisCfg {
            id: "speed".into(),
            higher_is_better: false,
        },
        AxisCfg {
            id: "size".into(),
            higher_is_better: false,
        },
    ]
}

pub fn default_escalate() -> Vec<EscalateRule> {
    vec![
        rule(
            "pub-or-trait",
            &["pub_item", "trait_change"],
            "Public item or trait change.",
        ),
        rule(
            "manifest",
            &[
                "cargo_toml",
                "cargo_lock",
                "feature",
                "profile",
                "lint",
                "edition",
                "toolchain",
            ],
            "Dependency, feature, profile, lint, edition, or toolchain change.",
        ),
        rule(
            "security-boundary",
            &["security_boundary"],
            "Security-boundary code.",
        ),
        rule("hot-path", &["hot_path"], "Hot-path data or memory layout."),
        rule("model-input", &["model_input"], "Model input change."),
        rule(
            "large",
            &["over_size", "multi_crate"],
            "Larger than a routine change.",
        ),
        rule(
            "predicted-regression",
            &["predicted_regression"],
            "An axis is predicted to regress.",
        ),
        rule(
            "gate-or-escalation",
            &["gate_rule", "escalation_rule"],
            "Changes the gate or the escalation rules. Escalate and do not apply it.",
        ),
    ]
}

fn rule(id: &str, when: &[&str], reason: &str) -> EscalateRule {
    EscalateRule {
        id: id.to_string(),
        when: when.iter().map(|item| (*item).to_string()).collect(),
        reason: reason.to_string(),
    }
}

/// Paths a metric or check named, or the repo root when the field is empty.
pub fn scope_dirs(scope: &str) -> Vec<String> {
    if scope.trim().is_empty() {
        vec![".".to_string()]
    } else {
        scope
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Config;
    use crate::init::{template_generic, template_rust};

    #[test]
    fn templates_and_empty_config_normalize() {
        let rust = Config::load_str(template_rust()).expect("rust template");
        assert!(rust.plugins.iter().any(|plugin| plugin.kind == "rust"));
        let generic = Config::load_str(template_generic()).expect("generic template");
        assert_eq!(generic.audit_type, "software");
        let bare = Config::load_str("schema = \"qpass.config.v1\"\n").expect("bare");
        assert_eq!(bare.axes.len(), 5);
        assert!(!bare.routing.escalate.is_empty());
    }

    fn refused(extra: &str) -> String {
        let text = format!("schema = \"qpass.config.v1\"\n{extra}");
        match Config::load_str(&text) {
            Ok(_) => panic!("accepted: {extra}"),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn a_metric_on_an_undeclared_axis_is_refused() {
        // A typo would otherwise default to higher-is-better, so a slower build reads as better.
        let err = refused(
            "[[metrics]]\nid = \"build_s\"\naxis = \"sped\"\ncommand = [\"cargo\", \"build\"]\nparse = \"wall\"\n",
        );
        assert!(err.contains("sped"), "{err}");
    }

    #[test]
    fn a_repeated_metric_id_is_refused() {
        let err = refused(
            "[[metrics]]\nid = \"bytes\"\naxis = \"size\"\nkind = \"native\"\nnative = \"source_bytes\"\n\
             [[metrics]]\nid = \"bytes\"\naxis = \"size\"\nkind = \"native\"\nnative = \"file_count\"\n",
        );
        assert!(err.contains("bytes"), "{err}");
    }

    #[test]
    fn a_check_the_tool_cannot_run_is_refused() {
        let err = refused(
            "[[checks]]\nid = \"clippy\"\naxis = \"quality\"\nkind = \"command\"\ncommand = [\"cargo\", \"clippy\"]\n",
        );
        assert!(err.contains("clippy"), "{err}");
        let err = refused("[[checks]]\nid = \"dead\"\naxis = \"quality\"\nscan = \"dead_code\"\n");
        assert!(err.contains("dead_code"), "{err}");
    }

    #[test]
    fn an_unknown_native_or_parser_is_refused() {
        let err = refused(
            "[[metrics]]\nid = \"x\"\naxis = \"size\"\nkind = \"native\"\nnative = \"source_byte\"\n",
        );
        assert!(err.contains("source_byte"), "{err}");
        let err = refused(
            "[[metrics]]\nid = \"y\"\naxis = \"speed\"\ncommand = [\"true\"]\nparse = \"walltime\"\n",
        );
        assert!(err.contains("walltime"), "{err}");
    }

    #[test]
    fn an_unknown_audit_type_is_refused() {
        let err = refused("audit_type = \"softwar\"\n");
        assert!(err.contains("softwar"), "{err}");
        assert!(err.contains("software"), "{err}");
        // Reserved types load; the run notes they are not implemented.
        Config::load_str("schema = \"qpass.config.v1\"\naudit_type = \"ui\"\n").expect("ui");
        Config::load_str("schema = \"qpass.config.v1\"\naudit_type = \"model\"\n").expect("model");
    }

    #[test]
    fn a_removed_native_is_refused_with_what_replaces_it() {
        // Each read files left on disk by some earlier build, so its number could not be trusted.
        for native in ["binary_bytes", "criterion", "cargo_timings"] {
            let err = refused(&format!(
                "[[metrics]]\nid = \"x\"\naxis = \"size\"\nkind = \"native\"\nnative = \"{native}\"\n"
            ));
            assert!(err.contains(native), "{err}");
            assert!(err.contains("removed"), "{err}");
        }
    }

    #[test]
    fn skills_and_rust_profile_parse() {
        let raw = r#"
schema = "qpass.config.v1"
audit_type = "software"

[[plugins]]
id = "rust"
kind = "rust"

[skills]
sweep = ["audit-rust", "audit-tests"]
fix = ["fix-cleanup"]
escalate_via = "review-escalate"
"#;
        let cfg = Config::load_str(raw).expect("profile");
        assert_eq!(cfg.audit_type, "software");
        assert!(cfg.plugins.iter().any(|plugin| plugin.kind == "rust"));
        assert_eq!(cfg.skills.sweep, vec!["audit-rust", "audit-tests"]);

        let local = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("qpass.toml");
        if local.is_file() {
            Config::load(&local).expect("local qpass.toml");
        }
    }
}
