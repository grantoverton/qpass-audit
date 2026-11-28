//! Output parsers for the command plugin: exit code, wall time, peak RSS,
//! a regular expression, or a JSON path. No shell.

use regex::Regex;
use serde_json::Value;

use crate::process::Captured;
use crate::util::{msg, Result};

/// Parser names a config may use. The empty name means `exit_ok`.
pub const PARSERS: &[&str] = &[
    "",
    "exit",
    "exit_ok",
    "exit_fail",
    "wall",
    "rss",
    "regex",
    "json",
    "artifact_bytes",
];

#[derive(Debug, Clone)]
pub struct ParseSpec {
    pub kind: String,
    pub pattern: String,
    pub group: usize,
    pub path: String,
    pub reduce: String,
    pub fallback: String,
}

impl ParseSpec {
    pub fn from_kind(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            pattern: String::new(),
            group: 1,
            path: String::new(),
            reduce: "sum".to_string(),
            fallback: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub value: Option<f64>,
    pub why: Option<String>,
}

pub fn parse_output(spec: &ParseSpec, captured: &Captured) -> Result<Parsed> {
    if captured.missing {
        return Ok(Parsed {
            value: None,
            why: Some(format!("tool missing: {}", captured.program)),
        });
    }
    if captured.timed_out {
        return Ok(Parsed {
            value: None,
            why: Some("timeout".to_string()),
        });
    }
    match spec.kind.as_str() {
        "" | "exit" | "exit_ok" => Ok(Parsed {
            value: Some(if captured.success { 1.0 } else { 0.0 }),
            why: None,
        }),
        "exit_fail" => Ok(Parsed {
            value: Some(if captured.success { 0.0 } else { 1.0 }),
            why: None,
        }),
        // The time and memory of a command that failed are not numbers: a build
        // that stops at its first error is fast and small.
        "wall" | "rss" | "artifact_bytes" if !captured.success => Ok(Parsed {
            value: None,
            why: Some(format!("command failed ({})", exit_label(captured))),
        }),
        "wall" => Ok(Parsed {
            value: Some(captured.wall_secs),
            why: None,
        }),
        "rss" => match captured.peak_rss_kb {
            Some(kb) => Ok(Parsed {
                value: Some(kb),
                why: captured.rss_source.clone(),
            }),
            None => Ok(Parsed {
                value: None,
                why: Some("peak memory was not observed".to_string()),
            }),
        },
        "regex" => parse_regex(spec, captured),
        "json" => parse_json(spec, captured),
        "artifact_bytes" => Ok(artifact_bytes(captured)),
        other => Err(msg(format!("unknown parser {other}"))),
    }
}

fn parse_regex(spec: &ParseSpec, captured: &Captured) -> Result<Parsed> {
    if spec.pattern.is_empty() {
        return Err(msg("regex parser needs a pattern"));
    }
    let re = Regex::new(&spec.pattern).map_err(|err| msg(format!("regex: {err}")))?;
    let text = format!("{}\n{}", captured.stdout, captured.stderr);
    if spec.reduce == "count" {
        // Counting findings: a tool may exit non-zero because it found some.
        // No match from a failed command is a crash, not a count of zero.
        let count = re.find_iter(&text).count();
        if count == 0 && !captured.success {
            return Ok(Parsed {
                value: None,
                why: Some(format!(
                    "no match and the command failed ({})",
                    exit_label(captured)
                )),
            });
        }
        return Ok(Parsed {
            value: Some(count as f64),
            why: None,
        });
    }
    let mut numbers = Vec::new();
    for caps in re.captures_iter(&text) {
        if let Some(group) = caps.get(spec.group) {
            if let Ok(number) = group.as_str().parse::<f64>() {
                numbers.push(number);
            }
        }
    }
    if numbers.is_empty() {
        return fallback_or_none(spec, captured);
    }
    let value = if spec.reduce == "first" {
        numbers[0]
    } else {
        numbers.iter().sum()
    };
    Ok(Parsed {
        value: Some(value),
        why: None,
    })
}

fn parse_json(spec: &ParseSpec, captured: &Captured) -> Result<Parsed> {
    let value = json_document(&captured.stdout).or_else(|| json_document(&captured.stderr));
    let Some(value) = value else {
        return fallback_or_none(spec, captured);
    };
    let Some(found) = json_path(&value, &spec.path) else {
        return fallback_or_none(spec, captured);
    };
    match json_number(found) {
        Some(number) => Ok(Parsed {
            value: Some(number),
            why: None,
        }),
        None => fallback_or_none(spec, captured),
    }
}

/// Bytes of the executables a successful `cargo build --message-format json…`
/// reported. Cargo lists every executable of the build, fresh or rebuilt, at
/// its real path (`CARGO_TARGET_DIR` included), so the number is this build's
/// binaries and nothing left over from another one.
fn artifact_bytes(captured: &Captured) -> Parsed {
    let mut paths = std::collections::BTreeSet::new();
    for line in captured.stdout.lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if message.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let is_bin = message
            .get("target")
            .and_then(|target| target.get("kind"))
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")));
        let is_test = message
            .get("profile")
            .and_then(|profile| profile.get("test"))
            .and_then(Value::as_bool);
        if !is_bin || is_test != Some(false) {
            continue;
        }
        if let Some(path) = message.get("executable").and_then(Value::as_str) {
            paths.insert(path.to_string());
        }
    }
    if paths.is_empty() {
        return Parsed {
            value: None,
            why: Some(
                "no executable in cargo's output; the command needs --message-format json".into(),
            ),
        };
    }
    let mut total = 0_u64;
    for path in &paths {
        match std::fs::metadata(path) {
            Ok(meta) => total = total.saturating_add(meta.len()),
            Err(err) => {
                return Parsed {
                    value: None,
                    why: Some(format!("artifact {path}: {err}")),
                }
            }
        }
    }
    Parsed {
        value: Some(total as f64),
        why: Some(format!("{} executables", paths.len())),
    }
}

