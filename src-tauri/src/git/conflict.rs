//! Reading and writing a conflicted file for the in-app resolver.

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::runner::Git;
use crate::error::{AppError, AppResult};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictFile {
    /// the working-tree file, including the <<<<<<< / ======= / >>>>>>> markers
    pub text: String,
    /// name of the checked-out branch ("HEAD" when detached)
    pub ours: String,
    /// what is being merged in, e.g. a branch name, taken from MERGE_MSG / the markers
    pub theirs: String,
    /// "ours" or "theirs" when that side deleted the file, "both" when neither side kept it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
}

/// A repo-relative path that cannot escape the repository.
fn safe_path(git: &Git, rel: &str) -> AppResult<PathBuf> {
    let p = Path::new(rel);
    let ok = !rel.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)));
    if !ok {
        return Err(AppError::Internal(format!("“{rel}” is not a file inside the repository.")));
    }
    Ok(git.cwd().join(p))
}

fn stages(git: &Git, path: &str) -> AppResult<(bool, bool)> {
    let out = git.run_string(&["ls-files", "-u", "-z", "--", path])?;
    let has = |n: &str| out.split('\0').any(|e| e.split('\t').next().and_then(|m| m.split(' ').nth(2)) == Some(n));
    Ok((has("2"), has("3")))
}

fn incoming_name(git: &Git) -> Option<String> {
    for head in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"] {
        let Ok(oid) = git.run_string(&["rev-parse", "--verify", "-q", head]) else { continue };
        let oid = oid.trim();
        if oid.is_empty() {
            continue;
        }
        if head == "MERGE_HEAD" {
            if let Ok(name) = git.run_string(&["name-rev", "--name-only", "--no-undefined", "--exclude=refs/tags/*", oid]) {
                return Some(name.trim().trim_start_matches("remotes/").to_string());
            }
        }
        return git.run_string(&["rev-parse", "--short", oid]).ok().map(|s| s.trim().to_string());
    }
    None
}

pub fn read(git: &Git, path: &str) -> AppResult<ConflictFile> {
    let full = safe_path(git, path)?;
    let (has_ours, has_theirs) = stages(git, path)?;
    let missing = match (has_ours, has_theirs) {
        (true, true) => None,
        (false, true) => Some("ours"),
        (true, false) => Some("theirs"),
        (false, false) if full.exists() => None,
        (false, false) => Some("both"),
    };
    let text = if full.is_file() {
        let bytes = std::fs::read(&full)?;
        match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(_) if missing.is_some() => String::new(),
            Err(_) => return Err(AppError::Internal("This file is not text, so it can't be resolved here.".into())),
        }
    } else {
        String::new()
    };
    let ours = git
        .run_string(&["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "HEAD".into());
    let theirs = text
        .lines()
        .find_map(|l| l.strip_prefix(">>>>>>> ").map(|s| s.trim().to_string()))
        .or_else(|| incoming_name(git))
        .unwrap_or_else(|| "incoming".into());
    Ok(ConflictFile { text, ours, theirs, missing: missing.map(String::from) })
}

/// Settles a conflict where one side deleted the file: keep what's in the work tree, or remove it.
pub fn resolve_deleted(git: &Git, path: &str, keep: bool) -> AppResult<()> {
    safe_path(git, path)?;
    if keep {
        git.run(&["add", "--", path])?;
    } else {
        git.run(&["rm", "-q", "--ignore-unmatch", "--", path])?;
    }
    Ok(())
}

/// The message git prepared for the merge commit (.git/MERGE_MSG), without comment lines.
pub fn merge_message(git: &Git) -> AppResult<Option<String>> {
    let rel = git.run_string(&["rev-parse", "--git-path", "MERGE_MSG"])?;
    let p = git.cwd().join(rel.trim());
    let Ok(raw) = std::fs::read_to_string(p) else { return Ok(None) };
    let msg: Vec<&str> = raw.lines().filter(|l| !l.starts_with('#')).collect();
    let msg = msg.join("\n").trim().to_string();
    Ok(if msg.is_empty() { None } else { Some(msg) })
}

pub fn write(git: &Git, path: &str, text: &str) -> AppResult<()> {
    let full = safe_path(git, path)?;
    if !full.is_file() {
        return Err(AppError::PathNotFound(path.to_string()));
    }
    std::fs::write(full, text)?;
    Ok(())
}
