//! `touch = "<file>"` on a command metric: one untimed warm-up run brings the
//! build up to date, then before each timed repeat the file's modification
//! time is set to now, so each repeat is the same incremental rebuild.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_qpass"))
}

fn measure(root: &Path) -> serde_json::Value {
    let output = Command::new(bin())
        .args(["measure", "--json", "--root"])
        .arg(root)
        .output()
        .expect("spawn qpass");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{text}");
    serde_json::from_str(text.trim()).unwrap_or_else(|err| panic!("json ({err}): {text}"))
}

fn value<'a>(body: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    body["data"]["values"]
        .as_array()
        .expect("values")
        .iter()
        .find(|value| value["id"] == id)
        .unwrap_or_else(|| panic!("no {id}: {body}"))
}

fn repo(command: &str, touch: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp");
    fs::write(
        dir.path().join("qpass.toml"),
        format!(
            "schema = \"qpass.config.v1\"\n\
             [[metrics]]\nid = \"rebuild_s\"\naxis = \"speed\"\ndirection = \"lower\"\nrepeats = 3\n\
             touch = \"{touch}\"\ncommand = [\"sh\", \"-c\", \"{command}\"]\nparse = \"wall\"\n\
             [[metrics]]\nid = \"rebuild_kb\"\naxis = \"size\"\ndirection = \"lower\"\nrepeats = 3\n\
             touch = \"{touch}\"\ncommand = [\"sh\", \"-c\", \"{command}\"]\nparse = \"rss\"\n"
        ),
    )
    .expect("cfg");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(dir.path().join("src/lib.rs"), "fn a() {}\n").expect("lib");
    dir
}

#[test]
fn a_touch_build_warms_up_once_then_touches_before_each_timed_repeat() {
    let dir = repo("echo run >> runs.log", "src/lib.rs");
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(946_684_800); // 2000-01-01
    fs::File::options()
        .write(true)
        .open(dir.path().join("src/lib.rs"))
        .expect("open")
        .set_modified(old)
        .expect("age the file");
    let body = measure(dir.path());
    let runs = fs::read_to_string(dir.path().join("runs.log")).expect("runs.log");
    // One warm-up and three timed repeats, shared by the wall and memory metrics.
    assert_eq!(runs.lines().count(), 4, "{runs}");
    let touched = fs::metadata(dir.path().join("src/lib.rs"))
        .and_then(|meta| meta.modified())
        .expect("mtime");
    assert!(
        touched > old + Duration::from_secs(86_400 * 365 * 20),
        "{touched:?}"
    );
    assert_eq!(value(&body, "rebuild_s")["src"], "measured", "{body}");
    assert_eq!(value(&body, "rebuild_kb")["src"], "measured", "{body}");
    // The source of the file's content is untouched.
    assert_eq!(
        fs::read_to_string(dir.path().join("src/lib.rs")).expect("lib"),
        "fn a() {}\n"
    );
}

#[test]
fn a_touch_file_that_does_not_exist_is_unmeasured() {
    let dir = repo("echo run >> runs.log", "src/gone.rs");
    let body = measure(dir.path());
    let rebuild = value(&body, "rebuild_s");
    assert_eq!(rebuild["src"], "unmeasured", "{body}");
    assert!(
        rebuild["why"]
            .as_str()
            .unwrap_or("")
            .contains("src/gone.rs"),
        "{body}"
    );
    assert!(!dir.path().join("runs.log").exists(), "nothing ran");
}

#[test]
fn a_failed_warm_up_build_is_unmeasured() {
    let dir = repo("exit 3", "src/lib.rs");
    let body = measure(dir.path());
    let rebuild = value(&body, "rebuild_s");
    assert_eq!(rebuild["src"], "unmeasured", "{body}");
    assert!(
        rebuild["why"].as_str().unwrap_or("").contains("warm-up"),
        "{body}"
    );
}
