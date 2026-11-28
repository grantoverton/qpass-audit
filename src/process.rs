//! Child processes with a timeout, a wall clock, and a peak resident size.
//! On macOS the peak comes from `/usr/bin/time -l` (the `rusage` fields the
//! base system prints, including peak footprint when the kernel reports it).
//! Elsewhere the peak is sampled from `/proc` every 40 ms, so a process that
//! lives for less than one tick can be missed. A timeout ends the whole tree.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::util::{io_err, Result};

#[derive(Debug, Clone)]
pub struct Captured {
    pub program: String,
    pub status: Option<i32>,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub wall_secs: f64,
    pub peak_rss_kb: Option<f64>,
    pub rss_source: Option<String>,
    pub timed_out: bool,
    pub missing: bool,
}

const OUTPUT_CAP: usize = 2_000_000;
const TAIL_CAP: usize = 16_384;

pub fn run_argv(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    env: &[(&str, &str)],
) -> Result<Captured> {
    if argv.is_empty() {
        return Err(crate::util::msg("empty command"));
    }
    let program = argv[0].clone();
    // Resolve before wrapping: under `/usr/bin/time` a missing program is
    // `time`'s exit 127, which would read as a failed check, not a missing tool.
    if !program_exists(&program, cwd) {
        return Ok(missing(program));
    }
    let (wrapped, used_time) = maybe_wrap_time(argv);
    let mut command = Command::new(&wrapped[0]);
    command
        .args(&wrapped[1..])
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(missing(program)),
        Err(err) => return Err(io_err(cwd, err)),
    };
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_handle = thread::spawn(move || read_capped(stdout, false));
    let err_handle = thread::spawn(move || read_capped(stderr, used_time));
    let started = Instant::now();
    let mut sampled_kb = 0.0_f64;
    let mut saw_sample = false;
    // `/usr/bin/time -l` already reports the peak. Sampling would only see the
    // wrapper and would spawn `ps` every tick beside the command being timed.
    let sample = !used_time;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(err) => {
                kill_tree(&mut child);
                return Err(io_err(cwd, err));
            }
        }
        if sample {
            if let Some(kb) = rss_tree_kb(pid) {
                sampled_kb = sampled_kb.max(kb);
                saw_sample = true;
            }
        }
        if started.elapsed() > timeout {
            kill_tree(&mut child);
            // The readers are not joined: a process that escaped the kill can
            // hold the pipes open for as long as it lives. They end with it.
            drop(out_handle);
            drop(err_handle);
            return Ok(Captured {
                program,
                status: None,
                success: false,
                stdout: String::new(),
                stderr: String::new(),
                wall_secs: started.elapsed().as_secs_f64(),
                peak_rss_kb: if saw_sample { Some(sampled_kb) } else { None },
                rss_source: if saw_sample {
                    Some("sample".into())
                } else {
                    None
                },
                timed_out: true,
                missing: false,
            });
        }
        thread::sleep(Duration::from_millis(40));
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    let wall_secs = started.elapsed().as_secs_f64();
    let (reported_kb, source) = if used_time {
        parse_time_rss(&stderr)
    } else {
        (None, None)
    };
    let peak = match (reported_kb, saw_sample) {
        (Some(reported), true) => Some(reported.max(sampled_kb)),
        (Some(reported), false) => Some(reported),
        (None, true) => Some(sampled_kb),
        (None, false) => None,
    };
    let rss_source = if reported_kb.is_some() {
        source
    } else if saw_sample {
        Some("sample".to_string())
    } else {
        None
    };
    Ok(Captured {
        program,
        status: status.code(),
        success: status.success(),
        stdout,
        stderr: if used_time {
            strip_time_trailer(&stderr)
        } else {
            stderr
        },
        wall_secs,
        peak_rss_kb: peak,
        rss_source,
        timed_out: false,
        missing: false,
    })
}

fn missing(program: String) -> Captured {
    Captured {
        program,
        status: None,
        success: false,
        stdout: String::new(),
        stderr: String::new(),
        wall_secs: 0.0,
        peak_rss_kb: None,
        rss_source: None,
        timed_out: false,
        missing: true,
    }
}

