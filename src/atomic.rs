//! Writes that survive a crash: a temp file in the same directory, then rename.
//! A JSONL record is one `write` on an `O_APPEND` file and always ends in a
//! newline, so a last line without one is a torn append and is not read.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::util::{io_err, Result};

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
    let mut tmp_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "qpass".into());
    tmp_name.push(".tmp");
    let tmp = parent.join(tmp_name);
    {
        let mut file = File::create(&tmp).map_err(|err| io_err(&tmp, err))?;
        file.write_all(bytes).map_err(|err| io_err(&tmp, err))?;
        file.sync_all().map_err(|err| io_err(&tmp, err))?;
    }
    fs::rename(&tmp, path).map_err(|err| io_err(path, err))?;
    Ok(())
}

pub fn write_atomic_text(path: &Path, text: &str) -> Result<()> {
    write_atomic(path, text.as_bytes())
}

/// Append one JSONL record. The line must not already contain a newline.
pub fn append_jsonl(path: &Path, line: &str) -> Result<()> {
    let mut text = line.trim_end_matches(['\n', '\r']).to_string();
    text.push('\n');
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| io_err(parent, err))?;
    }
    let existing = if path.exists() {
        fs::read(path).map_err(|err| io_err(path, err))?
    } else {
        Vec::new()
    };
    if let Some(end) = existing.last().filter(|byte| **byte != b'\n').map(|_| {
        existing
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |at| at + 1)
    }) {
        // A crash mid-append left a torn record. It was never a whole line,
        // so drop it, rather than glue this record onto it.
        let mut repaired = existing[..end].to_vec();
        repaired.extend_from_slice(text.as_bytes());
        return write_atomic(path, &repaired);
    }
    // One write on an O_APPEND file: the offset is taken at the end of the file
    // for the whole buffer, so concurrent appends do not overwrite each other.
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| io_err(path, err))?;
    file.write_all(text.as_bytes())
        .map_err(|err| io_err(path, err))?;
    file.sync_all().map_err(|err| io_err(path, err))?;
    Ok(())
}

/// Complete records only: a last line with no newline is a torn append.
pub fn read_jsonl(path: &Path) -> Result<Vec<String>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path).map_err(|err| io_err(path, err))?;
    let whole = match text.rfind('\n') {
        Some(at) => &text[..at],
        None => "",
    };
    Ok(whole
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{append_jsonl, read_jsonl, write_atomic};
    use std::fs;

    #[test]
    fn rename_replaces_and_a_leftover_temp_does_not() {
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().join("state.json");
        write_atomic(&path, b"{\"ok\":1}").expect("write");
        let tmp = dir.path().join("state.json.tmp");
        fs::write(&tmp, b"partial").expect("tmp");
        assert_eq!(fs::read(&path).expect("read"), b"{\"ok\":1}");
        write_atomic(&path, b"{\"ok\":2}").expect("rewrite");
        assert_eq!(fs::read(&path).expect("read"), b"{\"ok\":2}");
        assert!(!tmp.exists());
    }

    #[test]
    fn a_torn_last_line_is_not_a_record() {
        // A crash in the middle of an append leaves a line with no newline.
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().join("log.jsonl");
        fs::write(&path, "{\"n\":1}\n{\"n\":").expect("torn");
        assert_eq!(
            read_jsonl(&path).expect("read"),
            vec!["{\"n\":1}".to_string()]
        );
    }

    #[test]
    fn an_append_after_a_torn_line_keeps_the_log_readable() {
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().join("log.jsonl");
        fs::write(&path, "{\"n\":1}\n{\"n\":").expect("torn");
        append_jsonl(&path, "{\"n\":2}").expect("append");
        assert_eq!(
            fs::read_to_string(&path).expect("read"),
            "{\"n\":1}\n{\"n\":2}\n"
        );
    }

    #[test]
    fn a_long_line_is_appended_whole() {
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().join("log.jsonl");
        append_jsonl(&path, "{\"n\":1}").expect("one");
        let long = format!("{{\"pad\":\"{}\"}}", "x".repeat(10_000));
        append_jsonl(&path, &long).expect("long");
        assert_eq!(
            read_jsonl(&path).expect("read"),
            vec!["{\"n\":1}".to_string(), long]
        );
    }

    #[test]
    fn append_keeps_both_lines() {
        let dir = tempfile::tempdir().expect("temp");
        let path = dir.path().join("log.jsonl");
        append_jsonl(&path, "{\"n\":1}").expect("one");
        append_jsonl(&path, "{\"n\":2}").expect("two");
        let text = fs::read_to_string(&path).expect("read");
        assert_eq!(text, "{\"n\":1}\n{\"n\":2}\n");
    }
}
