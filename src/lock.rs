//! One run per checkout. The lock is `run.lock` in the output directory, made
//! with an exclusive create (`O_CREAT | O_EXCL`), so of two runs that start at
//! the same instant exactly one creates it. The other reads it and is refused.
//!
//! A lock whose owner is gone (expired, or its process is dead on this host) is
//! taken over. Removing a file someone else may be replacing is the dangerous
//! part, so a takeover first makes a marker named after the stale lock's exact
//! bytes, again with an exclusive create. Only the starter that made the marker
//! may remove the lock, and only while it still holds those bytes. A lock's
//! bytes carry a fresh token, so they never come back once removed.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::process;
use crate::util::{self, io_err, msg, Result};

const ATTEMPTS: u32 = 20;
/// A lock file with no readable record is a starter still writing it, unless it is older than this.
const WRITE_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockRecord {
    pub pid: u32,
    pub host: String,
    pub expires: String,
    pub token: String,
}

/// Held for as long as the value lives; dropping it removes the lock file if it is still this one.
#[derive(Debug)]
pub struct RunLock {
    path: PathBuf,
    token: String,
    /// Set when a stale lock was taken over to get this one.
    pub takeover: Option<String>,
}

enum Judged {
    Held(String),
    Stale(String),
}

impl RunLock {
    pub fn acquire(out: &Path, host: &str, hold_secs: u64) -> Result<Self> {
        fs::create_dir_all(out).map_err(|err| io_err(out, err))?;
        let path = out.join("run.lock");
        let record = LockRecord {
            pid: std::process::id(),
            host: host.to_string(),
            expires: util::add_secs(&util::now_rfc3339(), hold_secs)
                .unwrap_or_else(util::now_rfc3339),
            token: new_token(),
        };
        let body = serde_json::to_vec(&record).map_err(|err| msg(format!("json: {err}")))?;
        let mut takeover = None;
        for attempt in 0..ATTEMPTS {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(&body).map_err(|err| io_err(&path, err))?;
                    file.sync_all().map_err(|err| io_err(&path, err))?;
                    return Ok(Self {
                        path,
                        token: record.token,
                        takeover,
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(io_err(&path, err)),
            }
            let observed = match fs::read(&path) {
                Ok(bytes) => bytes,
                // Released between our create and our read: try again.
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(io_err(&path, err)),
            };
            match judge(&path, &observed, host) {
                Judged::Held(owner) => {
                    return Err(msg(format!(
                        "lock held by {owner} ({}); another qpass run is using this checkout",
                        path.display()
                    )))
                }
                Judged::Stale(owner) => {
                    if take_over(&path, &observed)? {
                        takeover = Some(format!("took over a stale lock from {owner}"));
                    } else if attempt + 1 < ATTEMPTS {
                        // Another starter is taking it over; give it a moment.
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        Err(msg(format!(
            "could not take the lock at {}: a stale lock is being taken over, or a takeover crashed. \
             If no qpass run is active here, remove {} and any run.lock.takeover-* beside it",
            path.display(),
            path.display()
        )))
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        // Remove only our own record: a lock that was taken over is someone else's now.
        let ours = fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LockRecord>(&bytes).ok())
            .is_some_and(|record| record.token == self.token);
        if ours {
            // Nothing can be reported from a drop; a lock left behind is stale once this process exits.
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn judge(path: &Path, observed: &[u8], host: &str) -> Judged {
    let Ok(record) = serde_json::from_slice::<LockRecord>(observed) else {
        let age = fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .unwrap_or(Duration::ZERO);
        return if age < WRITE_GRACE {
            Judged::Held("a run that is still writing its lock".into())
        } else {
            Judged::Stale("an unreadable lock file".into())
        };
    };
    let owner = format!(
        "pid {} on {} until {}",
        record.pid, record.host, record.expires
    );
    let expired = util::parse_rfc3339(&record.expires)
        .map(|secs| util::unix_now() >= secs)
        .unwrap_or(true);
    // A pid means something only on the host that wrote it.
    let dead = record.host == host && !process::pid_alive(record.pid);
    if expired || dead {
        Judged::Stale(owner)
    } else {
        Judged::Held(owner)
    }
}

/// Remove the stale lock if this starter wins the takeover marker. Returns
/// false when another starter holds the marker.
fn take_over(path: &Path, observed: &[u8]) -> Result<bool> {
    let digest = util::sha256_hex(observed);
    let marker = path.with_file_name(format!("run.lock.takeover-{}", &digest[..16]));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(false),
        Err(err) => return Err(io_err(&marker, err)),
    }
    let removed = match fs::read(path) {
        Ok(now) if now == observed => match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(true),
            Err(err) => Err(io_err(path, err)),
        },
        // Someone else already replaced it: nothing of ours to remove.
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(true),
        Err(err) => Err(io_err(path, err)),
    };
    // The marker names bytes that can never be a lock again, so a marker left
    // behind by a failed removal blocks nothing.
    let _ = fs::remove_file(&marker);
    removed
}

fn new_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let thread = format!("{:?}", std::thread::current().id());
    util::sha256_hex(format!("{nanos}-{}-{thread}", std::process::id()).as_bytes())[..24]
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::RunLock;
    use std::sync::{Arc, Barrier};

    #[test]
    fn starters_racing_in_threads_get_one_lock() {
        let dir = tempfile::tempdir().expect("temp");
        let out = Arc::new(dir.path().join(".qpass"));
        let starters = 8;
        let barrier = Arc::new(Barrier::new(starters));
        let handles: Vec<_> = (0..starters)
            .map(|_| {
                let out = Arc::clone(&out);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let got = RunLock::acquire(&out, "this-host", 60);
                    // Hold it until every starter has tried.
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    got.is_ok()
                })
            })
            .collect();
        let winners = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }

    #[test]
    fn a_lock_from_a_dead_process_on_this_host_is_taken_over() {
        let dir = tempfile::tempdir().expect("temp");
        let out = dir.path().join(".qpass");
        std::fs::create_dir_all(&out).expect("out");
        std::fs::write(
            out.join("run.lock"),
            "{\"pid\":4294967294,\"host\":\"this-host\",\"expires\":\"2999-01-01T00:00:00Z\",\"token\":\"old\"}",
        )
        .expect("lock");
        let lock = RunLock::acquire(&out, "this-host", 60).expect("takeover");
        assert!(lock
            .takeover
            .as_deref()
            .unwrap_or("")
            .contains("4294967294"));
        drop(lock);
        assert!(!out.join("run.lock").exists());
    }

    #[test]
    fn dropping_a_lock_that_was_taken_over_leaves_the_new_owner_alone() {
        let dir = tempfile::tempdir().expect("temp");
        let out = dir.path().join(".qpass");
        let lock = RunLock::acquire(&out, "this-host", 60).expect("lock");
        let other = "{\"pid\":1,\"host\":\"elsewhere\",\"expires\":\"2999-01-01T00:00:00Z\",\"token\":\"new\"}";
        std::fs::write(out.join("run.lock"), other).expect("replace");
        drop(lock);
        assert_eq!(
            std::fs::read_to_string(out.join("run.lock")).expect("still there"),
            other
        );
    }
}