/// True when `program` names an executable file: a path (relative to `cwd`)
/// when it contains a slash, otherwise a file on `PATH`.
fn program_exists(program: &str, cwd: &Path) -> bool {
    if program.contains('/') {
        return is_executable(&cwd.join(program));
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(program))))
        .unwrap_or(false)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn read_capped(mut pipe: Option<impl Read>, keep_tail: bool) -> String {
    let Some(pipe) = pipe.as_mut() else {
        return String::new();
    };
    let mut head = Vec::new();
    let mut tail = Vec::new();
    let mut total_read = 0_usize;
    let mut chunk = [0_u8; 8192];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                total_read = total_read.saturating_add(n);
                let room = OUTPUT_CAP.saturating_sub(head.len());
                if room > 0 {
                    head.extend_from_slice(&chunk[..n.min(room)]);
                }
                if keep_tail {
                    tail.extend_from_slice(&chunk[..n]);
                    if tail.len() > TAIL_CAP * 2 {
                        let drop_len = tail.len() - TAIL_CAP;
                        tail.drain(..drop_len);
                    }
                }
            }
            Err(_) => break,
        }
    }
    if !keep_tail || total_read <= OUTPUT_CAP {
        return String::from_utf8_lossy(&head).to_string();
    }
    let head_keep = OUTPUT_CAP.saturating_sub(TAIL_CAP);
    head.truncate(head_keep);
    let tail_start = tail.len().saturating_sub(TAIL_CAP);
    let mut tail_slice = &tail[tail_start..];
    if let Some(nl) = tail_slice.iter().position(|byte| *byte == b'\n') {
        tail_slice = &tail_slice[nl + 1..];
    }
    let mut out = String::from_utf8_lossy(&head).into_owned();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&String::from_utf8_lossy(tail_slice));
    out
}

fn maybe_wrap_time(argv: &[String]) -> (Vec<String>, bool) {
    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/time").is_file() {
            let mut wrapped = vec!["/usr/bin/time".to_string(), "-l".to_string()];
            wrapped.extend(argv.iter().cloned());
            return (wrapped, true);
        }
    }
    (argv.to_vec(), false)
}

/// Parse the `rusage` block `/usr/bin/time -l` prints and take the larger of
/// peak footprint and maximum RSS. Footprint (what macOS reports on unified
/// memory) covers only the direct child; maximum RSS also covers the
/// descendants it waited for, which is where a `cargo build` spends memory.
pub fn parse_time_rss(stderr: &str) -> (Option<f64>, Option<String>) {
    let mut rss_bytes = None;
    let mut footprint_bytes = None;
    for line in stderr.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_suffix("maximum resident set size") {
            rss_bytes = rest.trim().parse::<f64>().ok();
        } else if let Some(rest) = trimmed.strip_suffix("peak memory footprint") {
            footprint_bytes = rest.trim().parse::<f64>().ok();
        }
    }
    match (footprint_bytes, rss_bytes) {
        (Some(footprint), Some(rss)) if rss > footprint => (
            Some(rss / 1024.0),
            Some("maximum resident set size".to_string()),
        ),
        (Some(footprint), _) => (
            Some(footprint / 1024.0),
            Some("peak memory footprint".to_string()),
        ),
        (None, Some(rss)) => (
            Some(rss / 1024.0),
            Some("maximum resident set size".to_string()),
        ),
        (None, None) => (None, None),
    }
}

const RUSAGE_LABELS: &[&str] = &[
    "maximum resident set size",
    "average shared memory size",
    "average unshared data size",
    "average unshared stack size",
    "page reclaims",
    "page faults",
    "swaps",
    "block input operations",
    "block output operations",
    "messages sent",
    "messages received",
    "signals received",
    "voluntary context switches",
    "involuntary context switches",
    "instructions retired",
    "cycles elapsed",
    "peak memory footprint",
];

fn is_rusage_line(line: &str) -> bool {
    let trimmed = line.trim();
    RUSAGE_LABELS.iter().any(|label| {
        trimmed.strip_suffix(label).is_some_and(|prefix| {
            let count = prefix.trim();
            !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
        })
    })
}