fn exit_label(captured: &Captured) -> String {
    match captured.status {
        Some(code) => format!("exit {code}"),
        None => "killed by a signal".to_string(),
    }
}

fn fallback_or_none(spec: &ParseSpec, captured: &Captured) -> Result<Parsed> {
    match spec.fallback.as_str() {
        "exit_ok" => Ok(Parsed {
            value: Some(if captured.success { 1.0 } else { 0.0 }),
            why: Some("parser fell back to the exit code".to_string()),
        }),
        "exit_fail" => Ok(Parsed {
            value: Some(if captured.success { 0.0 } else { 1.0 }),
            why: Some("parser fell back to the exit code".to_string()),
        }),
        _ => Ok(Parsed {
            value: None,
            why: Some("parser did not match".to_string()),
        }),
    }
}

fn json_document(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let mut last = None;
    for line in trimmed.lines() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            last = Some(value);
        }
    }
    last
}

fn json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(value);
    }
    let mut current = value;
    let path = path.trim_matches(|ch| ch == '/' || ch == '.');
    for segment in path.split(['.', '/']).filter(|segment| !segment.is_empty()) {
        if let Ok(index) = segment.parse::<usize>() {
            current = current.get(index)?;
        } else {
            current = current.get(segment)?;
        }
    }
    Some(current)
}

fn json_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_bool().map(|flag| if flag { 1.0 } else { 0.0 }))
}

#[cfg(test)]
mod tests {
    use super::{parse_output, ParseSpec};
    use crate::process::Captured;

    fn captured(stdout: &str, success: bool) -> Captured {
        Captured {
            program: "tool".into(),
            status: Some(if success { 0 } else { 1 }),
            success,
            stdout: stdout.into(),
            stderr: String::new(),
            wall_secs: 1.5,
            peak_rss_kb: Some(128.0),
            rss_source: Some("sample".into()),
            timed_out: false,
            missing: false,
        }
    }

    #[test]
    fn exit_wall_rss_regex_and_json() {
        let ok = captured("hi", true);
        let spec = ParseSpec::from_kind("exit_ok");
        assert_eq!(parse_output(&spec, &ok).expect("parse").value, Some(1.0));
        let spec = ParseSpec::from_kind("wall");
        assert_eq!(parse_output(&spec, &ok).expect("parse").value, Some(1.5));
        let spec = ParseSpec::from_kind("rss");
        assert_eq!(parse_output(&spec, &ok).expect("parse").value, Some(128.0));

        let mut spec = ParseSpec::from_kind("regex");
        spec.pattern = r"(\d+) failed".into();
        let text = captured(
            "test result: ok. 2 passed; 0 failed\ntest result: ok. 1 passed; 3 failed\n",
            true,
        );
        assert_eq!(parse_output(&spec, &text).expect("parse").value, Some(3.0));

        let mut spec = ParseSpec::from_kind("json");
        spec.path = "data.passed".into();
        let text = captured("{\"data\":{\"passed\":4}}", true);
        assert_eq!(parse_output(&spec, &text).expect("parse").value, Some(4.0));
    }

    #[test]
    fn wall_time_of_a_failed_command_is_unmeasured() {
        // A build that stops at its first compile error is fast. That speed is not a number.
        let failed = captured("", false);
        let parsed = parse_output(&ParseSpec::from_kind("wall"), &failed).expect("parse");
        assert_eq!(parsed.value, None);
        assert!(parsed.why.unwrap_or_default().contains("exit 1"));
    }

    #[test]
    fn peak_memory_of_a_failed_command_is_unmeasured() {
        let failed = captured("", false);
        let parsed = parse_output(&ParseSpec::from_kind("rss"), &failed).expect("parse");
        assert_eq!(parsed.value, None);
        assert!(parsed.why.unwrap_or_default().contains("exit 1"));
    }

    #[test]
    fn regex_count_reduces_to_the_number_of_matches() {
        let mut spec = ParseSpec::from_kind("regex");
        spec.pattern = r"(?m)^\t(\S+)$".into();
        spec.reduce = "count".into();
        let text = captured(
            "app-server -- ./crates/app-server/Cargo.toml:\n\tserde\n\ttokio-util\n",
            false,
        );
        assert_eq!(parse_output(&spec, &text).expect("parse").value, Some(2.0));

        let clean = captured("cargo-machete didn't find any unused dependencies\n", true);
        assert_eq!(parse_output(&spec, &clean).expect("parse").value, Some(0.0));

        // No match from a command that failed is a crash, not a count of zero.
        let crashed = captured("error: could not read Cargo.toml\n", false);
        assert_eq!(parse_output(&spec, &crashed).expect("parse").value, None);
    }

