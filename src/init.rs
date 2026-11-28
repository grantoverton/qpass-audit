//! `qpass init` detects the repository ecosystem, writes a starting `qpass.toml`,
//! and ensures `.qpass/` is ignored in `.gitignore`. It does not overwrite an existing `qpass.toml`.

use std::fs;
use std::path::Path;

use crate::atomic::write_atomic_text;
use crate::util::{io_err, msg, Result};

pub fn detect_ecosystem(root: &Path) -> &'static str {
    if root.join("Cargo.toml").is_file() {
        "rust"
    } else if root.join("pyproject.toml").is_file() {
        "python"
    } else if root.join("package.json").is_file() {
        "node"
    } else if root.join("go.mod").is_file() {
        "go"
    } else if root.join("Makefile").is_file() {
        "make"
    } else {
        "generic"
    }
}

pub fn template_rust() -> &'static str {
    r#"schema = "qpass.config.v1"
audit_type = "software"

[passes]
daily_tiers = [0, 1]
full_tiers = [0, 1, 2]

[[plugins]]
id = "rust"
kind = "rust"

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "panic_count"
axis = "anti_fragility"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "panic_count"

[[metrics]]
id = "fmt_ok"
axis = "quality"
direction = "higher"
tier = 0
counted = true
quality_check = true
kind = "command"
command = ["cargo", "fmt", "--all", "--", "--check"]
parse = "exit_ok"
exclusive = true

[[metrics]]
id = "test_failed"
axis = "quality"
direction = "lower"
tier = 1
counted = true
quality_check = true
kind = "command"
command = ["cargo", "test"]
parse = { kind = "regex", pattern = "(\\d+) failed", group = 1, reduce = "sum", fallback = "exit_fail" }
exclusive = true

[[checks]]
id = "todo-marks"
mode = "shadow"
axis = "anti_fragility"
tier = 0
kind = "scan"
scan = "todo"
rule = "todo"
"#
}

pub fn template_python() -> &'static str {
    r#"schema = "qpass.config.v1"
audit_type = "software"

[passes]
daily_tiers = [0, 1]
full_tiers = [0, 1, 2]

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "test_ok"
axis = "quality"
direction = "higher"
tier = 1
counted = true
quality_check = true
kind = "command"
command = ["pytest", "-q"]
parse = "exit_ok"

[[checks]]
id = "todo-marks"
mode = "shadow"
axis = "anti_fragility"
tier = 0
kind = "scan"
scan = "todo"
rule = "todo"
"#
}

pub fn template_node() -> &'static str {
    r#"schema = "qpass.config.v1"
audit_type = "software"

[passes]
daily_tiers = [0, 1]
full_tiers = [0, 1, 2]

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "test_ok"
axis = "quality"
direction = "higher"
tier = 1
counted = true
quality_check = true
kind = "command"
command = ["npm", "test"]
parse = "exit_ok"

[[checks]]
id = "todo-marks"
mode = "shadow"
axis = "anti_fragility"
tier = 0
kind = "scan"
scan = "todo"
rule = "todo"
"#
}

pub fn template_go() -> &'static str {
    r#"schema = "qpass.config.v1"
audit_type = "software"

[passes]
daily_tiers = [0, 1]
full_tiers = [0, 1, 2]

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "vet_ok"
axis = "quality"
direction = "higher"
tier = 0
counted = true
quality_check = true
kind = "command"
command = ["go", "vet", "./..."]
parse = "exit_ok"

[[metrics]]
id = "test_ok"
axis = "quality"
direction = "higher"
tier = 1
counted = true
quality_check = true
kind = "command"
command = ["go", "test", "./..."]
parse = "exit_ok"

[[checks]]
id = "todo-marks"
mode = "shadow"
axis = "anti_fragility"
tier = 0
kind = "scan"
scan = "todo"
rule = "todo"
"#
}

pub fn template_make(has_test_target: bool) -> &'static str {
    if has_test_target {
        r#"schema = "qpass.config.v1"
audit_type = "software"

[passes]
daily_tiers = [0, 1]
full_tiers = [0, 1, 2]

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "test_ok"
axis = "quality"
direction = "higher"
tier = 1
counted = true
quality_check = true
kind = "command"
command = ["make", "test"]
parse = "exit_ok"

[[checks]]
id = "todo-marks"
mode = "shadow"
axis = "anti_fragility"
tier = 0
kind = "scan"
scan = "todo"
rule = "todo"
"#
    } else {
        r#"schema = "qpass.config.v1"
audit_type = "software"

# Makefile detected without a `test:` target; replace commands_ok with your target (e.g. ["make", "check"]).

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "commands_ok"
axis = "quality"
direction = "higher"
tier = 0
counted = true
quality_check = true
kind = "command"
command = ["true"]
parse = "exit_ok"
"#
    }
}

pub fn template_generic() -> &'static str {
    r#"schema = "qpass.config.v1"
audit_type = "software"

# Replace commands_ok with this repo's real check. The command is argv, not a shell.

