//! `qpass complain` as a caller sees it: one row in complaints.md and one
//! finding per call, whole rows under concurrent calls, and exit 2 for nothing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp");
    fs::write(
        dir.path().join("qpass.toml"),
        "schema = \"qpass.config.v1\"\n",
    )
    .expect("cfg");
    dir
}

fn complain(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(bin());
    command
        .arg("complain")
        .args(args)
        .arg("--json")
        .arg("--root")
        .arg(root)
        .env_remove("QPASS_SESSION");
    command
}

fn rows(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join(".qpass").join("complaints.md"))
        .expect("complaints.md")
        .lines()
        .map(str::to_string)
        .collect()
}

fn findings(root: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(root.join(".qpass").join("findings.jsonl"))
        .expect("findings.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("finding json"))
        .collect()
}

/// The four cells of a row, with `\|` kept inside its cell.
fn cells(row: &str) -> Vec<String> {
    let inner = row
        .strip_prefix("| ")
        .and_then(|rest| rest.strip_suffix(" |"))
        .unwrap_or_else(|| panic!("not a table row: {row}"));
    let mut out = vec![String::new()];
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' {
            out.last_mut().expect("cell").push(character);
            if let Some(next) = characters.next() {
                out.last_mut().expect("cell").push(next);
            }
        } else if character == '|' {
            out.push(String::new());
        } else {
            out.last_mut().expect("cell").push(character);
        }
    }
    out.into_iter()
        .map(|cell| cell.trim().to_string())
        .collect()
}

#[test]
fn one_call_adds_one_row_with_four_fields_and_one_finding() {
    let dir = repo();
    let output = complain(
        dir.path(),
        &["the gate is slow", "--session", "s-1", "--project", "demo"],
    )
    .output()
    .expect("spawn qpass");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).expect("stdout json");
    assert_eq!(envelope["schema"], "qpass.cli.v1");
    assert_eq!(envelope["command"], "complain");
    assert_eq!(envelope["data"]["sentence"], "the gate is slow");

    let rows = rows(dir.path());
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0], "| time | session | project | sentence |");
    let fields = cells(&rows[1]);
    assert_eq!(fields.len(), 4, "{fields:?}");
    assert_eq!(fields[0], envelope["data"]["time"].as_str().expect("time"));
    assert!(fields[0].ends_with('Z') && fields[0].contains('T'));
    assert_eq!(&fields[1..], ["s-1", "demo", "the gate is slow"]);

    let findings = findings(dir.path());
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["id"], envelope["data"]["finding_id"]);
    assert_eq!(findings[0]["rule"], "complaint");
    assert_eq!(findings[0]["predicted"], rows[1]);
    let check = Command::new(bin())
        .args(["check-outputs", "--root"])
        .arg(dir.path())
        .output()
        .expect("spawn qpass");
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn sixteen_calls_at_once_leave_sixteen_whole_rows() {
    let dir = repo();
    let children: Vec<_> = (0..16)
        .map(|index| {
            let sentence = format!("complaint number {index:02} {}", "x".repeat(200));
            complain(dir.path(), &[&sentence, "--session", &format!("s-{index}")])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn qpass")
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().expect("wait");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let rows = rows(dir.path());
    assert_eq!(rows[0], "| time | session | project | sentence |");
    assert_eq!(rows.len(), 17, "{rows:?}");
    let mut numbers: Vec<String> = rows[1..]
        .iter()
        .map(|row| {
            let fields = cells(row);
            assert_eq!(fields.len(), 4, "{row}");
            assert_eq!(
                fields[1],
                format!("s-{}", fields[3][17..19].parse::<u32>().expect("n"))
            );
            fields[3][17..19].to_string()
        })
        .collect();
    numbers.sort();
    let expected: Vec<String> = (0..16).map(|index| format!("{index:02}")).collect();
    assert_eq!(numbers, expected);
    assert_eq!(findings(dir.path()).len(), 16);
}

#[test]
fn a_pipe_or_a_newline_stays_inside_its_cell() {
    let dir = repo();
    let output = complain(dir.path(), &["left | right\nnext line\\"])
        .output()
        .expect("spawn qpass");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let rows = rows(dir.path());
    assert_eq!(rows.len(), 2, "{rows:?}");
    let fields = cells(&rows[1]);
    assert_eq!(fields.len(), 4, "{fields:?}");
    assert_eq!(fields[1], "-");
    let folder = dir.path().canonicalize().expect("canonical");
    let folder = folder.file_name().expect("name").to_string_lossy();
    assert_eq!(fields[2], folder);
    assert_eq!(fields[3], "left \\| right next line\\\\");
}

#[test]
fn an_empty_sentence_is_refused_with_exit_two_and_writes_nothing() {
    let dir = repo();
    for sentence in ["", "  \n "] {
        let output = complain(dir.path(), &[sentence])
            .output()
            .expect("spawn qpass");
        assert_eq!(output.status.code(), Some(2));
        let envelope: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("stdout json");
        assert_eq!(envelope["ok"], false);
        assert!(
            envelope["error"].as_str().expect("error").contains("empty"),
            "{envelope}"
        );
    }
    assert!(!dir.path().join(".qpass").join("complaints.md").exists());
    assert!(!dir.path().join(".qpass").join("findings.jsonl").exists());
}