/// Matches the `<real> real <user> user <sys> sys` line printed by `/usr/bin/time -l`.
/// Returns any non-time child stderr prefix on that line (when the child lacked a trailing newline).
fn strip_time_summary_suffix(line: &str) -> Option<&str> {
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() {
            if let Some(begin) = start.take() {
                tokens.push((begin, &line[begin..idx]));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(begin) = start {
        tokens.push((begin, &line[begin..]));
    }
    if tokens.len() < 6 {
        return None;
    }
    let tail = &tokens[tokens.len() - 6..];
    if tail[1].1 == "real"
        && tail[3].1 == "user"
        && tail[5].1 == "sys"
        && tail[0].1.parse::<f64>().is_ok_and(f64::is_finite)
        && tail[2].1.parse::<f64>().is_ok_and(f64::is_finite)
        && tail[4].1.parse::<f64>().is_ok_and(f64::is_finite)
    {
        Some(line[..tail[0].0].trim_end())
    } else {
        None
    }
}

fn strip_time_trailer(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let mut idx = end;
    while idx > 0 && is_rusage_line(lines[idx - 1]) {
        idx -= 1;
    }
    if idx < end && idx > 0 {
        let summary_idx = idx - 1;
        if let Some(prefix) = strip_time_summary_suffix(lines[summary_idx]) {
            let mut kept: Vec<&str> = lines[..summary_idx].to_vec();
            if !prefix.is_empty() {
                kept.push(prefix);
            }
            return kept.join("\n");
        }
    }
    stderr.to_string()
}

pub fn self_rss_kb() -> Option<f64> {
    rss_tree_kb(std::process::id())
}

#[cfg(target_os = "linux")]
fn rss_tree_kb(pid: u32) -> Option<f64> {
    proc_tree_peak_kb(Path::new("/proc"), pid)
}

#[cfg(not(target_os = "linux"))]
fn rss_tree_kb(pid: u32) -> Option<f64> {
    rss_ps(pid)
}

#[cfg(not(target_os = "linux"))]
fn rss_ps(pid: u32) -> Option<f64> {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    text.split_whitespace()
        .next()
        .and_then(|item| item.parse::<f64>().ok())
}

/// Children of every thread of `pid`. Cargo spawns rustc from worker threads,
/// so the main thread's list alone misses the processes that use the memory.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn proc_children(proc_root: &Path, pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(proc_root.join(pid.to_string()).join("task")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for task in tasks.flatten() {
        if let Ok(text) = std::fs::read_to_string(task.path().join("children")) {
            out.extend(
                text.split_whitespace()
                    .filter_map(|item| item.parse::<u32>().ok()),
            );
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Every process below `pid`, breadth first, from a `/proc`-shaped tree.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn proc_descendants(proc_root: &Path, pid: u32) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let mut queue = vec![pid];
    while let Some(next) = queue.pop() {
        for child in proc_children(proc_root, next) {
            if child != pid && !out.contains(&child) && out.len() < 4096 {
                out.push(child);
                queue.push(child);
            }
        }
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn proc_status_kb(proc_root: &Path, pid: u32) -> Option<f64> {
    let text = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")).ok()?;
    let mut hwm = None;
    let mut rss = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        } else if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        }
    }
    hwm.or(rss)
}

/// The largest high-water mark among `pid` and its descendants.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn proc_tree_peak_kb(proc_root: &Path, pid: u32) -> Option<f64> {
    std::iter::once(pid)
        .chain(proc_descendants(proc_root, pid))
        .filter_map(|item| proc_status_kb(proc_root, item))
        .reduce(f64::max)
}

/// Processes below `pid`: `/proc` on Linux, `pgrep -P` elsewhere.
fn descendants(pid: u32) -> Vec<u32> {
    if cfg!(target_os = "linux") {
        return proc_descendants(Path::new("/proc"), pid);
    }
    let mut out: Vec<u32> = Vec::new();
    let mut queue = vec![pid];
    while let Some(next) = queue.pop() {
        let Ok(found) = Command::new("pgrep")
            .args(["-P", &next.to_string()])
            .stderr(Stdio::null())
            .output()
        else {
            break;
        };
        for child in String::from_utf8_lossy(&found.stdout)
            .split_whitespace()
            .filter_map(|item| item.parse::<u32>().ok())
        {
            if child != pid && !out.contains(&child) && out.len() < 4096 {
                out.push(child);
                queue.push(child);
            }
        }
    }
    out
}

/// End `child` and everything it started. Descendants go first, while their
/// parent still holds them; once it dies they are reparented and lost.
fn kill_tree(child: &mut std::process::Child) {
    for _ in 0..3 {
        let pids = descendants(child.id());
        if pids.is_empty() {
            break;
        }
        let _ = Command::new("kill")
            .arg("-KILL")
            .args(pids.iter().map(u32::to_string))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    pid_alive_os(pid)
}

#[cfg(target_os = "linux")]
fn pid_alive_os(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).is_dir()
}