    fn artifact_line_with_profile(path: &std::path::Path, kind: &str, test: bool) -> String {
        let executable = if matches!(kind, "bin" | "test" | "example" | "custom-build") {
            format!("\"{}\"", path.display())
        } else {
            "null".to_string()
        };
        format!(
            "{{\"reason\":\"compiler-artifact\",\"target\":{{\"kind\":[\"{kind}\"]}},\"profile\":{{\"test\":{test}}},\"filenames\":[\"{}\"],\"executable\":{executable},\"fresh\":true}}",
            path.display()
        )
    }

    fn artifact_line(path: &std::path::Path, kind: &str) -> String {
        artifact_line_with_profile(path, kind, false)
    }

    #[test]
    fn artifact_bytes_sums_the_executables_cargo_reported() {
        let dir = tempfile::tempdir().expect("temp");
        let one = dir.path().join("one");
        let two = dir.path().join("two");
        let lib = dir.path().join("libx.rlib");
        std::fs::write(&one, vec![0_u8; 100]).expect("one");
        std::fs::write(&two, vec![0_u8; 250]).expect("two");
        std::fs::write(&lib, vec![0_u8; 999]).expect("lib");
        let stdout = [
            artifact_line(&one, "bin"),
            artifact_line(&two, "bin"),
            artifact_line(&one, "bin"),
            artifact_line(&lib, "lib"),
            "   Compiling x v0.1.0".to_string(),
            "{\"reason\":\"build-finished\",\"success\":true}".to_string(),
        ]
        .join("\n");
        let spec = ParseSpec::from_kind("artifact_bytes");
        let parsed = parse_output(&spec, &captured(&stdout, true)).expect("parse");
        assert_eq!(parsed.value, Some(350.0), "{parsed:?}");

        let failed = parse_output(&spec, &captured(&stdout, false)).expect("parse");
        assert_eq!(failed.value, None);

        let libs_only = artifact_line(&lib, "lib");
        let none = parse_output(&spec, &captured(&libs_only, true)).expect("parse");
        assert_eq!(none.value, None);
        assert!(none.why.unwrap_or_default().contains("no executable"));

        let gone = artifact_line(&dir.path().join("deleted"), "bin");
        let missing = parse_output(&spec, &captured(&gone, true)).expect("parse");
        assert_eq!(missing.value, None);
    }

    #[test]
    fn artifact_bytes_filters_to_non_test_bin_targets() {
        let dir = tempfile::tempdir().expect("temp");
        let bin = dir.path().join("app");
        let bin_test_harness = dir.path().join("app-test");
        let integ_test = dir.path().join("integ-test");
        let example = dir.path().join("ex");
        let build_script = dir.path().join("build-script-build");
        std::fs::write(&bin, vec![0_u8; 120]).expect("bin");
        std::fs::write(&bin_test_harness, vec![0_u8; 500]).expect("test harness");
        std::fs::write(&integ_test, vec![0_u8; 600]).expect("integ");
        std::fs::write(&example, vec![0_u8; 700]).expect("example");
        std::fs::write(&build_script, vec![0_u8; 800]).expect("build");

        let no_profile = format!(
            "{{\"reason\":\"compiler-artifact\",\"target\":{{\"kind\":[\"bin\"]}},\"executable\":\"{}\"}}",
            bin_test_harness.display()
        );
        let stdout = [
            artifact_line_with_profile(&bin, "bin", false),
            artifact_line_with_profile(&bin_test_harness, "bin", true),
            artifact_line_with_profile(&integ_test, "test", true),
            artifact_line_with_profile(&example, "example", false),
            artifact_line_with_profile(&build_script, "custom-build", false),
            no_profile,
        ]
        .join("\n");

        let spec = ParseSpec::from_kind("artifact_bytes");
        let parsed = parse_output(&spec, &captured(&stdout, true)).expect("parse");
        assert_eq!(parsed.value, Some(120.0), "{parsed:?}");
    }

    #[test]
    fn every_listed_parser_is_dispatched() {
        // Adding a name to PARSERS without its match arm would only fail at run time.
        for kind in super::PARSERS {
            if let Err(err) = parse_output(&ParseSpec::from_kind(kind), &captured("{}", true)) {
                assert!(!err.to_string().contains("unknown parser"), "{kind}: {err}");
            }
        }
    }

    #[test]
    fn missing_tool_is_unmeasured() {
        let mut captured = captured("", false);
        captured.missing = true;
        captured.program = "cargo-machete".into();
        let spec = ParseSpec::from_kind("exit_ok");
        let parsed = parse_output(&spec, &captured).expect("parse");
        assert!(parsed.value.is_none());
        assert!(parsed
            .why
            .unwrap_or_default()
            .contains("tool missing: cargo-machete"));
    }
}
