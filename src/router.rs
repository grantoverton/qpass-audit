//! Routing rules live in `qpass.toml`. When a fact is unclear the decision escalates.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::config::{Config, RoutingCfg};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub files: Vec<String>,
    pub file_count: u64,
    pub lines: u64,
    pub crates: u64,
    pub adds_test: bool,
    pub diff_unknown: bool,
    pub flags: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub route: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FactOverlay {
    #[serde(default)]
    pub flags: BTreeMap<String, bool>,
    #[serde(default)]
    pub adds_test: bool,
}

pub fn decide(facts: &Facts, cfg: &Config) -> Decision {
    let mut reasons = Vec::new();
    if facts.diff_unknown {
        reasons.push("the change could not be read".to_string());
    } else if facts.files.is_empty() && !facts.flags.values().any(|flag| *flag) {
        // `git diff HEAD` sees only uncommitted work. A committed change reads as
        // empty, and an empty diff is nothing routed, not a routine change.
        return Decision {
            route: "none".to_string(),
            reasons: vec!["no uncommitted change against HEAD to route".to_string()],
        };
    }
    for rule in &cfg.routing.escalate {
        let hit = rule
            .when
            .iter()
            .any(|flag| facts.flags.get(flag).copied().unwrap_or(false));
        if hit {
            reasons.push(format!("{}: {}", rule.id, rule.reason));
        }
    }
    if facts.file_count > cfg.routing.max_files {
        reasons.push(format!(
            "{} files exceeds the routine limit of {}",
            facts.file_count, cfg.routing.max_files
        ));
    }
    if facts.lines > cfg.routing.max_lines {
        reasons.push(format!(
            "{} lines exceeds the routine limit of {}",
            facts.lines, cfg.routing.max_lines
        ));
    }
    if facts.crates > cfg.routing.max_crates {
        reasons.push(format!(
            "{} crates exceeds the routine limit of {}",
            facts.crates, cfg.routing.max_crates
        ));
    }
    for pattern in &cfg.routing.forbid {
        if facts.files.iter().any(|file| glob_match(pattern, file)) {
            reasons.push(format!("forbidden path matches {pattern}"));
            break;
        }
    }
    if cfg.routing.require_test && !facts.adds_test && !facts.files.is_empty() {
        reasons.push("no test change accompanies the edit".to_string());
    }
    if reasons.is_empty() {
        Decision {
            route: "routine".to_string(),
            reasons: vec!["within the routine limits".to_string()],
        }
    } else {
        Decision {
            route: "escalate".to_string(),
            reasons,
        }
    }
}

pub fn facts_from_diff(root: &Path, cfg: &RoutingCfg) -> Facts {
    let Some(diff) = git_diff(root) else {
        return Facts {
            diff_unknown: true,
            ..Facts::default()
        };
    };
    facts_from_text(&diff.files, diff.lines, &diff.patch, cfg)
}

pub fn facts_from_text(files: &[String], lines: u64, patch: &str, cfg: &RoutingCfg) -> Facts {
    let mut flags = BTreeMap::new();
    let mut adds_test = false;
    let mut crates = BTreeMap::<String, ()>::new();
    for file in files {
        if file.ends_with("Cargo.toml") {
            flags.insert("cargo_toml".into(), true);
        }
        if file.ends_with("Cargo.lock") {
            flags.insert("cargo_lock".into(), true);
        }
        if file.ends_with("rust-toolchain.toml") || file.ends_with("rust-toolchain") {
            flags.insert("toolchain".into(), true);
        }
        if is_test_path(file) {
            adds_test = true;
        }
        if let Some(name) = crate_key(file) {
            crates.insert(name, ());
        }
        if cfg
            .facts
            .security
            .iter()
            .any(|pattern| glob_match(pattern, file))
        {
            flags.insert("security_boundary".into(), true);
        }
        if cfg
            .facts
            .model_input
            .iter()
            .any(|pattern| glob_match(pattern, file))
        {
            flags.insert("model_input".into(), true);
        }
        if cfg
            .facts
            .hot_path
            .iter()
            .any(|pattern| glob_match(pattern, file))
        {
            flags.insert("hot_path".into(), true);
        }
        if cfg
            .facts
            .gate
            .iter()
            .any(|pattern| glob_match(pattern, file))
        {
            flags.insert("gate_rule".into(), true);
            flags.insert("escalation_rule".into(), true);
        }
    }
    for line in patch.lines() {
        let added = line.starts_with('+') && !line.starts_with("+++");
        let removed = line.starts_with('-') && !line.starts_with("---");
        if !added && !removed {
            continue;
        }
        let body = line[1..].trim();
        if is_pub_item(body) {
            flags.insert("pub_item".into(), true);
        }
        if is_trait_decl(body) {
            flags.insert("trait_change".into(), true);
        }
        if body.contains("[profile.") || body.contains("[profile]") {
            flags.insert("profile".into(), true);
        }
        if body.contains("edition") && body.contains('=') {
            flags.insert("edition".into(), true);
        }
        if body.contains("[workspace.lints]") || body.contains("lints.") {
            flags.insert("lint".into(), true);
        }
        if body.contains("features") {
            flags.insert("feature".into(), true);
        }
    }
    if files.len() as u64 > cfg.max_files || lines > cfg.max_lines {
        flags.insert("over_size".into(), true);
    }
    if crates.len() as u64 > cfg.max_crates {
        flags.insert("multi_crate".into(), true);
    }
    Facts {
        files: files.to_vec(),
        file_count: files.len() as u64,
        lines,
        crates: crates.len() as u64,
        adds_test,
        diff_unknown: false,
        flags,
    }
}

pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim_start_matches('/');
    let path = path.trim_start_matches("./").trim_start_matches('/');
    if let Some(prefix) = pattern.strip_suffix("/**") {
        return path == prefix || path.starts_with(&format!("{prefix}/"));
    }
    if let Some(suffix) = pattern.strip_prefix("**/") {
        return path == suffix || path.ends_with(&format!("/{suffix}"));
    }
    path == pattern
}

fn is_test_path(path: &str) -> bool {
    path.contains("/tests/")
        || path.ends_with("_test.rs")
        || path.ends_with("/tests.rs")
        || path.contains(".test.")
        || path.starts_with("tests/")
}

fn is_pub_item(body: &str) -> bool {
    if body.contains("pub(crate)") || body.contains("pub(super)") || body.contains("pub(in ") {
        return false;
    }
    body.starts_with("pub fn")
        || body.starts_with("pub async fn")
        || body.starts_with("pub struct")
        || body.starts_with("pub enum")
        || body.starts_with("pub type")
        || body.starts_with("pub const")
        || body.starts_with("pub static")
        || body.starts_with("pub trait")
        || body.starts_with("pub use")
}

fn is_trait_decl(body: &str) -> bool {
    let trimmed = body
        .trim_start_matches("pub ")
        .trim_start_matches("pub(crate) ");
    trimmed.starts_with("trait ")
}

fn crate_key(path: &str) -> Option<String> {
    let mut parts = path.split('/');
    let first = parts.next()?;
    let second = parts.next()?;
    if first == "crates" || first == "apps" {
        Some(format!("{first}/{second}"))
    } else {
        None
    }
}

struct GitDiff {
    files: Vec<String>,
    lines: u64,
    patch: String,
}

fn git_diff(root: &Path) -> Option<GitDiff> {
    let names = Command::new("git")
        .args(["diff", "--name-only", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    if !names.status.success() {
        return None;
    }
    let files = String::from_utf8(names.stdout)
        .ok()?
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let numstat = Command::new("git")
        .args(["diff", "--numstat", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    let mut lines = 0_u64;
    if numstat.status.success() {
        if let Ok(text) = String::from_utf8(numstat.stdout) {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                let add: u64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
                let del: u64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
                lines = lines.saturating_add(add).saturating_add(del);
            }
        }
    }
    let patch_out = Command::new("git")
        .args(["diff", "-U0", "HEAD"])
        .current_dir(root)
        .output()
        .ok()?;
    let patch = if patch_out.status.success() {
        String::from_utf8(patch_out.stdout).unwrap_or_default()
    } else {
        String::new()
    };
    Some(GitDiff {
        files,
        lines,
        patch,
    })
}

#[cfg(test)]
mod tests {
    use super::{decide, facts_from_text, glob_match};
    use crate::config::Config;

    #[test]
    fn an_empty_diff_is_not_a_routine_change() {
        // A committed change leaves `git diff HEAD` empty; that is nothing routed, not "routine".
        let cfg = Config::load_str("schema = \"qpass.config.v1\"\n").expect("cfg");
        let empty = facts_from_text(&[], 0, "", &cfg.routing);
        let decision = decide(&empty, &cfg);
        assert_eq!(decision.route, "none", "{decision:?}");
    }

    #[test]
    fn globs_and_routine_limits() {
        assert!(glob_match(
            "crates/protection/**",
            "crates/protection/src/lib.rs"
        ));
        assert!(glob_match("**/Cargo.toml", "crates/core/Cargo.toml"));
        assert!(!glob_match("**/Cargo.toml", "src/lib.rs"));

        let cfg = Config::load_str("schema = \"qpass.config.v1\"\n").expect("cfg");
        let small = facts_from_text(
            &[
                "crates/core/src/lib.rs".into(),
                "crates/core/src/lib_test.rs".into(),
            ],
            20,
            "+    let x = 1;\n",
            &cfg.routing,
        );
        let decision = decide(&small, &cfg);
        assert_eq!(decision.route, "routine");

        let public = facts_from_text(
            &[
                "crates/core/src/lib.rs".into(),
                "crates/core/tests/it.rs".into(),
            ],
            10,
            "+pub fn open() {}\n",
            &cfg.routing,
        );
        let decision = decide(&public, &cfg);
        assert_eq!(decision.route, "escalate");
    }
}