#[cfg(not(target_os = "linux"))]
fn pid_alive_os(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Built-in Cargo subcommands that accept both `--locked` and `--offline`.
/// Third-party subcommands (`cargo audit`, `cargo deny`, `cargo machete`,
/// `cargo bloat`, etc.) and `cargo fmt` do not uniformly accept them and are left alone.
const CARGO_LOCKED_OFFLINE_SUBCOMMANDS: &[&str] = &[
    "build",
    "b",
    "check",
    "c",
    "test",
    "t",
    "run",
    "r",
    "bench",
    "doc",
    "d",
    "clippy",
    "metadata",
    "tree",
    "update",
    "fetch",
    "vendor",
    "package",
    "publish",
    "install",
    "rustc",
    "rustdoc",
    "fix",
    "clean",
    "verify-project",
    "locate-project",
    "pkgid",
];

fn cargo_subcommand_index(argv: &[String]) -> Option<usize> {
    let mut idx = 1;
    while idx < argv.len() {
        let arg = argv[idx].as_str();
        if arg == "--" {
            return None;
        }
        if arg.starts_with('+') {
            idx += 1;
            continue;
        }
        if matches!(arg, "-C" | "--color" | "--config" | "-Z" | "--explain") {
            idx += 2;
            continue;
        }
        if arg.starts_with('-') {
            idx += 1;
            continue;
        }
        return Some(idx);
    }
    None
}

/// Insert `--locked` and `--offline` into a cargo invocation when it invokes a
/// built-in Cargo subcommand that accepts them, handling `+toolchain` overrides.
pub fn cargo_policy(argv: &[String], lock_exists: bool, offline: bool) -> Vec<String> {
    if argv.is_empty() {
        return Vec::new();
    }
    let program = argv[0].as_str();
    let is_cargo =
        program == "cargo" || program.ends_with("/cargo") || program.ends_with("\\cargo");
    if !is_cargo {
        return argv.to_vec();
    }
    let Some(sub_idx) = cargo_subcommand_index(argv) else {
        return argv.to_vec();
    };
    let sub = argv[sub_idx].as_str();
    if !CARGO_LOCKED_OFFLINE_SUBCOMMANDS.contains(&sub) {
        return argv.to_vec();
    }
    let sep_idx = argv
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(argv.len());
    let before_sep = &argv[..sep_idx];
    let mut out = Vec::with_capacity(argv.len() + 2);
    out.extend(argv[..=sub_idx].iter().cloned());
    if lock_exists
        && !before_sep
            .iter()
            .any(|arg| arg == "--locked" || arg == "--frozen")
    {
        out.push("--locked".to_string());
    }
    if offline
        && !before_sep
            .iter()
            .any(|arg| arg == "--offline" || arg == "--frozen")
    {
        out.push("--offline".to_string());
    }
    out.extend(argv[sub_idx + 1..].iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::{cargo_policy, parse_time_rss, run_argv};
    use std::time::Duration;

    #[test]
    fn time_l_prefers_footprint() {
        let text = "        0.01 real         0.00 user         0.00 sys\n\
             4096  maximum resident set size\n\
             8192  peak memory footprint\n";
        let (kb, source) = parse_time_rss(text);
        assert_eq!(kb, Some(8.0));
        assert_eq!(source.as_deref(), Some("peak memory footprint"));
    }

    #[test]
    fn missing_program_is_reported() {
        let captured = run_argv(
            &["qpass-missing-tool-xyz".to_string()],
            std::path::Path::new("."),
            Duration::from_secs(2),
            &[],
        )
        .expect("run");
        assert!(captured.missing);
    }

    #[test]
    fn time_l_takes_resident_size_when_a_child_used_more_than_the_wrapper() {
        // Observed on macOS for `sh -c "python3 ...; true"`: the footprint is the
        // shell's own, the resident size covers the child that did the work.
        let text = "           415678464  maximum resident set size\n\
             1360208  peak memory footprint\n";
        let (kb, source) = parse_time_rss(text);
        assert_eq!(kb, Some(405_936.0));
        assert_eq!(source.as_deref(), Some("maximum resident set size"));
    }

    #[test]
    fn timeout_returns_promptly_and_ends_the_grandchild() {
        let dir = tempfile::tempdir().expect("temp");
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let started = std::time::Instant::now();
        let captured = run_argv(
            &["sh".to_string(), "-c".to_string(), script],
            dir.path(),
            Duration::from_secs(1),
            &[],
        )
        .expect("run");
        assert!(captured.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "timeout took {:?}",
            started.elapsed()
        );
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("pid file")
            .trim()
            .parse()
            .expect("pid");
        let mut alive = true;
        for _ in 0..50 {
            alive = super::pid_alive(pid);
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!alive, "grandchild {pid} survived the timeout");
    }

    #[test]
    fn peak_memory_walks_children_of_every_thread() {
        let dir = tempfile::tempdir().expect("temp");
        let proc_root = dir.path();
        let write = |rel: &str, text: &str| {
            let path = proc_root.join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, text).expect("write");
        };
        // pid 100 is the command; its worker thread 101 spawned pid 200.
        write("100/status", "Name:\tcargo\nVmHWM:\t    1000 kB\n");
        write("100/task/100/children", "");
        write("100/task/101/children", "200 ");
        write("200/status", "Name:\trustc\nVmHWM:\t    5000 kB\n");
        write("200/task/200/children", "");
        assert_eq!(super::proc_tree_peak_kb(proc_root, 100), Some(5000.0));
        assert_eq!(super::proc_descendants(proc_root, 100), vec![200]);
    }

    #[test]
    fn cargo_policy_skips_fmt() {
        let fmt = vec!["cargo".into(), "fmt".into(), "--all".into()];
        assert_eq!(cargo_policy(&fmt, true, true).len(), 3);
        let test = vec!["cargo".into(), "test".into()];
        let adjusted = cargo_policy(&test, true, true);
        assert!(adjusted.contains(&"--locked".to_string()));
        assert!(adjusted.contains(&"--offline".to_string()));
    }

    #[test]
    fn cargo_policy_handles_toolchain_and_skips_third_party_subcommands() {
        let nightly_build = vec![
            "cargo".into(),
            "+nightly".into(),
            "build".into(),
            "--release".into(),
        ];
        assert_eq!(
            cargo_policy(&nightly_build, true, true),
            vec![
                "cargo",
                "+nightly",
                "build",
                "--locked",
                "--offline",
                "--release"
            ]
        );

        let nightly_fmt = vec![
            "cargo".into(),
            "+nightly".into(),
            "fmt".into(),
            "--check".into(),
        ];
        assert_eq!(cargo_policy(&nightly_fmt, true, true), nightly_fmt);

        for third_party in ["audit", "deny", "machete", "bloat"] {
            let cmd = vec!["cargo".into(), third_party.into()];
            assert_eq!(
                cargo_policy(&cmd, true, true),
                cmd,
                "third-party {third_party} should stay untouched"
            );
            let with_tc = vec!["cargo".into(), "+stable".into(), third_party.into()];
            assert_eq!(
                cargo_policy(&with_tc, true, true),
                with_tc,
                "+stable {third_party} should stay untouched"
            );
        }
    }

    #[test]
    fn read_capped_preserves_trailing_time_l_block_past_output_cap() {
        use std::io::Cursor;
        let padding = "warning: noisy output line\n".repeat(100_000); // > 2.6 MB
        let time_block = "        1.23 real         0.50 user         0.10 sys\n\
             4194304  maximum resident set size\n\
             2097152  peak memory footprint\n";
        let full = format!("{padding}{time_block}");
        assert!(full.len() > super::OUTPUT_CAP);
        let captured = super::read_capped(Some(Cursor::new(full.into_bytes())), true);
        let (kb, source) = parse_time_rss(&captured);
        assert_eq!(kb, Some(4096.0));
        assert_eq!(source.as_deref(), Some("maximum resident set size"));
        let stripped = super::strip_time_trailer(&captured);
        assert!(stripped.contains("warning: noisy output line"));
        assert!(!stripped.contains("maximum resident set size"));
    }

    #[test]
    fn strip_time_trailer_only_removes_trailing_rusage_block() {
        let stderr = "note: see instructions in docs\n\
             0 swaps reported by allocator\n\
             123 swaps\n\
                     0.01 real         0.00 user         0.00 sys\n\
                  1196032  maximum resident set size\n\
                        0  swaps\n\
                 10917633  instructions retired\n\
                   901336  peak memory footprint\n";
        let stripped = super::strip_time_trailer(stderr);
        assert_eq!(
            stripped,
            "note: see instructions in docs\n0 swaps reported by allocator\n123 swaps"
        );

        let no_trailer = "error: see instructions\n0 swaps\n";
        assert_eq!(super::strip_time_trailer(no_trailer), no_trailer);
    }
}
