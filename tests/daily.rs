//! `qpass init` and `qpass run --pass daily` on a Rust fixture and a plain one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
}

fn copy_fixture(name: &str, dest: &Path) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    copy_tree(&src, dest);
}

fn copy_tree(src: &Path, dest: &Path) {
    fs::create_dir_all(dest).expect("dest");
    for entry in fs::read_dir(src).expect("read") {
        let entry = entry.expect("entry");
        let to = dest.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), &to).expect("copy");
        }
    }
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
fn rust_fixture_init_and_daily() {
    let dir = tempfile::tempdir().expect("temp");
    copy_fixture("rust-tiny", dir.path());
    let init = qpass(dir.path(), &["init"]);
    assert!(
        init.status.success(),
        "init stderr {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let init_body = envelope(&init);
    assert_eq!(init_body["schema"], "qpass.cli.v1");
    assert_eq!(init_body["ok"], true);
    assert_eq!(init_body["data"]["created"], true);
    assert_eq!(init_body["data"]["rust"], true);
    assert_eq!(init_body["data"]["audit_type"], "software");

    let run = qpass(
        dir.path(),
        &["run", "--pass", "daily", "--offline", "--jobs", "1"],
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success(),
        "run status {:?} stderr {} stdout {stdout}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    let body = envelope(&run);
    assert_eq!(body["schema"], "qpass.cli.v1");
    assert_eq!(body["command"], "run");
    assert_eq!(body["data"]["finished"], true);

    let metrics = fs::read_to_string(dir.path().join(".qpass/metrics.jsonl")).expect("metrics");
    let row: serde_json::Value =
        serde_json::from_str(metrics.lines().next().expect("row")).expect("row json");
    assert_eq!(row["schema"], "qpass.metrics.v1");
    assert_eq!(row["audit_type"], "software");
    assert!(row["machine"]["fingerprint"].as_str().unwrap_or("").len() > 8);
    let values = row["values"].as_array().expect("values");
    assert!(values
        .iter()
        .any(|value| value["id"] == "source_bytes" && value["src"] == "measured"));

    let check = qpass(dir.path(), &["check-outputs"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn plain_fixture_init_and_daily() {
    let dir = tempfile::tempdir().expect("temp");
    copy_fixture("plain", dir.path());
    let init = qpass(dir.path(), &["init"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let init_body = envelope(&init);
    assert_eq!(init_body["data"]["rust"], false);
    assert_eq!(init_body["data"]["audit_type"], "software");
    let config = fs::read_to_string(dir.path().join("qpass.toml")).expect("config");
    assert!(config.contains("kind = \"command\""));
    assert!(config.contains("[\"true\"]"));

    let run = qpass(dir.path(), &["run", "--pass", "daily", "--jobs", "1"]);
    assert!(
        run.status.success(),
        "stderr {} stdout {}",
        String::from_utf8_lossy(&run.stderr),
        String::from_utf8_lossy(&run.stdout)
    );
    let body = envelope(&run);
    assert_eq!(body["schema"], "qpass.cli.v1");
    assert_eq!(body["data"]["finished"], true);
    let metrics = fs::read_to_string(dir.path().join(".qpass/metrics.jsonl")).expect("metrics");
    let row: serde_json::Value =
        serde_json::from_str(metrics.lines().next().expect("row")).expect("row");
    let values = row["values"].as_array().expect("values");
    assert!(values
        .iter()
        .any(|value| value["id"] == "commands_ok" && value["src"] == "measured"));
    assert!(values
        .iter()
        .any(|value| value["id"] == "source_bytes" && value["src"] == "measured"));
}
