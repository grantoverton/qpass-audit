//! Content hashes. A scope is the sorted list of files under a path, skipping
//! ignored directories. Git's index is used when it is available so untracked
//! build output stays out of the hash.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::util::{hex_encode, io_err, is_nested_work_tree, Result};

pub fn hash_scopes(root: &Path, scopes: &[String], ignore: &[String]) -> Result<String> {
    let mut files = Vec::new();
    for scope in scopes {
        let rel = scope.trim().trim_start_matches("./");
        let abs = if rel.is_empty() || rel == "." {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        if abs.is_file() {
            files.push(normalize(rel));
            continue;
        }
        if !abs.exists() {
            continue;
        }
        collect(root, &abs, ignore, &mut files)?;
    }
    files.sort();
    files.dedup();
    let mut hasher = Sha256::new();
    for rel in &files {
        let abs = root.join(rel);
        let bytes = fs::read(&abs).unwrap_or_default();
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    Ok(hex_encode(&hasher.finalize()))
}

pub fn source_bytes(root: &Path, scopes: &[String], ignore: &[String]) -> Result<u64> {
    let mut files = Vec::new();
    for scope in scopes {
        let rel = scope.trim().trim_start_matches("./");
        let abs = if rel.is_empty() || rel == "." {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        if abs.is_file() {
            files.push(root.join(rel));
            continue;
        }
        if abs.exists() {
            collect_abs(root, &abs, ignore, &mut files)?;
        }
    }
    files.sort();
    files.dedup();
    let mut total = 0_u64;
    for path in files {
        if let Ok(meta) = fs::metadata(&path) {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}

fn collect(root: &Path, dir: &Path, ignore: &[String], out: &mut Vec<String>) -> Result<()> {
    let tracked = git_files(root);
    if let Some(tracked) = tracked {
        let prefix = dir.strip_prefix(root).unwrap_or(dir);
        let prefix = normalize(&prefix.to_string_lossy());
        for file in tracked {
            let in_scope = file == prefix
                || file.starts_with(&format!("{prefix}/"))
                || prefix.is_empty()
                || prefix == ".";
            if in_scope && !ignored(&file, ignore) {
                out.push(file);
            }
        }
        return Ok(());
    }
    walk(root, dir, ignore, out)
}

fn collect_abs(root: &Path, dir: &Path, ignore: &[String], out: &mut Vec<PathBuf>) -> Result<()> {
    let mut rels = Vec::new();
    collect(root, dir, ignore, &mut rels)?;
    out.extend(rels.into_iter().map(|rel| root.join(rel)));
    Ok(())
}

fn walk(root: &Path, dir: &Path, ignore: &[String], out: &mut Vec<String>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|err| io_err(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| io_err(dir, err))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if ignore.iter().any(|item| item == &name) {
            continue;
        }
        let file_type = entry.file_type().map_err(|err| io_err(&path, err))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if !is_nested_work_tree(&path) {
                walk(root, &path, ignore, out)?;
            }
        } else if file_type.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(normalize(&rel.to_string_lossy()));
            }
        }
    }
    Ok(())
}

/// Tracked files plus untracked ones git does not ignore, so a new file counts
/// before it is added. `None` (walk the tree) when git is unavailable or lists
/// nothing: a root inside another repo's ignored folder would read as empty.
fn git_files(root: &Path) -> Option<Vec<String>> {
    let out = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut files: Vec<String> = out
        .stdout
        .split(|byte| *byte == 0)
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| normalize(&String::from_utf8_lossy(chunk)))
        // Git lists a nested work tree or clone it does not track as one `dir/` entry.
        .filter(|path| !path.is_empty() && !path.ends_with('/'))
        .collect();
    files.sort();
    files.dedup();
    if files.is_empty() {
        None
    } else {
        Some(files)
    }
}

fn ignored(path: &str, ignore: &[String]) -> bool {
    path.split('/')
        .any(|part| ignore.iter().any(|item| item == part))
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_string()
}

pub fn file_count(root: &Path, scopes: &[String], ignore: &[String]) -> Result<u64> {
    let mut files = Vec::new();
    for scope in scopes {
        let rel = if scope == "." {
            root.to_path_buf()
        } else {
            root.join(scope)
        };
        if rel.is_file() {
            files.push(scope.clone());
        } else if rel.exists() {
            collect(root, &rel, ignore, &mut files)?;
        }
    }
    files.sort();
    files.dedup();
    Ok(u64::try_from(files.len()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::{hash_scopes, source_bytes};
    use std::fs;
    use std::process::Command;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(status.status.success(), "git {args:?}");
    }

    #[test]
    fn a_new_file_not_yet_added_to_git_still_counts() {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("tracked.rs"), b"12345").expect("tracked");
        git(root, &["add", "tracked.rs"]);
        fs::write(root.join("new.rs"), b"123").expect("new");
        let scopes = vec![".".to_string()];
        assert_eq!(source_bytes(root, &scopes, &[]).expect("bytes"), 8);
    }

    #[test]
    fn a_root_inside_an_ignored_folder_of_another_repo_is_walked() {
        // Observed: a checkout exported under another repo's ignored target/
        // read as zero bytes, because that repo's index lists nothing there.
        let dir = tempfile::tempdir().expect("temp");
        let outer = dir.path();
        git(outer, &["init", "-q"]);
        fs::write(outer.join(".gitignore"), b"inner/\n").expect("ignore");
        let inner = outer.join("inner");
        fs::create_dir(&inner).expect("inner");
        fs::write(inner.join("lib.rs"), b"1234").expect("lib");
        let scopes = vec![".".to_string()];
        assert_eq!(source_bytes(&inner, &scopes, &[]).expect("bytes"), 4);
    }

    #[test]
    fn hash_changes_with_content_and_not_with_order() {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path();
        fs::write(root.join("a.txt"), b"one").expect("a");
        fs::write(root.join("b.txt"), b"two").expect("b");
        let ignore = vec!["target".into(), ".git".into()];
        let scopes = vec![".".into()];
        let first = hash_scopes(root, &scopes, &ignore).expect("hash");
        let second = hash_scopes(root, &scopes, &ignore).expect("hash");
        assert_eq!(first, second);
        fs::write(root.join("a.txt"), b"changed").expect("a");
        let third = hash_scopes(root, &scopes, &ignore).expect("hash");
        assert_ne!(first, third);
        fs::create_dir(root.join("target")).expect("dir");
        fs::write(root.join("target").join("out"), b"nope").expect("out");
        let fourth = hash_scopes(root, &scopes, &ignore).expect("hash");
        assert_eq!(third, fourth);
    }
}
