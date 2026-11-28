//! `qpass complain`: one sentence about the tool or the repo, kept twice. One
//! row in `complaints.md` (a markdown table a person reads) and one finding in
//! `findings.jsonl` through the same append `log append` uses.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::engine;
use crate::model::{Finding, SCHEMA_FINDING};
use crate::util::{io_err, msg, now_rfc3339, sha256_hex, Result};

pub const FILE_NAME: &str = "complaints.md";
pub const HEADER: &str = "| time | session | project | sentence |\n";
/// Read when `--session` is not given. QPASS has no other session or run id variable.
pub const SESSION_VARIABLE: &str = "QPASS_SESSION";

/// Tells two complaints from one process apart when the clock does not.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct Complaint {
    pub time: String,
    pub session: String,
    pub project: String,
    pub sentence: String,
    pub finding_id: String,
    pub file: String,
}

/// Why a complaint was not written.
#[derive(Debug)]
pub enum Refusal {
    /// Nothing to record. Exit 2.
    EmptySentence,
    /// The config, the findings log or `complaints.md` failed. Exit 1.
    Failed(crate::util::Error),
}

impl From<crate::util::Error> for Refusal {
    fn from(error: crate::util::Error) -> Self {
        Refusal::Failed(error)
    }
}

pub fn complain(
    root: &Path,
    sentence: &str,
    session: Option<&str>,
    project: Option<&str>,
) -> std::result::Result<Complaint, Refusal> {
    let sentence = one_line(sentence);
    if sentence.is_empty() {
        return Err(Refusal::EmptySentence);
    }
    let configuration = engine::load_cfg(root)?;
    let session = match session {
        Some(session) => session.to_string(),
        None => std::env::var(SESSION_VARIABLE)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "-".to_string()),
    };
    let project = match project {
        Some(project) => project.to_string(),
        None => folder_name(root)?,
    };
    let session = one_line(&session);
    let project = one_line(&project);
    let time = now_rfc3339();
    let row = format!(
        "| {} | {} | {} | {} |\n",
        escape_cell(&time),
        escape_cell(&session),
        escape_cell(&project),
        escape_cell(&sentence)
    );

    let finding_id = format!("complaint-{}", &unique_hash(&row)[..16]);
    let finding = Finding {
        schema: SCHEMA_FINDING.into(),
        audit_type: configuration.audit_type.clone(),
        id: finding_id.clone(),
        fp: sha256_hex(row.as_bytes()),
        rule: "complaint".into(),
        check: "complaint".into(),
        path: String::new(),
        line: 0,
        severity: "info".into(),
        verdict: "candidate".into(),
        status: "open".into(),
        axes: BTreeMap::new(),
        // A metric and no repro: `disprove` has no command to run for a complaint.
        metric: "complaint".into(),
        predicted: row.trim_end().to_string(),
        repro: String::new(),
        route: "none".into(),
        seen: vec![time.chars().take(10).collect()],
        fix: None,
        held: 0,
        waiver: None,
        shadow: false,
    };
    let line = serde_json::to_string(&finding).map_err(|error| msg(format!("json: {error}")))?;
    engine::log_append(root, "finding", &line)?;

    let out = root.join(&configuration.paths.out);
    let path = out.join(FILE_NAME);
    append_row(&path, &row)?;
    Ok(Complaint {
        time,
        session,
        project,
        sentence,
        finding_id,
        file: Path::new(&configuration.paths.out)
            .join(FILE_NAME)
            .display()
            .to_string(),
    })
}

/// A newline in any field would end the table row, so each becomes a space.
fn one_line(text: &str) -> String {
    text.replace("\r\n", " ")
        .replace(['\n', '\r'], " ")
        .trim()
        .to_string()
}

/// A bare `|` would end the cell. A backslash is escaped first so `\|` in the
/// sentence cannot turn into an escaped pipe followed by a bare one.
fn escape_cell(text: &str) -> String {
    text.replace('\\', "\\\\").replace('|', "\\|")
}

fn folder_name(root: &Path) -> Result<String> {
    let absolute = root.canonicalize().map_err(|error| io_err(root, error))?;
    absolute
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or_else(|| msg(format!("{} has no folder name", absolute.display())))
}

fn unique_hash(row: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst);
    sha256_hex(format!("{nanos}|{}|{sequence}|{row}", std::process::id()).as_bytes())
}

/// Appends one whole row with a single `write_all` on an `O_APPEND` file, so
/// rows written at the same instant land whole and none is lost. No read and
/// no rewrite. A missing file is made with its header by linking a finished
/// temp file into place, which fails rather than overwrite a file another
/// caller made first, so the header is always the first line.
fn append_row(path: &Path, row: &str) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| io_err(parent, error))?;
    if !path.exists() {
        create_with_header(path)?;
    }
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| io_err(path, error))?;
    file.write_all(row.as_bytes())
        .map_err(|error| io_err(path, error))?;
    file.sync_all().map_err(|error| io_err(path, error))?;
    Ok(())
}

fn create_with_header(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temporary = parent.join(format!(
        "{FILE_NAME}.{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    fs::write(&temporary, HEADER).map_err(|error| io_err(&temporary, error))?;
    let linked = fs::hard_link(&temporary, path);
    // The temp name is this call's own; the header now lives at `path` or was not needed.
    let removed = fs::remove_file(&temporary);
    match linked {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io_err(path, error)),
    }
    removed.map_err(|error| io_err(&temporary, error))
}
