//! The run and gate commands as a caller sees them: exit codes and the JSON envelope.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
}

fn plain_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plain/README.txt");
    fs::copy(src, dir.path().join("README.txt")).expect("copy");
    let init = qpass(dir.path(), &["init"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    dir
}

fn qpass(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .args(args)
        .arg("--json")
        .arg("--root")
        .arg(root)
        .output()
        .expect("spawn qpass")
}

fn envelope(output: &std::process::Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|err| panic!("stdout json ({err}): {text}"))
}

#[test]
fn a_run_that_runs_out_of_budget_fails_and_does_not_borrow_an_old_quality() {
    let dir = plain_repo();
    let first = qpass(dir.path(), &["run", "--pass", "full", "--jobs", "1"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    assert_eq!(envelope(&first)["data"]["quality"], "pass");

    let starved = qpass(
        dir.path(),
        &[
            "run",
            "--pass",
            "full",
            "--fresh",
            "--budget-sec",
            "0",
            "--jobs",
            "1",
        ],
    );
    let body = envelope(&starved);
    assert_eq!(starved.status.code(), Some(1), "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["data"]["finished"], false, "{body}");
    assert_eq!(body["data"]["budget_exceeded"], true, "{body}");
    assert_eq!(body["data"]["quality"], "unmeasured", "{body}");
}

#[test]
fn a_gate_on_a_run_that_is_not_in_the_log_cannot_judge() {
    let dir = plain_repo();
    let gate = qpass(
        dir.path(),
        &["gate", "--base", "q-missing", "--head", "q-gone"],
    );
    assert_eq!(
        gate.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&gate.stdout)
    );
}

#[test]
fn the_gate_compares_the_latest_run_with_the_previous_one_metric_by_metric() {
    let dir = plain_repo();
    for _ in 0..2 {
        let run = qpass(dir.path(), &["run", "--pass", "full", "--jobs", "1"]);
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stdout)
        );
    }
    let gate = qpass(
        dir.path(),
        &["gate", "--base", "previous", "--head", "latest"],
    );
    let body = envelope(&gate);
    assert_eq!(gate.status.code(), Some(1), "{body}");
    assert_eq!(body["data"]["verdict"], "fail", "{body}");
    assert_ne!(body["data"]["base"], body["data"]["head"], "{body}");
    let rows = body["data"]["rows"].as_array().expect("rows");
    let bytes = rows
        .iter()
        .find(|row| row["id"] == "source_bytes")
        .expect("source_bytes row");
    assert_eq!(bytes["movement"], "unchanged", "{body}");
    assert_eq!(bytes["base"], bytes["head"], "{body}");
}

#[test]
fn build_mode_reports_size_growth_and_audit_mode_still_fails_it_on_the_same_runs() {
    let dir = plain_repo();
    // A feature build adds code on purpose: source bytes may grow in build mode.
    let cfg = fs::read_to_string(dir.path().join("qpass.toml")).expect("cfg");
    let cfg = cfg.replacen(
        "native = \"source_bytes\"\n",
        "native = \"source_bytes\"\nreport_only_in_build = true\n",
        1,
    );
    fs::write(dir.path().join("qpass.toml"), cfg).expect("cfg");
    let run = |dir: &Path| {
        let run = qpass(dir, &["run", "--pass", "full", "--jobs", "1"]);
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stdout)
        );
    };
    run(dir.path());
    fs::write(dir.path().join("feature.txt"), "a new feature\n").expect("feature");
    run(dir.path());

    let audit = qpass(
        dir.path(),
        &["gate", "--base", "previous", "--head", "latest"],
    );
    let body = envelope(&audit);
    assert_eq!(audit.status.code(), Some(1), "{body}");
    assert_eq!(body["data"]["mode"], "audit", "{body}");

    let build = qpass(
        dir.path(),
        &[
            "gate", "--base", "previous", "--head", "latest", "--mode", "build",
        ],
    );
    let body = envelope(&build);
    assert_eq!(build.status.code(), Some(0), "{body}");
    assert_eq!(body["data"]["verdict"], "pass", "{body}");
    assert_eq!(body["data"]["mode"], "build", "{body}");
    let rows = body["data"]["rows"].as_array().expect("rows");
    let bytes = rows
        .iter()
        .find(|row| row["id"] == "source_bytes")
        .expect("source_bytes row");
    assert_eq!(bytes["movement"], "regressed", "{body}");
    assert_eq!(bytes["gates"], false, "{body}");
    let check = rows
        .iter()
        .find(|row| row["id"] == "commands_ok")
        .expect("commands_ok row");
    assert_eq!(check["gates"], true, "{body}");
}

