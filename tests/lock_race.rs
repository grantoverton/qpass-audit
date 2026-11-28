//! Two runs in one checkout: one takes the lock, the other is refused and
//! writes nothing. The lock is a file made with an exclusive create, so two
//! starters at the same instant cannot both hold it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
}

/// A repo whose only metric sleeps, so a run holds its lock for a while.
fn slow_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp");
    fs::write(
        dir.path().join("qpass.toml"),
        "schema = \"qpass.config.v1\"\n\
         [[metrics]]\nid = \"slow_ok\"\naxis = \"quality\"\ndirection = \"higher\"\ncounted = true\n\
         command = [\"sleep\", \"2\"]\nparse = \"exit_ok\"\n",
    )
    .expect("cfg");
    fs::write(dir.path().join("readme.txt"), b"hello").expect("file");
    dir
}

fn start_run(root: &Path) -> Child {
    Command::new(bin())
        .args(["run", "--pass", "daily", "--jobs", "1", "--json", "--root"])
        .arg(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qpass")
}

fn metrics_lines(root: &Path) -> usize {
    fs::read_to_string(root.join(".qpass").join("metrics.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty())
        .count()
}

#[test]
fn two_runs_started_together_in_one_checkout_get_one_lock() {
    let dir = slow_repo();
    let first = start_run(dir.path());
    let second = start_run(dir.path());
    let outputs = [
        first.wait_with_output().expect("first"),
        second.wait_with_output().expect("second"),
    ];
    let winners = outputs
        .iter()
        .filter(|output| output.status.success())
        .count();
    let report: Vec<String> = outputs
        .iter()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
        .collect();
    assert_eq!(winners, 1, "{report:?}");
    let loser = outputs
        .iter()
        .find(|output| !output.status.success())
        .expect("a refused run");
    assert_eq!(loser.status.code(), Some(1), "{report:?}");
    let text = String::from_utf8_lossy(&loser.stdout);
    assert!(text.contains("lock held"), "{text}");
    assert_eq!(metrics_lines(dir.path()), 1, "{report:?}");
    assert!(
        !dir.path().join(".qpass").join("run.lock").exists(),
        "the winner releases the lock when it finishes"
    );
}

#[test]
fn a_live_lock_file_refuses_a_run() {
    let dir = slow_repo();
    fs::create_dir_all(dir.path().join(".qpass")).expect("out");
    // Another host's lock that has not expired: its pid cannot be checked from here.
    fs::write(
        dir.path().join(".qpass").join("run.lock"),
        "{\"pid\":1,\"host\":\"elsewhere\",\"expires\":\"2999-01-01T00:00:00Z\",\"token\":\"t\"}",
    )
    .expect("lock");
    let output = start_run(dir.path()).wait_with_output().expect("run");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("lock held"), "{text}");
    assert_eq!(metrics_lines(dir.path()), 0, "{text}");
}

#[test]
fn an_expired_lock_file_is_taken_over() {
    let dir = slow_repo();
    fs::create_dir_all(dir.path().join(".qpass")).expect("out");
    fs::write(
        dir.path().join(".qpass").join("run.lock"),
        "{\"pid\":1,\"host\":\"elsewhere\",\"expires\":\"1970-01-01T00:00:00Z\",\"token\":\"t\"}",
    )
    .expect("lock");
    let output = start_run(dir.path()).wait_with_output().expect("run");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    let state =
        fs::read_to_string(dir.path().join(".qpass").join("state.json")).expect("state json");
    assert!(state.contains("took over a stale lock"), "{state}");
    assert!(!dir.path().join(".qpass").join("run.lock").exists());
}
