//! The run budget holds inside a step: a command still running when the
//! budget runs out is stopped and reported unmeasured with the reason, never
//! as a number, and `--resume` measures it again.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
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

fn values(root: &Path, run_id: &str) -> Vec<serde_json::Value> {
    let path = root
        .join(".qpass")
        .join("runs")
        .join(run_id)
        .join("values.json");
    let text = fs::read_to_string(&path).expect("values.json");
    serde_json::from_str(&text).expect("values json")
}

fn value<'a>(values: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    values
        .iter()
        .find(|value| value["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {values:?}"))
}

#[test]
fn a_command_running_past_the_run_budget_is_stopped_and_unmeasured() {
    let dir = tempfile::tempdir().expect("temp");
    // The per-command timeout (180 s by default) is far longer than the budget.
    fs::write(
        dir.path().join("qpass.toml"),
        "schema = \"qpass.config.v1\"\n\
         [[metrics]]\nid = \"fast_ok\"\naxis = \"quality\"\ndirection = \"higher\"\ncounted = true\nquality_check = true\n\
         command = [\"true\"]\nparse = \"exit_ok\"\n\
         [[metrics]]\nid = \"slow_ok\"\naxis = \"quality\"\ndirection = \"higher\"\ncounted = true\nquality_check = true\n\
         command = [\"sleep\", \"8\"]\nparse = \"exit_ok\"\n",
    )
    .expect("cfg");
    let started = Instant::now();
    let cut = qpass(
        dir.path(),
        &["run", "--pass", "daily", "--budget-sec", "1", "--jobs", "1"],
    );
    let elapsed = started.elapsed().as_secs_f64();
    let body = envelope(&cut);
    assert_eq!(cut.status.code(), Some(1), "{body}");
    assert_eq!(body["data"]["budget_exceeded"], true, "{body}");
    assert_eq!(body["data"]["quality"], "unmeasured", "{body}");
    // A hang ceiling, not a speed target: the 8 s command must not run to its end.
    assert!(elapsed < 6.0, "took {elapsed} s: {body}");
    let run_id = body["data"]["run_id"].as_str().expect("run id").to_string();
    let cut_values = values(dir.path(), &run_id);
    let slow = value(&cut_values, "slow_ok");
    assert_eq!(slow["src"], "unmeasured", "{slow}");
    assert!(
        slow["why"].as_str().unwrap_or("").contains("run budget"),
        "{slow}"
    );
    assert_eq!(value(&cut_values, "fast_ok")["v"], 1.0);

    let resumed = qpass(
        dir.path(),
        &["run", "--pass", "daily", "--resume", "--budget-sec", "60"],
    );
    let body = envelope(&resumed);
    assert!(resumed.status.success(), "{body}");
    assert_eq!(body["data"]["run_id"], run_id.as_str(), "{body}");
    assert_eq!(body["data"]["quality"], "pass", "{body}");
    let done = values(dir.path(), &run_id);
    assert_eq!(value(&done, "slow_ok")["v"], 1.0, "{done:?}");
    assert_eq!(value(&done, "fast_ok")["v"], 1.0, "{done:?}");
}
