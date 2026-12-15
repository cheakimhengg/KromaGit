//! State-changing git operations. Every action is triggered by an explicit user
//! click in the UI; the frontend confirms destructive ones before calling in.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::diff::get_file_diff;
use super::model::DiffRequest;
use super::patch::{build_patch, HunkSelection, PatchMode};
use super::runner::{Git, RunOptions};
use crate::error::{AppError, AppResult};

const NETWORK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Action {
    Stage { paths: Vec<String> },
    Unstage { paths: Vec<String> },
    StageAll,
    UnstageAll,
    Discard { paths: Vec<String>, untracked: Vec<String> },
    DiscardAll,
    DiscardStaged { paths: Vec<String> },
    ApplySelection { path: String, source: String, hunks: Vec<HunkSelection>, discard: bool },
    ApplyPatch { patch: String, cached: bool, reverse: bool },
    Commit { message: String, amend: bool },
    /// Puts a concluded merge back in progress (MERGE_HEAD + MERGE_MSG), e.g. when undoing the merge commit.
    RestoreMerge { heads: Vec<String>, message: String },
    /// Forgets an in-progress merge without touching the index or files (redo of a merge commit).
    ClearMergeState,
    RewordHead { message: String },
    Checkout { branch: String },
    CheckoutDetached { target: String },
    CheckoutRemote { remote_branch: String, name: String, #[serde(default)] reset: bool },
    CreateBranch { name: String, start: Option<String>, checkout: bool },
    DeleteBranch { name: String, force: bool },
    DeleteRemoteBranch { remote: String, branch: String },
    RenameBranch { old: String, new: String },
    CreateTag { name: String, target: Option<String>, message: Option<String> },
    DeleteTag { name: String },
    RestoreRef { refname: String, oid: String },
    /// Puts every listed branch back where it was and checks out the saved HEAD; uncommitted work is stashed first.
    RestoreSnapshot { branch: Option<String>, oid: Option<String>, refs: Vec<RefTip> },
    DeleteHeadRef,
    Fetch { remote: Option<String> },
    Pull { mode: String, #[serde(default)] track: Option<String> },
    Push { remote: Option<String>, branch: Option<String>, set_upstream: bool, force: bool },
    Merge { target: String, #[serde(default)] mode: Option<String> },
    Rebase { onto: String },
    CherryPick { hash: String },
    Revert { hash: String },
    /// Several commits in one go; `hashes` are applied in the order given (oldest first for cherry-pick).
    CherryPickMany { hashes: Vec<String> },
    /// Several commits in one go, newest first, each as its own revert commit.
    RevertMany { hashes: Vec<String> },
    Reset { target: String, mode: String },
    StashPush { message: Option<String>, include_untracked: bool, #[serde(default)] paths: Vec<String> },
    StashPop { index: u32 },
    StashApply { index: u32 },
    StashApplyOid { oid: String },
    StashDrop { index: u32 },
    StashStore { oid: String, message: String },
    AbortOperation,
    ContinueOperation,
    /// `git submodule update --init --recursive -- <path>`: checks out the commit the parent repo records
    SubmoduleUpdate { path: String },
    /// `git worktree remove`: deletes a linked worktree's folder; its branch and commits stay.
    WorktreeRemove { path: String, #[serde(default)] force: bool },
    /// `git worktree prune`: forgets worktrees whose folders were deleted.
    WorktreePrune,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct HeadState {
    pub oid: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefTip {
    pub name: String,
    pub oid: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpOutcome {
    pub before: HeadState,
    /// Where every local branch pointed before the action.
    pub before_refs: Vec<RefTip>,
    pub after: HeadState,
    /// Action-specific undo data: a backup stash oid, the applied patch, a deleted ref's oid…
    pub data: Option<String>,
    pub output: String,
}

pub fn head_state(git: &Git) -> AppResult<HeadState> {
    let oid = git.run_with_codes(&["rev-parse", "-q", "--verify", "HEAD"], &[0, 1])?;
    let branch = git.run_with_codes(&["symbolic-ref", "-q", "--short", "HEAD"], &[0, 1])?;
    let s = |b: Vec<u8>| Some(String::from_utf8_lossy(&b).trim().to_string()).filter(|s| !s.is_empty());
    Ok(HeadState { oid: s(oid), branch: s(branch) })
}

/// "merge" | "rebase" | "cherryPick" | "revert" when an operation is paused (e.g. on conflicts).
pub fn operation_in_progress(git: &Git) -> AppResult<Option<&'static str>> {
    let dir = git.run_string(&["rev-parse", "--absolute-git-dir"])?;
    let dir = std::path::Path::new(dir.trim());
    Ok(if dir.join("rebase-merge").exists() || dir.join("rebase-apply").exists() {
        Some("rebase")
    } else if dir.join("MERGE_HEAD").exists() {
        Some("merge")
    } else if dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherryPick")
    } else if dir.join("REVERT_HEAD").exists() {
        Some("revert")
    } else {
        None
    })
}

struct Out {
    data: Option<String>,
    text: String,
}

impl Out {
    fn none() -> Self {
        Out { data: None, text: String::new() }
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_string()
}

/// Paths git still lists as conflicted (unmerged index entries).
fn unmerged_paths(git: &Git) -> AppResult<Vec<String>> {
    let out = git.run(&["diff", "--name-only", "--diff-filter=U", "-z"])?;
    Ok(out.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect())
}

/// True while the working-tree file still contains <<<<<<< / >>>>>>> lines.
fn has_conflict_markers(git: &Git, rel: &str) -> bool {
    let Ok(text) = std::fs::read(git.cwd().join(rel)) else { return false };
    let text = String::from_utf8_lossy(&text);
    let mut open = false;
    for l in text.lines() {
        if l.starts_with("<<<<<<<") && (l.len() == 7 || l.as_bytes()[7] == b' ') {
            open = true;
        } else if open && l.starts_with(">>>>>>>") {
            return true;
        }
    }
    false
}

/// Re-checks file timestamps so git does not fail with "Entry … not uptodate" after files were touched.
fn refresh_index(git: &Git) {
    let _ = git.run_with_codes(&["update-index", "-q", "--refresh"], &[0, 1]);
}

fn nul_list(paths: &[String]) -> Vec<u8> {
    let mut buf = Vec::new();
    for p in paths {
        buf.extend_from_slice(p.as_bytes());
        buf.push(0);
    }
    buf
}

/// Resolves `rev`, or returns an empty string when it doesn't exist
/// (`--verify -q` exits 1 silently for a missing ref — that is not an error).
fn rev_parse(git: &Git, rev: &str) -> AppResult<String> {
    let out = git.run_with_codes(&["rev-parse", "--verify", "-q", rev], &[0, 1])?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Snapshot of tracked changes (index + worktree) without touching anything.
/// Returns `None` when there is nothing to back up.
fn backup_stash(git: &Git) -> AppResult<Option<String>> {
    let oid = git.run_string(&["stash", "create", "KromaGit backup"])?.trim().to_string();
    Ok(Some(oid).filter(|o| !o.is_empty()))
}

fn has_head(git: &Git) -> AppResult<bool> {
    Ok(!git.run_with_codes(&["rev-parse", "-q", "--verify", "HEAD"], &[0, 1])?.is_empty())
}

fn is_merge_commit(git: &Git, hash: &str) -> AppResult<bool> {
    let out = git.run_string(&["rev-list", "--parents", "-n", "1", hash])?;
    Ok(out.split_whitespace().count() > 2)
}

fn git_path(git: &Git, name: &str) -> AppResult<std::path::PathBuf> {
    let p = git.run_string(&["rev-parse", "--git-path", name])?;
    Ok(git.cwd().join(p.trim()))
}

fn read_git_file(git: &Git, name: &str) -> Option<String> {
    std::fs::read_to_string(git_path(git, name).ok()?).ok()
}

fn write_git_file(git: &Git, name: &str, content: &str) -> AppResult<()> {
    std::fs::write(git_path(git, name)?, content)?;
    Ok(())
}

/// `git switch`, but a branch held only by a worktree whose folder was deleted doesn't block it:
/// the stale worktree record is pruned and the switch retried.
fn switch_to(git: &Git, branch: &str) -> AppResult<()> {
    match git.run(&["switch", "--no-guess", branch]) {
        Ok(_) => Ok(()),
        Err(e) => {
            let msg = e.to_string();
            let held_by_missing = msg.contains("worktree at '")
                && msg.split("worktree at '").nth(1).and_then(|r| r.split('\'').next()).is_some_and(|p| !std::path::Path::new(p).exists());
            if !held_by_missing {
                return Err(e);
            }
            git.run(&["worktree", "prune"])?;
            git.run(&["switch", "--no-guess", branch])?;
            Ok(())
        }
    }
}

/// Fetches the upstream, then merges it, so a merge commit reads "Merge remote-tracking branch 'origin/x' into x" instead of naming the remote URL.
fn pull_merge(git: &Git) -> AppResult<Out> {
    let branch = git.run_string(&["symbolic-ref", "--short", "HEAD"])?.trim().to_string();
    let remote = git.run_string(&["config", &format!("branch.{branch}.remote")])?.trim().to_string();
    let mut out = network(git, &["fetch", "--prune", "--recurse-submodules=no", &remote])?;
    let upstream = git.run_string(&["rev-parse", "--abbrev-ref", "@{upstream}"])?.trim().to_string();
    let message = format!("Merge remote-tracking branch '{upstream}' into {branch}");
    let merged = text(git.run(&["merge", "--no-edit", "--autostash", "-m", &message, "@{upstream}"])?);
    if !merged.is_empty() {
        if !out.text.is_empty() {
            out.text.push('\n');
        }
        out.text.push_str(&merged);
    }
    Ok(out)
}

/// A submodule whose commit the parent points at isn't on any remote yet, and how it will be pushed.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmodulePush {
    pub path: String,
    pub branch: String,
    /// e.g. `origin/demo`
    pub upstream: String,
    /// commits on `branch` its upstream doesn't have yet
    pub commits: u32,
    #[serde(skip)]
    remote: String,
    #[serde(skip)]
    merge: String,
}

/// Submodules that must be pushed before the parent can be: each goes on its own branch to its
/// own upstream (git's on-demand mode reuses the parent's branch name, which fails when a
/// submodule is on e.g. `demo`). Errors name the submodule when one can't be pushed safely.
pub fn submodules_to_push(git: &Git) -> AppResult<Vec<SubmodulePush>> {
    if !git.cwd().join(".gitmodules").is_file() {
        return Ok(Vec::new());
    }
    let tree = git.run_with_codes(&["ls-tree", "-r", "-z", "HEAD"], &[0, 128])?;
    let mut plan = Vec::new();
    for entry in tree.split(|b| *b == 0).filter(|e| e.starts_with(b"160000 commit ")) {
        let entry = String::from_utf8_lossy(entry);
        let Some((meta, path)) = entry.split_once('\t') else { continue };
        let Some(oid) = meta.split(' ').nth(2) else { continue };
        let s = git.at(path);
        if !s.cwd().join(".git").exists() || s.exec(&["cat-file", "-e", &format!("{oid}^{{commit}}")], &RunOptions::default()).is_err() {
            continue;
        }
        if s.exec(&["merge-base", "--is-ancestor", oid, "@{upstream}"], &RunOptions::default()).is_ok() {
            continue;
        }
        if !s.run_string(&["branch", "-r", "--contains", oid])?.trim().is_empty() {
            continue;
        }
        let short = &oid[..oid.len().min(9)];
        let branch = String::from_utf8_lossy(&s.run_with_codes(&["symbolic-ref", "-q", "--short", "HEAD"], &[0, 1])?).trim().to_string();
        if branch.is_empty() {
            return Err(AppError::Internal(format!(
                "{path} points at {short}, which isn't on its remote, and the submodule isn't on a branch. Check out its branch and push it first."
            )));
        }
        let config = |key: &str| s.run_string(&["config", &format!("branch.{branch}.{key}")]).unwrap_or_default().trim().to_string();
        let (remote, merge) = (config("remote"), config("merge"));
        if remote.is_empty() || merge.is_empty() {
            return Err(AppError::Internal(format!(
                "{path} points at {short}, which isn't on its remote, and {branch} there has no upstream. Push {branch} from the submodule first."
            )));
        }
        if s.exec(&["merge-base", "--is-ancestor", oid, "HEAD"], &RunOptions::default()).is_err() {
            return Err(AppError::Internal(format!(
                "{path} points at {short}, which isn't on its remote or on {branch}. Push that commit from the submodule first."
            )));
        }
        let upstream = format!("{remote}/{}", merge.trim_start_matches("refs/heads/"));
        let commits = s
            .run_with_codes(&["rev-list", "--count", "@{upstream}..HEAD"], &[0, 128])
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o).trim().parse().ok())
            .unwrap_or(0);
        plan.push(SubmodulePush { path: path.to_string(), branch, upstream, commits, remote, merge });
    }
    Ok(plan)
}

/// Pushes what [`submodules_to_push`] found; returns "path (branch)" for each.
fn push_submodules(git: &Git) -> AppResult<Vec<String>> {
    let mut pushed = Vec::new();
    for p in submodules_to_push(git)? {
        network(&git.at(&p.path), &["push", &p.remote, &format!("HEAD:{}", p.merge)])?;
        pushed.push(format!("{} ({})", p.path, p.branch));
    }
    Ok(pushed)
}

fn network(git: &Git, args: &[&str]) -> AppResult<Out> {
    let mut full: Vec<&str> = args.to_vec();
    if git.reports_progress() && !full.is_empty() {
        full.insert(1, "--progress");
    }
    let out = git.exec(&full, &RunOptions { timeout: Some(NETWORK_TIMEOUT), ..Default::default() })?;
    let mut t = text(out.stderr);
    let o = text(out.stdout);
    if !o.is_empty() {
        if !t.is_empty() {
            t.push('\n');
        }
        t.push_str(&o);
    }
    Ok(Out { data: None, text: t })
}

fn validate_ref_name(git: &Git, name: &str) -> AppResult<()> {
    if name.trim().is_empty() || name.starts_with('-') {
        return Err(AppError::Internal(format!("“{name}” is not a valid name.")));
    }
    git.run(&["check-ref-format", "--branch", name])
        .map(|_| ())
        .map_err(|_| AppError::Internal(format!("“{name}” is not a valid branch or tag name.")))
}

pub fn branch_tips(git: &Git) -> AppResult<Vec<RefTip>> {
    let out = git.run_string(&["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads"])?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(oid, name)| RefTip { name: name.to_string(), oid: oid.to_string() })
        .collect())
}

/// Branches checked out in other worktrees: moving them would pull the rug out from under that folder.
fn other_worktree_branches(git: &Git) -> AppResult<Vec<String>> {
    let here = std::fs::canonicalize(git.run_string(&["rev-parse", "--show-toplevel"])?.trim()).ok();
    let list = git.run_string(&["worktree", "list", "--porcelain"])?;
    let mut out = Vec::new();
    let mut path = None;
    for line in list.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = std::fs::canonicalize(p).ok();
        } else if let Some(b) = line.strip_prefix("branch ") {
            if path != here {
                out.push(b.to_string());
            }
        }
    }
    Ok(out)
}

const RESTORE_STASH_MSG: &str = "KromaGit: saved before restore";

fn restore_snapshot(git: &Git, branch: Option<&str>, oid: Option<&str>, refs: &[RefTip]) -> AppResult<Out> {
    if let Some(op) = operation_in_progress(git)? {
        return Err(AppError::Internal(format!("Finish or abort the {op} first.")));
    }
    let stashed = has_local_changes(git)?;
    if stashed {
        git.run(&["stash", "push", "--include-untracked", "-m", RESTORE_STASH_MSG])?;
    }
    let busy = other_worktree_branches(git)?;
    let now = branch_tips(git)?;
    for tip in refs {
        if !tip.name.starts_with("refs/heads/") || busy.contains(&tip.name) {
            continue;
        }
        if now.iter().any(|n| n.name == tip.name && n.oid == tip.oid) {
            continue;
        }
        git.run(&["update-ref", &tip.name, &tip.oid])?;
    }
    match (branch, oid) {
        (Some(b), _) if refs.iter().any(|t| t.name == format!("refs/heads/{b}")) => {
            git.run(&["checkout", "-f", b])?;
        }
        (_, Some(o)) => {
            git.run(&["checkout", "-f", "--detach", o])?;
        }
        _ => {}
    }
    let text = if stashed { "Your uncommitted changes were saved in Stashes.".to_string() } else { String::new() };
    Ok(Out { data: None, text })
}

pub fn run_action(git: &Git, action: &Action) -> AppResult<OpOutcome> {
    let before = head_state(git)?;
    let before_refs = branch_tips(git)?;
    if matches!(
        action,
        Action::Checkout { .. } | Action::CheckoutDetached { .. } | Action::CheckoutRemote { .. } | Action::Pull { .. }
            | Action::Merge { .. } | Action::Rebase { .. } | Action::CherryPick { .. } | Action::Revert { .. } | Action::CherryPickMany { .. } | Action::RevertMany { .. } | Action::Reset { .. }
    ) {
        refresh_index(git);
    }
    let out = if moves_head(action) && has_local_changes(git)? && operation_in_progress(git)?.is_none() {
        with_autostash(git, action)?
    } else {
        perform(git, action)?
    };
    let after = head_state(git)?;
    Ok(OpOutcome { before, before_refs, after, data: out.data, output: out.text })
}

/** Actions git refuses to run (or that can clash) while there are uncommitted changes. */
fn moves_head(action: &Action) -> bool {
    matches!(
        action,
        Action::Checkout { .. } | Action::CheckoutDetached { .. } | Action::CheckoutRemote { .. }
            | Action::Merge { .. } | Action::Rebase { .. } | Action::CherryPick { .. } | Action::Revert { .. } | Action::CherryPickMany { .. } | Action::RevertMany { .. }
    )
}

fn has_local_changes(git: &Git) -> AppResult<bool> {
    Ok(!git.run_string(&["status", "--porcelain", "--untracked-files=normal"])?.trim().is_empty())
}

const AUTOSTASH_MSG: &str = "KromaGit auto-stash";

/// Stashes uncommitted changes (staged, unstaged and new files), runs the action, then puts them back.
/// If putting them back conflicts, the conflicts are left to resolve and the stash is kept as a copy.
fn with_autostash(git: &Git, action: &Action) -> AppResult<Out> {
    git.run(&["stash", "push", "--include-untracked", "-m", AUTOSTASH_MSG])?;
    let result = perform(git, action);
    let restore = restore_autostash(git);
    match result {
        Ok(mut out) => {
            let note = match restore {
                Restored::Clean => "Your uncommitted changes came along.",
                Restored::Conflicted => {
                    "Your uncommitted changes were put back but conflict with the new code; resolve them in Conflicts. A copy is kept in Stashes."
                }
                Restored::Kept => "Your uncommitted changes could not be put back automatically; they are saved in Stashes.",
            };
            out.text = if out.text.is_empty() { note.to_string() } else { format!("{}\n{note}", out.text) };
            Ok(out)
        }
        Err(e) => {
            let note = match restore {
                Restored::Clean => "",
                _ => " Your uncommitted changes are saved in Stashes (KromaGit auto-stash).",
            };
            Err(match e {
                AppError::Git { command, message } => AppError::Git { command, message: format!("{message}{note}") },
                other => other,
            })
        }
    }
}

enum Restored {
    Clean,
    Conflicted,
    Kept,
}

fn restore_autostash(git: &Git) -> Restored {
    if operation_in_progress(git).ok().flatten().is_some() {
        return Restored::Kept;
    }
    if git.run(&["stash", "pop", "--index"]).is_ok() {
        return Restored::Clean;
    }
    let unmerged = git.run_string(&["diff", "--name-only", "--diff-filter=U"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
    if unmerged {
        return Restored::Conflicted;
    }
    match git.run(&["stash", "pop"]) {
        Ok(_) => Restored::Clean,
        Err(_) => {
            let unmerged = git.run_string(&["diff", "--name-only", "--diff-filter=U"]).map(|s| !s.trim().is_empty()).unwrap_or(false);
            if unmerged { Restored::Conflicted } else { Restored::Kept }
        }
    }
}

fn perform(git: &Git, action: &Action) -> AppResult<Out> {
    use Action::*;
    Ok(match action {
        Stage { paths } => {
            let unmerged = unmerged_paths(git)?;
            if let Some(p) = paths.iter().find(|p| unmerged.contains(p) && has_conflict_markers(git, p)) {
                return Err(AppError::Internal(format!("{p} still has conflict markers. Resolve it first.")));
            }
            git.run_with_input(&["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(paths))?;
            Out::none()
        }
        Unstage { paths } => {
            let unmerged = unmerged_paths(git)?;
            let paths: Vec<String> = paths.iter().filter(|p| !unmerged.contains(p)).cloned().collect();
            if paths.is_empty() {
                return Ok(Out::none());
            }
            let paths = &paths;
            if has_head(git)? {
                git.run_with_input(&["restore", "--staged", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(paths))?;
            } else {
                git.run_with_input(&["rm", "--cached", "-r", "-q", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(paths))?;
            }
            Out::none()
        }
        StageAll => {
            let skip: Vec<String> = unmerged_paths(git)?.into_iter().filter(|p| has_conflict_markers(git, p)).collect();
            if skip.is_empty() {
                git.run(&["add", "-A"])?;
            } else {
                // `git add -A` resolves conflicted files even when excluded by pathspec, so list the rest explicitly
                let split = |out: Vec<u8>| -> Vec<String> {
                    out.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect()
                };
                let mut paths = split(git.run(&["diff", "--name-only", "--no-renames", "-z"])?);
                paths.extend(split(git.run(&["ls-files", "--others", "--exclude-standard", "-z"])?));
                paths.retain(|p| !skip.contains(p));
                paths.dedup();
                if !paths.is_empty() {
                    git.run_with_input(&["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(&paths))?;
                }
            }
            Out::none()
        }
        UnstageAll => {
            if has_head(git)? && operation_in_progress(git)?.is_some() {
                // `git reset` would also cancel the merge/rebase, so only unstage the plain staged files
                let out = git.run(&["diff", "--cached", "--no-renames", "--name-only", "--diff-filter=ACDMRTXB", "-z"])?;
                let paths: Vec<String> = out.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect();
                if !paths.is_empty() {
                    git.run_with_input(&["restore", "--staged", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(&paths))?;
                }
            } else if has_head(git)? {
                git.run(&["reset", "-q"])?;
            } else {
                git.run_with_codes(&["rm", "--cached", "-r", "-q", "--ignore-unmatch", "."], &[0])?;
            }
            Out::none()
        }
        Discard { paths, untracked } => {
            let backup = backup_stash(git)?;
            if !paths.is_empty() {
                git.run_with_input(&["restore", "--worktree", "--pathspec-from-file=-", "--pathspec-file-nul"], &nul_list(paths))?;
            }
            for chunk in untracked.chunks(200) {
                let mut args = vec!["clean", "-f", "-q", "--"];
                args.extend(chunk.iter().map(String::as_str));
                git.run(&args)?;
            }
            Out { data: backup, text: String::new() }
        }
        DiscardAll => {
            let backup = backup_stash(git)?;
            git.run(&["restore", "--worktree", "--", "."])?;
            git.run(&["clean", "-f", "-d", "-q"])?;
            Out { data: backup, text: String::new() }
        }
        DiscardStaged { paths } => {
            if paths.is_empty() {
                return Err(AppError::Internal("Nothing staged to discard.".into()));
            }
            // a patch backup instead of a stash: `git stash create` refuses while any file is conflicted
            let mut idx_args = vec!["diff", "--cached", "--binary", "--no-renames", "HEAD", "--"];
            idx_args.extend(paths.iter().map(String::as_str));
            let mut wt_args = vec!["diff", "--binary", "--no-renames", "HEAD", "--"];
            wt_args.extend(paths.iter().map(String::as_str));
            let index = String::from_utf8_lossy(&git.run(&idx_args)?).into_owned();
            let worktree = String::from_utf8_lossy(&git.run(&wt_args)?).into_owned();
            let backup = Some(serde_json::json!({ "index": index, "worktree": worktree }).to_string());
            git.run_with_input(
                &["restore", "--source=HEAD", "--staged", "--worktree", "--pathspec-from-file=-", "--pathspec-file-nul"],
                &nul_list(paths),
            )?;
            let nothing_left = git.run_string(&["diff", "--cached", "--name-only"])?.trim().is_empty()
                && git.run_string(&["ls-files", "--unmerged"])?.trim().is_empty();
            if nothing_left && operation_in_progress(git)? == Some("merge") {
                git.run(&["merge", "--quit"])?;
            }
            Out { data: backup, text: String::new() }
        }
        ApplySelection { path, source, hunks, discard } => {
            let staged = source == "staged";
            if staged && *discard {
                return Err(AppError::Internal("Discarding staged lines is not supported; unstage them first.".into()));
            }
            let req = DiffRequest {
                path: path.clone(),
                old_path: None,
                source: source.clone(),
                untracked: false,
                commit: None,
                parent: None,
                ignore_whitespace: false,
                full_file: false,
            };
            let diff = get_file_diff(git, &req)?;
            let forward = !staged && !*discard;
            let mode = if forward { PatchMode::Forward } else { PatchMode::Reverse };
            let patch = build_patch(path, None, &diff.hunks, hunks, mode)?;
            let mut args = vec!["apply", "--recount", "--whitespace=nowarn"];
            if !*discard {
                args.push("--cached");
            }
            if !forward {
                args.push("--reverse");
            }
            args.push("-");
            git.run_with_input(&args, patch.as_bytes())?;
            Out { data: Some(patch), text: String::new() }
        }
        ApplyPatch { patch, cached, reverse } => {
            let mut args = vec!["apply", "--recount", "--whitespace=nowarn"];
            if *cached {
                args.push("--cached");
            }
            if *reverse {
                args.push("--reverse");
            }
            args.push("-");
            git.run_with_input(&args, patch.as_bytes())?;
            Out::none()
        }
        RewordHead { message } => {
            if message.trim().is_empty() {
                return Err(AppError::Internal("Commit message is empty.".into()));
            }
            // --only with no paths: change the message only, staged changes stay staged
            let out = git.run_with_input(&["commit", "--amend", "--only", "--allow-empty", "--cleanup=strip", "-F", "-"], message.as_bytes())?;
            Out { data: None, text: text(out) }
        }
        Commit { message, amend } => {
            if message.trim().is_empty() {
                return Err(AppError::Internal("Commit message is empty.".into()));
            }
            let mut args = vec!["commit", "-F", "-", "--cleanup=strip"];
            if *amend {
                args.push("--amend");
            }
            let merge_heads = if *amend { None } else { read_git_file(git, "MERGE_HEAD") };
            let out = git.run_with_input(&args, message.as_bytes())?;
            Out { data: merge_heads.map(|h| h.trim().to_string()).filter(|h| !h.is_empty()), text: text(out) }
        }
        RestoreMerge { heads, message } => {
            if heads.is_empty() || heads.iter().any(|h| h.len() < 7 || !h.chars().all(|c| c.is_ascii_hexdigit())) {
                return Err(AppError::Internal("Not a commit id.".into()));
            }
            write_git_file(git, "MERGE_HEAD", &format!("{}\n", heads.join("\n")))?;
            write_git_file(git, "MERGE_MSG", &format!("{}\n", message.trim_end()))?;
            Out::none()
        }
        ClearMergeState => {
            for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "AUTO_MERGE"] {
                if let Ok(p) = git_path(git, name) {
                    let _ = std::fs::remove_file(p);
                }
            }
            Out::none()
        }
        Checkout { branch } => {
            switch_to(git, branch)?;
            Out::none()
        }
        CheckoutDetached { target } => {
            git.run(&["switch", "--detach", target])?;
            Out::none()
        }
        CheckoutRemote { remote_branch, name, reset } => {
            validate_ref_name(git, name)?;
            if rev_parse(git, &format!("refs/heads/{name}"))?.is_empty() {
                git.run(&["switch", "-c", name, "--track", remote_branch])?;
            } else {
                switch_to(git, name)?;
                if *reset {
                    // the user chose the remote version over local commits; --keep refuses rather than lose uncommitted work
                    git.run(&["reset", "--keep", remote_branch])?;
                    return Ok(Out { data: None, text: format!("{name} now matches {remote_branch}.") });
                }
                let count = |range: String| -> AppResult<u64> {
                    Ok(git.run_string(&["rev-list", "--count", &range])?.trim().parse().unwrap_or(0))
                };
                let behind = count(format!("refs/heads/{name}..{remote_branch}"))?;
                let local_only = count(format!("{remote_branch}..refs/heads/{name}"))?;
                if behind > 0 && local_only == 0 {
                    if let Err(e) = git.run(&["merge", "--ff-only", "-q", remote_branch]) {
                        return Ok(Out { data: None, text: format!("Switched to {name}, but could not update it to {remote_branch}: {e}") });
                    }
                    return Ok(Out { data: None, text: format!("Updated {name} to {remote_branch} ({behind} new {}).", if behind == 1 { "commit" } else { "commits" }) });
                }
                if behind > 0 {
                    return Ok(Out { data: None, text: format!("{name} has commits that are not on {remote_branch}, so it was not updated. Pull to combine them.") });
                }
            }
            Out::none()
        }
        CreateBranch { name, start, checkout } => {
            validate_ref_name(git, name)?;
            let mut args = if *checkout { vec!["switch", "-c", name] } else { vec!["branch", name] };
            if let Some(s) = start.as_deref() {
                args.push(s);
            }
            git.run(&args)?;
            Out::none()
        }
        DeleteBranch { name, force } => {
            let oid = rev_parse(git, &format!("refs/heads/{name}"))?;
            git.run(&["branch", if *force { "-D" } else { "-d" }, name])?;
            Out { data: Some(oid), text: String::new() }
        }
        DeleteRemoteBranch { remote, branch } => network(git, &["push", remote, "--delete", branch])?,
        RenameBranch { old, new } => {
            validate_ref_name(git, new)?;
            git.run(&["branch", "-m", old, new])?;
            Out::none()
        }
        CreateTag { name, target, message } => {
            validate_ref_name(git, name)?;
            let mut args = vec!["tag"];
            if let Some(m) = message.as_deref().filter(|m| !m.trim().is_empty()) {
                args.extend(["-a", name, "-m", m]);
            } else {
                args.push(name);
            }
            if let Some(t) = target.as_deref() {
                args.push(t);
            }
            git.run(&args)?;
            Out::none()
        }
        SubmoduleUpdate { path } => {
            git.run(&["submodule", "update", "--init", "--recursive", "--", path])?;
            Out::none()
        }
        WorktreeRemove { path, force } => {
            if path.is_empty() || path.starts_with('-') {
                return Err(AppError::Internal(format!("Not a worktree path: {path}")));
            }
            let mut args = vec!["worktree", "remove"];
            if *force {
                args.push("--force");
            }
            args.push(path);
            git.run(&args)?;
            Out::none()
        }
        WorktreePrune => {
            git.run(&["worktree", "prune"])?;
            Out::none()
        }
        DeleteTag { name } => {
            let oid = rev_parse(git, &format!("refs/tags/{name}"))?;
            git.run(&["tag", "-d", name])?;
            Out { data: Some(oid), text: String::new() }
        }
        RestoreRef { refname, oid } => {
            if !(refname.starts_with("refs/heads/") || refname.starts_with("refs/tags/")) {
                return Err(AppError::Internal(format!("Refusing to restore {refname}")));
            }
            git.run(&["update-ref", refname, oid, ""])?;
            Out::none()
        }
        RestoreSnapshot { branch, oid, refs } => restore_snapshot(git, branch.as_deref(), oid.as_deref(), refs)?,
        DeleteHeadRef => {
            git.run(&["update-ref", "-d", "HEAD"])?;
            Out::none()
        }
        Fetch { remote } => match remote.as_deref() {
            Some(r) => network(git, &["fetch", "--prune", "--recurse-submodules=no", r])?,
            None => network(git, &["fetch", "--prune", "--recurse-submodules=no", "--all"])?,
        },
        Pull { mode, track } => {
            if let Some(upstream) = track {
                // link a branch that exists on the remote under the same name, then pull as usual
                git.run(&["branch", &format!("--set-upstream-to={upstream}")])?;
            }
            let flag = match mode.as_str() {
                "rebase" => "--rebase",
                "ffOnly" => "--ff-only",
                _ => return pull_merge(git),
            };
            // --autostash: uncommitted changes are stashed, the pull runs, then they are put back
            network(git, &["pull", "--prune", "--recurse-submodules=no", "--no-edit", "--autostash", flag])?
        }
        Push { remote, branch, set_upstream, force } => {
            let pushed = push_submodules(git)?;
            let mut args = vec!["push", "--recurse-submodules=check"];
            if *force {
                args.push("--force-with-lease");
            }
            if *set_upstream {
                args.push("-u");
            }
            if let Some(r) = remote.as_deref() {
                args.push(r);
                if let Some(b) = branch.as_deref() {
                    args.push(b);
                }
            }
            let mut out = network(git, &args)?;
            if !pushed.is_empty() {
                let note = format!("Also pushed {}.", pushed.join(", "));
                out.text = if out.text.is_empty() { note } else { format!("{note}\n{}", out.text) };
            }
            out
        }
        Merge { target, mode } => {
            let mut args = vec!["merge", "--no-edit"];
            match mode.as_deref() {
                Some("noFf") => args.push("--no-ff"),
                Some("ffOnly") => args.push("--ff-only"),
                _ => {}
            }
            args.push(target);
            Out { data: None, text: text(git.run(&args)?) }
        }
        Rebase { onto } => Out { data: None, text: text(git.run(&["rebase", onto])?) },
        CherryPick { hash } => {
            let mut args = vec!["cherry-pick"];
            if is_merge_commit(git, hash)? {
                args.extend(["-m", "1"]);
            }
            args.push(hash);
            Out { data: None, text: text(git.run(&args)?) }
        }
        Revert { hash } => {
            let mut args = vec!["revert", "--no-edit"];
            if is_merge_commit(git, hash)? {
                args.extend(["-m", "1"]);
            }
            args.push(hash);
            Out { data: None, text: text(git.run(&args)?) }
        }
        CherryPickMany { hashes } => {
            let mut todo = Vec::new();
            let mut skipped = 0;
            for h in hashes {
                if git.run(&["merge-base", "--is-ancestor", h, "HEAD"]).is_ok() {
                    skipped += 1;
                } else {
                    todo.push(h.as_str());
                }
            }
            if todo.is_empty() {
                return Err(AppError::Internal("Those commits are already on this branch.".into()));
            }
            let mut args = vec!["cherry-pick"];
            if todo.iter().any(|h| is_merge_commit(git, h).unwrap_or(false)) {
                args.extend(["-m", "1"]);
            }
            args.extend(todo.iter().copied());
            let mut out = text(git.run(&args)?);
            if skipped > 0 {
                let note = format!("Skipped {skipped} already on this branch.");
                out = if out.is_empty() { note } else { format!("{out}\n{note}") };
            }
            Out { data: None, text: out }
        }
        RevertMany { hashes } => {
            let mut args = vec!["revert", "--no-edit"];
            if hashes.iter().any(|h| is_merge_commit(git, h).unwrap_or(false)) {
                args.extend(["-m", "1"]);
            }
            args.extend(hashes.iter().map(String::as_str));
            Out { data: None, text: text(git.run(&args)?) }
        }
        Reset { target, mode } => {
            let flag = match mode.as_str() {
                "soft" => "--soft",
                "mixed" => "--mixed",
                "hard" => "--hard",
                "keep" => "--keep",
                other => return Err(AppError::Internal(format!("Unknown reset mode {other}"))),
            };
            let backup = if mode == "hard" { backup_stash(git)? } else { None };
            git.run(&["reset", "-q", flag, target])?;
            Out { data: backup, text: String::new() }
        }
        StashPush { message, include_untracked, paths } => {
            let mut args = vec!["stash", "push"];
            if *include_untracked {
                args.push("-u");
            }
            if let Some(m) = message.as_deref().filter(|m| !m.trim().is_empty()) {
                args.extend(["-m", m]);
            }
            if !paths.is_empty() {
                args.push("--");
                args.extend(paths.iter().map(String::as_str));
            }
            Out { data: None, text: text(git.run(&args)?) }
        }
        StashPop { index } => {
            let s = format!("stash@{{{index}}}");
            let oid = rev_parse(git, &s)?;
            git.run(&["stash", "pop", &s])?;
            Out { data: Some(oid), text: String::new() }
        }
        StashApply { index } => {
            git.run(&["stash", "apply", &format!("stash@{{{index}}}")])?;
            Out::none()
        }
        StashApplyOid { oid } => {
            git.run(&["stash", "apply", oid])?;
            Out::none()
        }
        StashDrop { index } => {
            let s = format!("stash@{{{index}}}");
            let oid = rev_parse(git, &s)?;
            let msg = git.run_string(&["log", "-1", "--format=%gs", "-g", &s]).unwrap_or_default();
            git.run(&["stash", "drop", &s])?;
            Out { data: Some(format!("{oid}\n{}", msg.trim())), text: String::new() }
        }
        StashStore { oid, message } => {
            git.run(&["stash", "store", "-m", message, oid])?;
            Out::none()
        }
        AbortOperation => {
            let op = operation_in_progress(git)?.ok_or_else(|| AppError::Internal("Nothing to abort.".into()))?;
            refresh_index(git);
            git.run(&[op_command(op), "--abort"])?;
            Out::none()
        }
        ContinueOperation => {
            let op = operation_in_progress(git)?.ok_or_else(|| AppError::Internal("Nothing to continue.".into()))?;
            refresh_index(git);
            Out { data: None, text: text(git.run(&[op_command(op), "--continue"])?) }
        }
    })
}

fn op_command(op: &str) -> &'static str {
    match op {
        "rebase" => "rebase",
        "cherryPick" => "cherry-pick",
        "revert" => "revert",
        _ => "merge",
    }
}

#[cfg(test)]
mod tests {
    use super::Action;

    /// Every shape the frontend's `GitAction` union can send (src/types/git.ts).
    #[test]
    fn deserializes_every_frontend_action_shape() {
        let samples = r#"[
            {"type":"stage","paths":["a"]},
            {"type":"unstage","paths":["a"]},
            {"type":"stageAll"},
            {"type":"unstageAll"},
            {"type":"discard","paths":["a"],"untracked":["b"]},
            {"type":"discardAll"},
            {"type":"applySelection","path":"a","source":"unstaged","hunks":[{"header":"@@ -1 +1 @@","lines":[1,2]},{"header":"@@ -9 +9 @@","lines":null}],"discard":false},
            {"type":"applyPatch","patch":"p","cached":true,"reverse":false},
            {"type":"commit","message":"m","amend":false},
            {"type":"checkout","branch":"main"},
            {"type":"checkoutDetached","target":"abc"},
            {"type":"checkoutRemote","remoteBranch":"origin/x","name":"x"},
            {"type":"createBranch","name":"x","start":null,"checkout":true},
            {"type":"deleteBranch","name":"x","force":false},
            {"type":"deleteRemoteBranch","remote":"origin","branch":"x"},
            {"type":"renameBranch","old":"a","new":"b"},
            {"type":"createTag","name":"v1","target":null,"message":null},
            {"type":"deleteTag","name":"v1"},
            {"type":"restoreRef","refname":"refs/tags/v1","oid":"abc"},
            {"type":"deleteHeadRef"},
            {"type":"fetch","remote":null},
            {"type":"pull","mode":"ffOnly"},
            {"type":"push","remote":"origin","branch":"main","setUpstream":true,"force":false},
            {"type":"merge","target":"x"},
            {"type":"rebase","onto":"x"},
            {"type":"cherryPick","hash":"abc"},
            {"type":"revert","hash":"abc"},
            {"type":"reset","target":"abc","mode":"hard"},
            {"type":"stashPush","message":null,"includeUntracked":true},
            {"type":"stashPop","index":0},
            {"type":"stashApply","index":1},
            {"type":"stashApplyOid","oid":"abc"},
            {"type":"stashDrop","index":0},
            {"type":"stashStore","oid":"abc","message":"m"},
            {"type":"abortOperation"},
            {"type":"continueOperation"},
            {"type":"submoduleUpdate","path":"libs/x"},
            {"type":"discardStaged","paths":["a.txt"]},
            {"type":"rewordHead","message":"m"}
        ]"#;
        let actions: Vec<Action> = serde_json::from_str(samples).expect("all frontend action shapes deserialize");
        assert_eq!(actions.len(), 39);
        assert!(matches!(&actions[11], Action::CheckoutRemote { remote_branch, .. } if remote_branch == "origin/x"));
        assert!(matches!(&actions[28], Action::StashPush { include_untracked: true, .. }));
    }
}