[[plugins]]
id = "command"
kind = "command"

[[metrics]]
id = "source_bytes"
axis = "size"
direction = "lower"
tier = 0
counted = true
kind = "native"
native = "source_bytes"

[[metrics]]
id = "commands_ok"
axis = "quality"
direction = "higher"
tier = 0
counted = true
quality_check = true
kind = "command"
command = ["true"]
parse = "exit_ok"
"#
}

fn has_make_test_target(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join("Makefile")) else {
        return false;
    };
    text.lines().any(|line| {
        line.strip_prefix("test:")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

fn ensure_gitignore(root: &Path) -> Result<bool> {
    let path = root.join(".gitignore");
    let existing = if path.is_file() {
        fs::read_to_string(&path).map_err(|err| io_err(&path, err))?
    } else {
        String::new()
    };
    let already = existing
        .lines()
        .any(|line| matches!(line.trim(), ".qpass" | ".qpass/" | "/.qpass" | "/.qpass/"));
    if already {
        return Ok(false);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".qpass/\n");
    write_atomic_text(&path, &updated)?;
    Ok(true)
}

pub fn init_at(root: &Path) -> Result<InitReport> {
    if !root.is_dir() {
        return Err(msg(format!("{} is not a directory", root.display())));
    }
    let ecosystem = detect_ecosystem(root);
    let rust = ecosystem == "rust";
    let gitignore_updated = ensure_gitignore(root)?;
    let path = root.join("qpass.toml");
    if path.is_file() {
        return Ok(InitReport {
            path: path.display().to_string(),
            created: false,
            rust,
            ecosystem: ecosystem.to_string(),
            gitignore_updated,
            audit_type: "software".to_string(),
        });
    }
    let text = match ecosystem {
        "rust" => template_rust(),
        "python" => template_python(),
        "node" => template_node(),
        "go" => template_go(),
        "make" => template_make(has_make_test_target(root)),
        _ => template_generic(),
    };
    write_atomic_text(&path, text)?;
    Ok(InitReport {
        path: path.display().to_string(),
        created: true,
        rust,
        ecosystem: ecosystem.to_string(),
        gitignore_updated,
        audit_type: "software".to_string(),
    })
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct InitReport {
    pub path: String,
    pub created: bool,
    pub rust: bool,
    pub ecosystem: String,
    pub gitignore_updated: bool,
    pub audit_type: String,
}

#[cfg(test)]
mod tests {
    use super::{
        detect_ecosystem, init_at, template_generic, template_go, template_make, template_node,
        template_python, template_rust,
    };
    use crate::config::Config;
    use std::fs;

    #[test]
    fn all_ecosystem_templates_parse_and_validate() {
        for text in [
            template_rust(),
            template_python(),
            template_node(),
            template_go(),
            template_make(true),
            template_make(false),
            template_generic(),
        ] {
            Config::load_str(text).expect("valid template");
        }
    }

    #[test]
    fn detects_ecosystems_and_updates_gitignore_without_duplicates() {
        let cases = [
            ("Cargo.toml", "[package]\nname=\"x\"\n", "rust", "cargo"),
            (
                "pyproject.toml",
                "[project]\nname=\"x\"\n",
                "python",
                "pytest",
            ),
            ("package.json", "{}\n", "node", "npm"),
            ("go.mod", "module example.com/x\n", "go", "go"),
            ("Makefile", "test:\n\ttrue\n", "make", "make"),
        ];
        for (marker, body, expected_eco, expected_cmd) in cases {
            let dir = tempfile::tempdir().expect("temp");
            fs::write(dir.path().join(marker), body).expect("marker");
            assert_eq!(detect_ecosystem(dir.path()), expected_eco);
            let report = init_at(dir.path()).expect("init");
            assert!(report.created);
            assert!(report.gitignore_updated);
            assert_eq!(report.ecosystem, expected_eco);
            let cfg = fs::read_to_string(dir.path().join("qpass.toml")).expect("cfg");
            assert!(cfg.contains(expected_cmd), "{expected_eco}: {cfg}");
            let gi = fs::read_to_string(dir.path().join(".gitignore")).expect("gitignore");
            assert_eq!(gi.lines().filter(|l| l.trim() == ".qpass/").count(), 1);

            // Second init does not overwrite config or duplicate .gitignore entry.
            let second = init_at(dir.path()).expect("re-init");
            assert!(!second.created);
            assert!(!second.gitignore_updated);
            let gi2 = fs::read_to_string(dir.path().join(".gitignore")).expect("gitignore");
            assert_eq!(gi2, gi);
        }
    }

    #[test]
    fn init_preserves_existing_gitignore_content() {
        let dir = tempfile::tempdir().expect("temp");
        fs::write(dir.path().join(".gitignore"), "target").expect("gitignore");
        let report = init_at(dir.path()).expect("init");
        assert!(report.gitignore_updated);
        assert_eq!(
            fs::read_to_string(dir.path().join(".gitignore")).expect("read"),
            "target\n.qpass/\n"
        );
    }
}