#[test]
fn a_gate_of_latest_against_latest_says_in_one_line_what_to_pass() {
    let dir = plain_repo();
    let run = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
    let measured = envelope(&qpass(dir.path(), &["status"]))["data"]["run_id"].clone();
    // A second run on unchanged content measures nothing: `latest` is still the first run.
    let again = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stdout)
    );

    let gate = qpass(
        dir.path(),
        &["gate", "--base", "latest", "--head", "latest"],
    );
    let body = envelope(&gate);
    assert_eq!(gate.status.code(), Some(2), "{body}");
    let error = body["error"].as_str().expect("error line");
    assert!(!error.contains('\n'), "{error}");
    assert!(
        error.contains(measured.as_str().expect("run id")),
        "{error}"
    );
    assert!(error.contains("--base previous"), "{error}");
}

#[test]
fn a_gate_on_a_run_that_measured_nothing_names_the_run_that_did() {
    let dir = plain_repo();
    let first = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let measured = envelope(&qpass(dir.path(), &["status"]))["data"]["run_id"].clone();
    let again = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stdout)
    );
    let noop = envelope(&qpass(dir.path(), &["status"]))["data"]["run_id"].clone();
    let noop = noop.as_str().expect("noop id");

    let gate = qpass(dir.path(), &["gate", "--base", noop, "--head", noop]);
    let body = envelope(&gate);
    assert_eq!(gate.status.code(), Some(2), "{body}");
    let error = body["error"].as_str().expect("error line");
    assert!(error.contains(noop), "{error}");
    assert!(
        error.contains(measured.as_str().expect("run id")),
        "{error}"
    );
}

#[test]
fn a_relative_root_measures_the_same_as_its_absolute_path() {
    let dir = tempfile::tempdir().expect("temp");
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("src")).expect("src");
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("manifest");
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn f(v: Option<u8>) -> u8 { v.unwrap() }\n",
    )
    .expect("lib");
    let metric = |id: &str| {
        format!(
            "[[metrics]]\nid = \"{id}\"\naxis = \"anti_fragility\"\ndirection = \"lower\"\n\
             tier = 0\ncounted = true\nkind = \"native\"\nnative = \"{id}\"\n"
        )
    };
    let config = format!(
        "schema = \"qpass.config.v1\"\naudit_type = \"software\"\n{}{}{}",
        metric("crate_edges"),
        metric("panic_count"),
        metric("source_bytes"),
    );
    fs::write(repo.join("qpass.toml"), config).expect("config");
    // The command's own folder is the parent, so `repo` is relative to it alone.
    let measure = |root: &Path| {
        let output = Command::new(bin())
            .args(["measure", "--json", "--offline", "--root"])
            .arg(root)
            .current_dir(dir.path())
            .output()
            .expect("spawn qpass");
        let body = envelope(&output);
        assert_eq!(output.status.code(), Some(0), "{body}");
        body["data"]["values"].clone()
    };
    let absolute = measure(&repo);
    let edges = absolute
        .as_array()
        .expect("values")
        .iter()
        .find(|value| value["id"] == "crate_edges")
        .expect("crate_edges");
    assert_eq!(edges["src"], "measured", "{absolute}");
    assert_eq!(measure(Path::new("repo")), absolute);
}

#[test]
fn fresh_after_budget_starved_run_measures_instead_of_nooping() {
    let dir = plain_repo();
    let starved = qpass(
        dir.path(),
        &["run", "--pass", "daily", "--budget-sec", "0", "--jobs", "1"],
    );
    assert_eq!(starved.status.code(), Some(1));

    let fresh = qpass(
        dir.path(),
        &["run", "--pass", "daily", "--fresh", "--jobs", "1"],
    );
    let body = envelope(&fresh);
    assert!(fresh.status.success(), "{body}");
    assert_eq!(body["data"]["finished"], true, "{body}");
    assert_eq!(body["data"]["noop"], false, "{body}");
    assert_eq!(body["data"]["quality"], "pass", "{body}");
}

#[test]
fn human_flag_prints_summary_without_altering_default_json() {
    let dir = plain_repo();
    let run = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(run.status.success());

    let default_status = Command::new(bin())
        .args(["status", "--root"])
        .arg(dir.path())
        .output()
        .expect("status");
    let default_text = String::from_utf8_lossy(&default_status.stdout);
    let parsed: serde_json::Value =
        serde_json::from_str(default_text.trim()).expect("default pretty json");
    assert!(parsed["run_id"].is_string());

    let human_status = Command::new(bin())
        .args(["status", "--human", "--root"])
        .arg(dir.path())
        .output()
        .expect("human status");
    assert!(human_status.status.success());
    let human_text = String::from_utf8_lossy(&human_status.stdout);
    assert!(human_text.contains("finished=true"), "{human_text}");
}
