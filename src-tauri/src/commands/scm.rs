//! Phase 2c — Source-control write operations: diff, stage/unstage, commit,
//! branch list/checkout, pull (merge) and push. The read side (status) lives
//! in commands/git.rs; this module only writes.
//!
//! Safety posture (user decision, 2026-12-08): pull merges and never
//! rebases, push is never forced, and a checkout that would clobber local
//! changes is refused with the conflicting files listed. Every path
//! argument goes through the shared `validate_path`, every op runs on
//! `spawn_blocking`, and the diff output is capped like every other
//! frontend-bound string.

use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use git2::{BranchType, DiffOptions, IndexEntry, IndexTime, Repository, RepositoryState};

use crate::commands::fs::validate_path;
use crate::commands::{github, keys};

/// The diff viewer is a reading pane, not a log dump: past this the rest is
/// dropped and the `truncated` flag says so.
const MAX_DIFF_BYTES: usize = 64 * 1024;
/// Commit messages are capped like every other frontend-bound string; the
/// cap only rejects accidents (a pasted file), git's own limit is far higher.
const MAX_COMMIT_MSG_CHARS: usize = 4000;
/// One stage/unstage/checkout batch: a human clicks files, not thousands.
const MAX_FILES_PER_OP: usize = 500;

#[derive(serde::Serialize)]
pub struct GitDiff {
    pub file: String,
    /// Unified diff text (worktree vs HEAD).
    pub text: String,
    pub truncated: bool,
    /// Binary files have no hunks; the viewer shows the placeholder line.
    pub binary: bool,
}

#[derive(serde::Serialize)]
pub struct GitBranchInfo {
    pub name: String,
    pub is_head: bool,
}

#[derive(serde::Serialize)]
pub struct GitBranches {
    pub current: Option<String>,
    pub branches: Vec<GitBranchInfo>,
}

/// Pull outcome: the UI distinguishes "nothing to do", "merged" and "you have
/// conflicts to resolve" — it never guesses from a silent success.
#[derive(serde::Serialize)]
pub struct GitPullResult {
    /// up-to-date | merged | conflicts
    pub outcome: &'static str,
    /// Conflicted paths when outcome = conflicts (empty otherwise).
    pub conflicts: Vec<String>,
}

/// Opens the repository at `raw`, refusing bare repos (write ops need a
/// workdir) and non-repos with the same wording as the status command.
/// `pub(crate)`: the Phase 3c review workflows open the repo once and diff
/// many files against it instead of re-discovering per entry.
pub(crate) fn open_repo(raw: &str) -> Result<Repository, String> {
    let path = validate_path(raw)?;
    let repo = Repository::discover(&path)
        .map_err(|_| format!("`{raw}` is not inside a git repository"))?;
    if repo.workdir().is_none() {
        return Err("a bare repository has no working tree to write".to_string());
    }
    Ok(repo)
}

/// A frontend-supplied repo-relative path: workdir-relative, no escapes, no
/// absolute paths (same defensive skip as the status command, but refused
/// here because every write op keys off it).
fn rel_path(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    // Checked per component: `..`, a root or a drive prefix would leave the
    // workdir, while a name that merely contains two dots (`notes..txt`) is
    // an ordinary file.
    let plain = p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if raw.is_empty() || p.is_absolute() || !plain {
        return Err(format!("`{raw}` is not a workdir-relative path"));
    }
    Ok(p.to_path_buf())
}

/// `pub(crate)`: same reason as [`open_repo`] — the HEAD tree is read once
/// per review run, not once per changed file.
pub(crate) fn head_tree(repo: &Repository) -> Result<git2::Tree<'_>, String> {
    repo.head()
        .map_err(|_| "the repository has no commits yet".to_string())?
        .peel_to_commit()
        .map_err(|_| "HEAD does not point at a commit".to_string())?
        .tree()
        .map_err(|e| format!("reading the HEAD tree failed: {e}"))
}

/// The HEAD tree, or None in a repository that has no commit yet (after
/// `git init`): there the first commit, unstage and diff work against
/// nothing instead of failing.
fn head_tree_opt(repo: &Repository) -> Result<Option<git2::Tree<'_>>, String> {
    match repo.head() {
        Ok(_) => head_tree(repo).map(Some),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Ok(None),
        Err(e) => Err(format!("reading HEAD failed: {e}")),
    }
}

// -- diff --------------------------------------------------------------------

/// `pub(crate)`: the Phase 3c review workflows assemble their material on
/// a blocking thread and cannot await the async command.
pub(crate) fn diff_blocking(raw: &str, file: &str) -> Result<GitDiff, String> {
    let repo = open_repo(raw)?;
    let head = head_tree_opt(&repo)?;
    diff_one(&repo, head.as_ref(), file)
}

/// Diffs one workdir-relative file against an already-open repo and HEAD
/// tree. `pub(crate)`: callers that diff many files pay the repo open and
/// the HEAD read once, not per file.
pub(crate) fn diff_one_blocking(
    repo: &Repository,
    head: &git2::Tree<'_>,
    file: &str,
) -> Result<GitDiff, String> {
    diff_one(repo, Some(head), file)
}

/// `head` is None in a repository without commits: everything is new then.
fn diff_one(
    repo: &Repository,
    head: Option<&git2::Tree<'_>>,
    file: &str,
) -> Result<GitDiff, String> {
    let rel = rel_path(file)?;

    let mut opts = DiffOptions::new();
    // git2 0.22: the pathspec setter fails instead of panicking on a bad input.
    opts.pathspec(rel.to_string_lossy().as_ref())
        .map_err(|e| format!("diff pathspec failed: {e}"))?
        // The path is one literal file: as a glob, `[id]` in a folder name
        // would be a character class and match nothing.
        .disable_pathspec_match(true)
        // An untracked file is all new lines, not an empty diff.
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true);
    let diff = repo
        .diff_tree_to_workdir_with_index(head, Some(&mut opts))
        .map_err(|e| format!("diffing failed: {e}"))?;

    let mut text = String::new();
    let mut truncated = false;
    let mut binary = false;
    let name = rel.to_string_lossy().replace('\\', "/");
    text.push_str(&format!("diff --git a/{name} b/{name}\n"));

    for (i, delta) in diff.deltas().enumerate() {
        // Content-based binary detection only runs when a patch loads the
        // file contents, so the delta's BINARY flag is only trustworthy
        // after from_diff — the check belongs behind it.
        let Some(patch) = git2::Patch::from_diff(&diff, i)
            .map_err(|e| format!("reading the diff patch failed: {e}"))?
        else {
            continue;
        };
        if delta.flags().contains(git2::DiffFlags::BINARY) {
            binary = true;
            text.push_str("Binary files differ\n");
            continue;
        }
        'hunks: for h in 0..patch.num_hunks() {
            let (hunk, _consumed) = patch
                .hunk(h)
                .map_err(|e| format!("reading a hunk failed: {e}"))?;
            text.push_str(&format!(
                "@@ -{},{} +{},{} @@\n",
                hunk.old_start(),
                hunk.old_lines(),
                hunk.new_start(),
                hunk.new_lines()
            ));
            let lines = patch
                .num_lines_in_hunk(h)
                .map_err(|e| format!("reading a hunk failed: {e}"))?;
            for l in 0..lines {
                let line = patch
                    .line_in_hunk(h, l)
                    .map_err(|e| format!("reading a line failed: {e}"))?;
                text.push(line.origin());
                let content = line.content();
                text.push_str(&String::from_utf8_lossy(content));
                // The last line of a file without a trailing newline comes
                // bare from libgit2; keep the output line-based.
                if !content.ends_with(b"\n") {
                    text.push('\n');
                }
                // Per line, not per hunk: a rewritten or new file is one
                // single hunk of any size.
                if text.len() > MAX_DIFF_BYTES {
                    truncated = true;
                    break 'hunks;
                }
            }
        }
        if truncated {
            break;
        }
    }
    if truncated {
        text.push_str("... diff truncated ...\n");
    }
    Ok(GitDiff {
        file: name,
        text,
        truncated,
        binary,
    })
}

#[tauri::command]
pub async fn git_diff(path: String, file: String) -> Result<GitDiff, String> {
    tokio::task::spawn_blocking(move || diff_blocking(&path, &file))
        .await
        .map_err(|e| format!("diff task failed: {e}"))?
}

// -- stage / unstage ---------------------------------------------------------

fn stage_blocking(raw: &str, files: &[String]) -> Result<(), String> {
    let repo = open_repo(raw)?;
    if files.len() > MAX_FILES_PER_OP {
        return Err(format!(
            "at most {MAX_FILES_PER_OP} files per operation — select fewer"
        ));
    }
    let mut index = repo
        .index()
        .map_err(|e| format!("opening the index failed: {e}"))?;
    for f in files {
        let rel = rel_path(f)?;
        // A deleted worktree file cannot be added — libgit2 stats the path
        // and fails with NotFound — yet a rename or a plain delete must be
        // stageable or its deletion stays a dead leftover forever. Staging
        // such a deletion is exactly dropping the index entry.
        let exists = repo
            .workdir()
            .map(|wd| wd.join(&rel).exists())
            .unwrap_or(false);
        if exists {
            index
                .add_path(&rel)
                .map_err(|e| format!("staging `{f}` failed: {e}"))?;
        } else {
            // Every stage of the path: a conflict settled by deleting the
            // file has no plain entry, only the sides of the conflict.
            index
                .remove_path(&rel)
                .map_err(|e| format!("staging `{f}` failed: {e}"))?;
        }
    }
    index
        .write()
        .map_err(|e| format!("writing the index failed: {e}"))
}

#[tauri::command]
pub async fn git_stage(path: String, files: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || stage_blocking(&path, &files))
        .await
        .map_err(|e| format!("stage task failed: {e}"))?
}

/// Throws away the unstaged changes of the given files: a tracked file goes
/// back to what the index holds (a deleted one comes back), an untracked one
/// goes to the system trash, where it can still be fetched.
fn discard_blocking(raw: &str, files: &[String]) -> Result<(), String> {
    let repo = open_repo(raw)?;
    if files.len() > MAX_FILES_PER_OP {
        return Err(format!(
            "at most {MAX_FILES_PER_OP} files per operation — select fewer"
        ));
    }
    let workdir = repo
        .workdir()
        .ok_or("the repository has no working directory")?
        .to_path_buf();
    let index = repo
        .index()
        .map_err(|e| format!("opening the index failed: {e}"))?;
    if index.has_conflicts() {
        return Err("resolve the conflicts first".to_string());
    }
    let mut tracked = git2::build::CheckoutBuilder::new();
    tracked.force().update_index(false);
    let mut any_tracked = false;
    for f in files {
        let rel = rel_path(f)?;
        if index.get_path(&rel, 0).is_some() {
            // git2 0.22: path() fails instead of panicking on a NUL byte.
            tracked
                .path(&rel)
                .map_err(|e| format!("discarding `{f}` failed: {e}"))?;
            any_tracked = true;
        } else {
            let target = workdir.join(&rel);
            if target.symlink_metadata().is_ok() {
                trash::delete(&target).map_err(|e| format!("discarding `{f}` failed: {e}"))?;
            }
        }
    }
    if any_tracked {
        repo.checkout_index(None, Some(&mut tracked))
            .map_err(|e| format!("discarding the changes failed: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn git_discard(path: String, files: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || discard_blocking(&path, &files))
        .await
        .map_err(|e| format!("discard task failed: {e}"))?
}

/// Unstage = index entry back to the HEAD version, worktree untouched. A path
/// absent from HEAD is simply removed from the index.
fn unstage_blocking(raw: &str, files: &[String]) -> Result<(), String> {
    let repo = open_repo(raw)?;
    if files.len() > MAX_FILES_PER_OP {
        return Err(format!(
            "at most {MAX_FILES_PER_OP} files per operation — select fewer"
        ));
    }
    // No commit yet: nothing is in HEAD, so every staged file is new.
    let head = head_tree_opt(&repo)?;
    let mut index = repo
        .index()
        .map_err(|e| format!("opening the index failed: {e}"))?;
    for f in files {
        let rel = rel_path(f)?;
        // get_path errors when HEAD has no entry for the path: unstaging a
        // file that is new in the index means removing it from the index.
        match head.as_ref().map(|tree| tree.get_path(&rel)) {
            Some(Ok(entry)) => {
                let blob = repo
                    .find_blob(entry.id())
                    .map_err(|e| format!("reading the HEAD blob for `{f}` failed: {e}"))?;
                // A raw entry with zeroed stat info: libgit2 re-stats on the
                // next status, so only oid/mode/size carry meaning here.
                let ie = IndexEntry {
                    ctime: IndexTime::new(0, 0),
                    mtime: IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode: entry.filemode() as u32,
                    uid: 0,
                    gid: 0,
                    file_size: blob.size() as u32,
                    id: entry.id(),
                    flags: 0,
                    flags_extended: 0,
                    path: rel.to_string_lossy().as_bytes().to_vec(),
                };
                index
                    .add(&ie)
                    .map_err(|e| format!("unstage of `{f}` failed: {e}"))?;
            }
            // New in the index but not in HEAD: unstaging means removing it.
            _ => {
                index
                    .remove_path(&rel)
                    .map_err(|e| format!("unstage of `{f}` failed: {e}"))?;
            }
        }
    }
    index
        .write()
        .map_err(|e| format!("writing the index failed: {e}"))
}

#[tauri::command]
pub async fn git_unstage(path: String, files: Vec<String>) -> Result<(), String> {
    tokio::task::spawn_blocking(move || unstage_blocking(&path, &files))
        .await
        .map_err(|e| format!("unstage task failed: {e}"))?
}

// -- commit ------------------------------------------------------------------

/// The committer identity from the user's git config: a commit must carry who
/// authored it. Reads go through a snapshot: libgit2 rejects get_string and
/// get_bytes on a live config object.
fn commit_signature(repo: &Repository) -> Result<git2::Signature<'static>, String> {
    let config = repo
        .config()
        .map_err(|e| format!("reading git config failed: {e}"))?
        .snapshot()
        .map_err(|e| format!("reading git config failed: {e}"))?;
    let name = config
        .get_str("user.name")
        .map_err(|_| "git identity is not configured — set user.name and user.email".to_string())?;
    let email = config
        .get_str("user.email")
        .map_err(|_| "git identity is not configured — set user.name and user.email".to_string())?;
    git2::Signature::now(name, email)
        .map_err(|e| format!("building the commit signature failed: {e}"))
}

fn commit_blocking(raw: &str, message: &str) -> Result<String, String> {
    let mut repo = open_repo(raw)?;
    let msg = message.trim();
    if msg.is_empty() {
        return Err("the commit message is empty".to_string());
    }
    if msg.chars().count() > MAX_COMMIT_MSG_CHARS {
        return Err(format!(
            "the commit message is longer than {MAX_COMMIT_MSG_CHARS} characters"
        ));
    }
    let signature = commit_signature(&repo)?;
    // Concluding a merge (the user resolved a pull's conflicts): the commit
    // needs the merged side as a parent too, or the merge is lost and the next
    // pull conflicts all over again.
    let merging = repo.state() == RepositoryState::Merge;
    let mut merge_heads = Vec::new();
    if merging {
        let index = repo
            .index()
            .map_err(|e| format!("opening the index failed: {e}"))?;
        if index.has_conflicts() {
            return Err("resolve and stage the conflicted files first".to_string());
        }
        repo.mergehead_foreach(|oid| {
            merge_heads.push(*oid);
            true
        })
        .map_err(|e| format!("reading MERGE_HEAD failed: {e}"))?;
    }

    let tree_id = repo
        .index()
        .map_err(|e| format!("opening the index failed: {e}"))?
        .write_tree_to(&repo)
        .map_err(|e| format!("writing the index tree failed: {e}"))?;
    let tree = repo
        .find_tree(tree_id)
        .map_err(|e| format!("reading the new tree failed: {e}"))?;
    // A repository without commits has no parent: this is its first commit.
    let mut parents: Vec<git2::Commit<'_>> = match repo.head() {
        Ok(head) => vec![
            head.peel_to_commit()
                .map_err(|e| format!("reading HEAD failed: {e}"))?,
        ],
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => Vec::new(),
        Err(e) => return Err(format!("reading HEAD failed: {e}")),
    };
    for oid in merge_heads {
        parents.push(
            repo.find_commit(oid)
                .map_err(|e| format!("reading the merged commit failed: {e}"))?,
        );
    }
    let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
    let oid = repo
        .commit(
            Some("HEAD"),
            &signature,
            &signature,
            msg,
            &tree,
            &parent_refs,
        )
        .map_err(|e| format!("the commit failed: {e}"))?;
    if merging {
        repo.cleanup_state()
            .map_err(|e| format!("clearing the merge state failed: {e}"))?;
    }
    Ok(oid.to_string().chars().take(7).collect())
}

#[tauri::command]
pub async fn git_commit(path: String, message: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || commit_blocking(&path, &message))
        .await
        .map_err(|e| format!("commit task failed: {e}"))?
}

// -- branches ----------------------------------------------------------------

fn branches_blocking(raw: &str) -> Result<GitBranches, String> {
    let repo = open_repo(raw)?;
    let current = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().ok().map(str::to_string));
    let mut branches = Vec::new();
    for res in repo
        .branches(Some(BranchType::Local))
        .map_err(|e| format!("listing branches failed: {e}"))?
    {
        // The iterator yields Result<(Branch, BranchType), Error>; an
        // unreadable branch is skipped rather than failing the whole list.
        let (b, _branch_type) = res.map_err(|e| format!("listing branches failed: {e}"))?;
        // Branch::name is the shorthand ("main"); the reference name would
        // carry the refs/heads/ prefix the switcher must not show.
        // Branch::name yields Result<&str> in git2 0.22 (a non-UTF-8 name
        // is an error, not None).
        let Some(name) = b.name().ok() else {
            continue;
        };
        branches.push(GitBranchInfo {
            name: name.to_string(),
            is_head: b.is_head(),
        });
    }
    branches.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(GitBranches { current, branches })
}

#[tauri::command]
pub async fn git_branches(path: String) -> Result<GitBranches, String> {
    tokio::task::spawn_blocking(move || branches_blocking(&path))
        .await
        .map_err(|e| format!("branch list task failed: {e}"))?
}

/// Files that differ between HEAD and `branch` AND carry local changes:
/// checking out would clobber them, so the checkout is refused with this list.
fn checkout_conflicts(repo: &Repository, branch: &str) -> Result<Vec<String>, String> {
    let head = head_tree(repo)?;
    let target = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("`{branch}` is not a local branch: {e}"))?
        .get()
        .peel_to_commit()
        .map_err(|e| format!("`{branch}` does not point at a commit: {e}"))?
        .tree()
        .map_err(|e| format!("reading the target tree failed: {e}"))?;
    let diff = repo
        .diff_tree_to_tree(Some(&head), Some(&target), None)
        .map_err(|e| format!("comparing branches failed: {e}"))?;
    let mut differing: Vec<String> = Vec::new();
    for delta in diff.deltas() {
        if let Some(p) = delta.new_file().path().or_else(|| delta.old_file().path()) {
            differing.push(p.to_string_lossy().replace('\\', "/"));
        }
    }
    // Local changes: any status entry except untracked (an untracked file only
    // blocks a checkout when the target branch ADDS a file at that path).
    let mut dirty: Vec<String> = Vec::new();
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true).recurse_untracked_dirs(true);
    let statuses = repo
        .statuses(Some(&mut opts))
        .map_err(|e| format!("status failed: {e}"))?;
    for status in &statuses {
        let Some(p) = status.path().ok() else {
            continue;
        };
        let p = p.to_string().replace('\\', "/");
        if status.status().contains(git2::Status::WT_NEW) {
            // An untracked file only blocks the checkout when the target
            // branch adds a file at the same path; anything else is left be.
            if differing.contains(&p) {
                dirty.push(p);
            }
            continue;
        }
        dirty.push(p);
    }
    Ok(differing
        .into_iter()
        .filter(|p| dirty.contains(p))
        .collect())
}

fn checkout_blocking(raw: &str, branch: &str) -> Result<(), String> {
    let repo = open_repo(raw)?;
    let conflicts = checkout_conflicts(&repo, branch)?;
    if !conflicts.is_empty() {
        return Err(format!(
            "checkout refused — these files have local changes the branch would overwrite: {}",
            conflicts.join(", ")
        ));
    }
    let target = repo
        .find_branch(branch, BranchType::Local)
        .map_err(|e| format!("`{branch}` is not a local branch: {e}"))?
        .get()
        .peel_to_commit()
        .map_err(|e| format!("`{branch}` does not point at a commit: {e}"))?;
    // The worktree moves first, HEAD after: a safe checkout compares against
    // the HEAD it leaves, so it rewrites only the files the branch changes
    // and keeps every local change to a file both branches share. A refusal
    // leaves HEAD where it was.
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.safe();
    repo.checkout_tree(target.as_object(), Some(&mut checkout))
        .map_err(|e| format!("checking out `{branch}` failed: {e}"))?;
    repo.set_head(&format!("refs/heads/{branch}"))
        .map_err(|e| format!("switching to `{branch}` failed: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn git_checkout(path: String, branch: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || checkout_blocking(&path, &branch))
        .await
        .map_err(|e| format!("checkout task failed: {e}"))?
}

// -- pull / push -------------------------------------------------------------

/// The upstream pair (remote name, merge ref) of the current branch, or None
/// when the branch tracks nothing.
fn upstream_of(repo: &Repository) -> Result<Option<(String, String)>, String> {
    let head = repo
        .head()
        .map_err(|_| "HEAD is unborn — nothing to pull or push".to_string())?;
    let Some(branch) = head.shorthand().ok() else {
        return Err("HEAD is detached — pull/push need a branch".to_string());
    };
    // Snapshot: libgit2 rejects string reads on a live config object.
    let config = repo
        .config()
        .map_err(|e| format!("reading git config failed: {e}"))?
        .snapshot()
        .map_err(|e| format!("reading git config failed: {e}"))?;
    let remote = config.get_str(&format!("branch.{branch}.remote")).ok();
    let merge = config.get_str(&format!("branch.{branch}.merge")).ok();
    Ok(match (remote, merge) {
        (Some(r), Some(m)) => Some((r.to_string(), m.to_string())),
        _ => None,
    })
}

/// Host of a remote URL, for the credential host-match rule.
fn url_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// The vault token for `remote_url` when its host matches the configured
/// base host — the same rule as clone: the credential never travels to a
/// host the user did not configure. Read before the blocking clone-free ops
/// so the async vault read never runs inside spawn_blocking.
async fn token_for_url(app: &tauri::AppHandle, base_url: &str, remote_url: &str) -> Option<String> {
    let base = reqwest::Url::parse(base_url.trim()).ok()?;
    let remote = reqwest::Url::parse(remote_url.trim()).ok()?;
    if base.scheme() != "https" || remote.scheme() != "https" {
        return None;
    }
    if remote.host_str() != base.host_str() {
        return None;
    }
    keys::read_secret(app, "github")
        .await
        .ok()
        .flatten()
        .filter(|t| !t.is_empty())
}

/// Resolves the upstream remote and its URL for `raw` (blocking, cheap).
fn remote_info(raw: &str) -> Result<(String, String), String> {
    let repo = open_repo(raw)?;
    let (remote_name, _merge_ref) =
        upstream_of(&repo)?.ok_or_else(|| "the current branch has no upstream".to_string())?;
    let remote = repo
        .find_remote(&remote_name)
        .map_err(|e| format!("remote `{remote_name}` is missing: {e}"))?;
    let url = remote.url().map(str::to_string).unwrap_or_default();
    Ok((remote_name, url))
}

/// The push target for `raw`: the remote the current branch is configured to
/// push to (branch.<name>.remote) plus its URL. The merge ref is NOT required
/// here — a first push sets it afterwards, like `git push -u`.
fn push_target(raw: &str) -> Result<(String, String), String> {
    let repo = open_repo(raw)?;
    let head = repo
        .head()
        .map_err(|_| "HEAD is unborn — nothing to push".to_string())?;
    let branch = head
        .shorthand()
        .ok()
        .map(str::to_string)
        .ok_or_else(|| "HEAD is detached — push needs a branch".to_string())?;
    // Snapshot: libgit2 rejects string reads on a live config object.
    let config = repo
        .config()
        .map_err(|e| format!("reading git config failed: {e}"))?
        .snapshot()
        .map_err(|e| format!("reading git config failed: {e}"))?;
    let remote_name = match config.get_str(&format!("branch.{branch}.remote")) {
        Ok(name) => name.to_string(),
        // A branch that never was pushed names no remote. With exactly one
        // remote there is no doubt where it goes; with several, the user's
        // configuration has to say.
        Err(_) => only_remote(&repo)
            .ok_or_else(|| "the current branch has no upstream — nothing to push to".to_string())?,
    };
    let remote = repo
        .find_remote(&remote_name)
        .map_err(|e| format!("remote `{remote_name}` is missing: {e}"))?;
    let url = remote.url().map(str::to_string).unwrap_or_default();
    Ok((remote_name, url))
}

/// The repository's remote when it has exactly one.
fn only_remote(repo: &Repository) -> Option<String> {
    let names = repo.remotes().ok()?;
    let mut names = names.iter().filter_map(|n| n.ok());
    let first = names.next()?;
    names.next().is_none().then(|| first.to_string())
}

/// A pull that could not touch the worktree; local changes in its way are the
/// usual reason and deserve a plain sentence.
fn pull_refused(e: git2::Error) -> String {
    if e.code() == git2::ErrorCode::Conflict {
        "pull refused — it would overwrite local changes; commit or discard them first".to_string()
    } else {
        format!("pull failed: {e}")
    }
}

fn pull_blocking(
    raw: &str,
    remote_name: &str,
    branch: &str,
    remote_url: &str,
    token: Option<&str>,
) -> Result<GitPullResult, String> {
    let repo = open_repo(raw)?;
    if repo.state() != RepositoryState::Clean {
        return Err(
            "a merge or rebase is still in progress — finish it before pulling".to_string(),
        );
    }
    let mut remote = repo
        .find_remote(remote_name)
        .map_err(|e| format!("remote `{remote_name}` is missing: {e}"))?;
    let host = url_host(remote.url().unwrap_or(""));
    let cbs = github::token_callbacks(token, &host);
    let mut fetch_opts = git2::FetchOptions::new();
    fetch_opts.remote_callbacks(cbs);
    // The configured fetch refspecs: exactly what the CLI would fetch.
    // Each refspec arrives as Result<&str, Error>: a non-UTF-8 or unreadable
    // refspec is skipped rather than failing the whole fetch.
    let refspecs: Vec<String> = remote
        .fetch_refspecs()
        .map_err(|e| format!("reading fetch refspecs failed: {e}"))?
        .iter()
        .filter_map(|r| r.ok())
        .map(str::to_string)
        .collect();
    remote
        .fetch(&refspecs, Some(&mut fetch_opts), None)
        .map_err(|e| format!("fetch failed: {e}"))?;

    let local = repo
        .head()
        .map_err(|_| "HEAD is unborn".to_string())?
        .peel_to_commit()
        .map_err(|e| format!("reading HEAD failed: {e}"))?;
    // The upstream branch as the fetch recorded it, looked up by name. The
    // first line of FETCH_HEAD is only the upstream while that still exists
    // on the server; once it is deleted there, the first line is some other
    // branch, which must never be merged in its place.
    let (_remote, merge_ref) =
        upstream_of(&repo)?.ok_or_else(|| "the current branch has no upstream".to_string())?;
    let mut fetched_oid = None;
    repo.fetchhead_foreach(|ref_name, _url, oid, _is_merge| {
        if ref_name == merge_ref {
            fetched_oid = Some(*oid);
        }
        true
    })
    .map_err(|e| format!("reading FETCH_HEAD failed: {e}"))?;
    let fetched = fetched_oid
        .ok_or_else(|| {
            format!(
                "the upstream branch `{}` no longer exists on `{remote_name}`",
                merge_ref.trim_start_matches("refs/heads/")
            )
        })
        .and_then(|oid| {
            repo.find_commit(oid)
                .map_err(|e| format!("reading FETCH_HEAD failed: {e}"))
        })?;
    let (_ahead, behind) = repo
        .graph_ahead_behind(local.id(), fetched.id())
        .map_err(|e| format!("comparing refs failed: {e}"))?;
    if behind == 0 {
        return Ok(GitPullResult {
            outcome: "up-to-date",
            conflicts: Vec::new(),
        });
    }
    // Fast-forward: the fetched commit descends from HEAD. Check it out, then
    // move the branch ref — libgit2's merge never updates HEAD on its own.
    // The checkout comes first: it compares against HEAD, so it refuses to
    // overwrite local changes, and a refusal leaves the branch where it was.
    if repo
        .graph_descendant_of(fetched.id(), local.id())
        .unwrap_or(false)
    {
        let mut checkout = git2::build::CheckoutBuilder::new();
        checkout.safe();
        repo.checkout_tree(fetched.as_object(), Some(&mut checkout))
            .map_err(pull_refused)?;
        let mut reference = repo
            .find_reference(&format!("refs/heads/{branch}"))
            .map_err(|e| format!("moving the branch ref failed: {e}"))?;
        reference
            .set_target(fetched.id(), "pull: fast-forward")
            .map_err(|e| format!("fast-forward failed: {e}"))?;
        return Ok(GitPullResult {
            outcome: "merged",
            conflicts: Vec::new(),
        });
    }
    // Everything that can refuse the merge is checked before it starts: a
    // refusal afterwards would leave the repository half merged.
    let signature = commit_signature(&repo)?;
    // Staged changes would ride into the merge commit unasked, even on
    // files the merge does not touch.
    let staged = repo
        .diff_tree_to_index(
            Some(
                &local
                    .tree()
                    .map_err(|e| format!("reading the HEAD tree failed: {e}"))?,
            ),
            None,
            None,
        )
        .map_err(|e| format!("comparing the index failed: {e}"))?
        .deltas()
        .len();
    if staged > 0 {
        return Err(
            "pull refused — there are staged changes; commit or unstage them first".to_string(),
        );
    }
    // The merge base label must match what fetch recorded: branch name and
    // remote URL come from the same pair the fetch used.
    let annotated = repo
        .annotated_commit_from_fetchhead(branch, remote_url, &fetched.id())
        .map_err(|e| format!("annotating FETCH_HEAD failed: {e}"))?;
    // A real merge: libgit2 stages the result and leaves the repo in a
    // merging state; writing the merge commit is ours to do.
    // Content conflicts land in the index; an error here means the merge did
    // not start (local changes in its way).
    repo.merge(&[&annotated], None, None)
        .map_err(pull_refused)?;
    // Conflicted paths come from the index, the same source the status
    // command reads. The merge state stays for the user to resolve.
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(false);
    let mut conflicts = Vec::new();
    let statuses = repo
        .statuses(Some(&mut opts))
        .map_err(|e| format!("status after conflict failed: {e}"))?;
    for status in &statuses {
        if status.status().contains(git2::Status::CONFLICTED)
            && let Some(p) = status.path().ok()
        {
            conflicts.push(p.to_string());
        }
    }
    if !conflicts.is_empty() {
        return Ok(GitPullResult {
            outcome: "conflicts",
            conflicts,
        });
    }
    // Clean merge: commit the staged result on both parents and leave no
    // merging state behind.
    let head_commit = repo
        .head()
        .map_err(|_| "HEAD is unborn".to_string())?
        .peel_to_commit()
        .map_err(|e| format!("reading HEAD failed: {e}"))?;
    let merge_head = repo
        .find_reference("MERGE_HEAD")
        .map_err(|e| format!("reading MERGE_HEAD failed: {e}"))?
        .peel_to_commit()
        .map_err(|e| format!("reading MERGE_HEAD failed: {e}"))?;
    let tree_id = repo
        .index()
        .map_err(|e| format!("opening the index failed: {e}"))?
        .write_tree_to(&repo)
        .map_err(|e| format!("writing the index tree failed: {e}"))?;
    let tree = repo
        .find_tree(tree_id)
        .map_err(|e| format!("reading the merged tree failed: {e}"))?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        &format!("Merge branch '{branch}' of {remote_url}"),
        &tree,
        &[&head_commit, &merge_head],
    )
    .map_err(|e| format!("the merge commit failed: {e}"))?;
    repo.cleanup_state()
        .map_err(|e| format!("clearing the merge state failed: {e}"))?;
    Ok(GitPullResult {
        outcome: "merged",
        conflicts: Vec::new(),
    })
}

/// Takes an open merge back: the files it touched read as before the pull,
/// the index matches HEAD and the merge state is gone. Files the merge did
/// not touch keep their uncommitted changes.
fn merge_abort_blocking(raw: &str) -> Result<(), String> {
    let repo = open_repo(raw)?;
    if repo.state() != RepositoryState::Merge {
        return Err("no merge is in progress".to_string());
    }
    let fail = |what: &str, e: git2::Error| format!("{what} failed: {e}");
    let head = repo
        .head()
        .and_then(|h| h.peel_to_commit())
        .map_err(|e| fail("reading HEAD", e))?;
    let theirs = repo
        .find_reference("MERGE_HEAD")
        .and_then(|r| r.peel_to_commit())
        .map_err(|e| fail("reading MERGE_HEAD", e))?;
    let head_tree = head.tree().map_err(|e| fail("reading HEAD", e))?;
    // What the merge may have written: every path that differs between the
    // two sides. (A merge only starts when none of them had local changes.)
    let theirs_tree = theirs.tree().map_err(|e| fail("reading MERGE_HEAD", e))?;
    let diff = repo
        .diff_tree_to_tree(Some(&head_tree), Some(&theirs_tree), None)
        .map_err(|e| fail("comparing the two sides", e))?;
    let mut touched: Vec<PathBuf> = Vec::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(p) = file.path()
                && !touched.iter().any(|t| t == p)
            {
                touched.push(p.to_path_buf());
            }
        }
    }
    let workdir = repo
        .workdir()
        .ok_or("a bare repository has no working tree to write")?
        .to_path_buf();
    let mut index = repo.index().map_err(|e| fail("opening the index", e))?;
    index
        .read_tree(&head_tree)
        .and_then(|()| index.write())
        .map_err(|e| fail("resetting the index", e))?;
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force().disable_pathspec_match(true);
    let mut any = false;
    for path in &touched {
        if head_tree.get_path(path).is_ok() {
            // git2 0.22: path() fails instead of panicking on a NUL byte.
            checkout
                .path(path)
                .map_err(|e| fail("checking out the merged file", e))?;
            any = true;
        } else {
            // Only the other side has it: the merge brought it in.
            let _ = std::fs::remove_file(workdir.join(path));
        }
    }
    // Without a path the checkout would take everything back.
    if any {
        repo.checkout_tree(head_tree.as_object(), Some(&mut checkout))
            .map_err(|e| fail("restoring the files", e))?;
    }
    repo.cleanup_state()
        .map_err(|e| fail("clearing the merge state", e))
}

/// Takes back a merge that is still open (a pull that ended in conflicts).
#[tauri::command]
pub async fn git_merge_abort(path: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || merge_abort_blocking(&path))
        .await
        .map_err(|e| format!("merge abort task failed: {e}"))?
}

#[tauri::command]
pub async fn git_pull(
    app: tauri::AppHandle,
    path: String,
    base_url: String,
) -> Result<GitPullResult, String> {
    let (remote_name, remote_url) = {
        let p = path.clone();
        tokio::task::spawn_blocking(move || remote_info(&p))
            .await
            .map_err(|e| format!("pull task failed: {e}"))??
    };
    let branch = {
        let p = path.clone();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo(&p)?;
            let head = repo.head().map_err(|_| "HEAD is unborn".to_string())?;
            head.shorthand()
                .ok()
                .map(str::to_string)
                .ok_or_else(|| "HEAD is detached — pull needs a branch".to_string())
        })
        .await
        .map_err(|e| format!("pull task failed: {e}"))??
    };
    let token = token_for_url(&app, &base_url, &remote_url).await;
    tokio::task::spawn_blocking(move || {
        pull_blocking(&path, &remote_name, &branch, &remote_url, token.as_deref())
    })
    .await
    .map_err(|e| format!("pull task failed: {e}"))?
}

fn push_blocking(raw: &str, remote_name: &str, token: Option<&str>) -> Result<String, String> {
    let repo = open_repo(raw)?;
    let head = repo.head().map_err(|_| "HEAD is unborn".to_string())?;
    let branch = head
        .shorthand()
        .ok()
        .ok_or_else(|| "HEAD is detached".to_string())?
        .to_string();
    let mut remote = repo
        .find_remote(remote_name)
        .map_err(|e| format!("remote `{remote_name}` is missing: {e}"))?;
    let host = url_host(remote.url().unwrap_or(""));
    let mut cbs = github::token_callbacks(token, &host);
    // A ref the server turns down (protected branch, hook) is not an error to
    // libgit2; it is only reported here.
    let rejected: Rc<RefCell<Option<String>>> = Rc::default();
    let slot = Rc::clone(&rejected);
    cbs.push_update_reference(move |_ref, status| {
        if let Some(reason) = status {
            *slot.borrow_mut() = Some(reason.to_string());
        }
        Ok(())
    });
    let mut push_opts = git2::PushOptions::new();
    push_opts.remote_callbacks(cbs);
    // Never force: a non-fast-forward is refused by the remote, and that is
    // the safety net the user asked for.
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    remote
        .push(&[refspec], Some(&mut push_opts))
        .map_err(|e| format!("push failed: {e}"))?;
    if let Some(reason) = rejected.borrow_mut().take() {
        return Err(format!("the server rejected the push: {reason}"));
    }
    // First push of a branch that only had its remote configured: record the
    // merge ref so the next pull and the sync counts work without extra
    // configuration (the remote name was already there — push_target read it).
    // The merge check reads through a snapshot (libgit2 rejects string reads
    // on a live config); the write goes to the live config, which is the one
    // that persists to .git/config.
    let mut live = repo
        .config()
        .map_err(|e| format!("reading git config failed: {e}"))?;
    let snapshot = live
        .snapshot()
        .map_err(|e| format!("reading git config failed: {e}"))?;
    let merge_set = snapshot
        .get_string(&format!("branch.{branch}.merge"))
        .is_ok();
    // Pushed to the only remote without a configured one: record it too, or
    // the merge ref below would point nowhere.
    if snapshot
        .get_string(&format!("branch.{branch}.remote"))
        .is_err()
    {
        live.set_str(&format!("branch.{branch}.remote"), remote_name)
            .map_err(|e| format!("setting the upstream remote failed: {e}"))?;
    }
    if !merge_set {
        live.set_str(
            &format!("branch.{branch}.merge"),
            &format!("refs/heads/{branch}"),
        )
        .map_err(|e| format!("setting the upstream ref failed: {e}"))?;
    }
    Ok(branch)
}

#[tauri::command]
pub async fn git_push(
    app: tauri::AppHandle,
    path: String,
    base_url: String,
) -> Result<String, String> {
    let (remote_name, remote_url) = {
        let p = path.clone();
        tokio::task::spawn_blocking(move || push_target(&p))
            .await
            .map_err(|e| format!("push task failed: {e}"))??
    };
    let token = token_for_url(&app, &base_url, &remote_url).await;
    tokio::task::spawn_blocking(move || push_blocking(&path, &remote_name, token.as_deref()))
        .await
        .map_err(|e| format!("push task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::{Signature, StatusOptions};
    use std::fs;

    /// Fixture repo on a deterministic branch ("main") with one committed
    /// file — the same shape as the git.rs fixture, plus a local identity so
    /// commit_blocking never depends on the machine's global git config.
    fn fixture() -> (tempfile::TempDir, Repository, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let repo = Repository::init(root.clone()).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        {
            let mut cfg = repo.config().unwrap();
            cfg.set_str("user.name", "Test").unwrap();
            // Git for Windows turns this on globally; the tests compare bytes.
            cfg.set_str("core.autocrlf", "false").unwrap();
            cfg.set_str("user.email", "test@example.com").unwrap();
        }
        fs::write(root.join("tracked.txt"), "one\n").unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(&repo).unwrap()).unwrap();
        repo.commit(Some("refs/heads/main"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        drop(index);
        (dir, repo, root)
    }

    fn root_str(root: &Path) -> String {
        root.to_string_lossy().into_owned()
    }

    fn has_index_change(root: &Path, file: &str, flag: git2::Status) -> bool {
        let repo = Repository::open(root).unwrap();
        let mut opts = StatusOptions::new();
        opts.include_untracked(true);
        repo.statuses(Some(&mut opts))
            .unwrap()
            .iter()
            .any(|s| s.path().ok() == Some(file) && s.status().contains(flag))
    }

    #[test]
    fn an_open_merge_is_taken_back_without_touching_other_changes() {
        let (_dir, repo, root) = fixture();
        let raw = root_str(&root);
        fs::write(root.join("keep.txt"), "kept\n").unwrap();
        stage_blocking(&raw, &["keep.txt".to_string()]).unwrap();
        commit_blocking(&raw, "base").unwrap();
        let base = repo.head().unwrap().peel_to_commit().unwrap();

        // The other side changes the shared file and brings a new one.
        repo.branch("other", &base, false).unwrap();
        checkout_blocking(&raw, "other").unwrap();
        fs::write(root.join("tracked.txt"), "theirs\n").unwrap();
        fs::write(root.join("new.txt"), "new\n").unwrap();
        stage_blocking(&raw, &["tracked.txt".to_string(), "new.txt".to_string()]).unwrap();
        commit_blocking(&raw, "theirs").unwrap();
        let theirs = repo.head().unwrap().peel_to_commit().unwrap();
        checkout_blocking(&raw, "main").unwrap();
        fs::write(root.join("tracked.txt"), "ours\n").unwrap();
        stage_blocking(&raw, &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&raw, "ours").unwrap();
        // Unrelated work in progress.
        fs::write(root.join("keep.txt"), "mine\n").unwrap();

        assert!(merge_abort_blocking(&raw).unwrap_err().contains("no merge"));
        let annotated = repo.find_annotated_commit(theirs.id()).unwrap();
        repo.merge(&[&annotated], None, None).unwrap();
        assert_eq!(repo.state(), RepositoryState::Merge);
        assert!(repo.index().unwrap().has_conflicts());
        assert!(root.join("new.txt").exists());

        merge_abort_blocking(&raw).unwrap();
        assert_eq!(repo.state(), RepositoryState::Clean);
        let mut index = repo.index().unwrap();
        index.read(true).unwrap();
        assert!(!index.has_conflicts());
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "ours\n"
        );
        assert!(!root.join("new.txt").exists());
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "mine\n");
        // Only the unrelated edit is left as a change.
        let mut opts = StatusOptions::new();
        opts.include_untracked(true);
        let left: Vec<String> = repo
            .statuses(Some(&mut opts))
            .unwrap()
            .iter()
            .filter_map(|s| s.path().ok().map(String::from))
            .collect();
        assert_eq!(left, ["keep.txt"]);
    }

    #[test]
    fn staging_a_deleted_file_records_the_deletion() {
        let (_dir, _repo, root) = fixture();
        fs::remove_file(root.join("tracked.txt")).unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        // The deletion is staged: no index entry left, and the status reads
        // as a staged delete instead of an unstaged leftover.
        let repo = Repository::open(&root).unwrap();
        assert!(
            repo.index()
                .unwrap()
                .get_path(Path::new("tracked.txt"), 0)
                .is_none()
        );
        assert!(has_index_change(
            &root,
            "tracked.txt",
            git2::Status::INDEX_DELETED
        ));
        // A rename is delete + add; both sides stage cleanly now.
        fs::write(root.join("renamed.txt"), "new\n").unwrap();
        stage_blocking(&root_str(&root), &["renamed.txt".to_string()]).unwrap();
        let repo = Repository::open(&root).unwrap();
        assert!(
            repo.index()
                .unwrap()
                .get_path(Path::new("renamed.txt"), 0)
                .is_some()
        );
    }

    #[test]
    fn diff_shows_changes_and_flags_binary_and_truncation() {
        let (_dir, _repo, root) = fixture();
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        let diff = diff_blocking(&root_str(&root), "tracked.txt").unwrap();
        assert!(!diff.binary);
        assert!(!diff.truncated);
        assert!(diff.text.contains("+two"));

        // Binary: a NUL byte in the workdir version makes the delta binary.
        fs::write(root.join("tracked.txt"), b"one\n\x00binary\n").unwrap();
        let diff = diff_blocking(&root_str(&root), "tracked.txt").unwrap();
        assert!(diff.binary);
        assert!(diff.text.contains("Binary files differ"));

        // Truncation: far past the cap, the text ends with the marker.
        let big = "a".repeat(40) + "\n";
        fs::write(root.join("tracked.txt"), big.repeat(20_000)).unwrap();
        let diff = diff_blocking(&root_str(&root), "tracked.txt").unwrap();
        assert!(diff.truncated);
        assert!(diff.text.ends_with("... diff truncated ...\n"));
    }

    #[test]
    fn stage_and_unstage_roundtrip() {
        let (_dir, _repo, root) = fixture();
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        let files = vec!["tracked.txt".to_string()];
        stage_blocking(&root_str(&root), &files).unwrap();
        assert!(has_index_change(
            &root,
            "tracked.txt",
            git2::Status::INDEX_MODIFIED
        ));
        // Unstage restores the index entry to HEAD; the worktree keeps "two".
        unstage_blocking(&root_str(&root), &files).unwrap();
        assert!(!has_index_change(
            &root,
            "tracked.txt",
            git2::Status::INDEX_MODIFIED
        ));
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "two\n"
        );

        // A file new in the index: unstaging removes it from the index.
        fs::write(root.join("fresh.txt"), "f\n").unwrap();
        let fresh = vec!["fresh.txt".to_string()];
        stage_blocking(&root_str(&root), &fresh).unwrap();
        unstage_blocking(&root_str(&root), &fresh).unwrap();
        let repo = Repository::open(&root).unwrap();
        assert!(
            repo.index()
                .unwrap()
                .get_path(Path::new("fresh.txt"), 0)
                .is_none()
        );
        assert!(has_index_change(&root, "fresh.txt", git2::Status::WT_NEW));
    }

    #[test]
    fn commit_advances_head_and_rejects_bad_messages() {
        let (_dir, _repo, root) = fixture();
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        let short = commit_blocking(&root_str(&root), "second\n").unwrap();
        assert_eq!(short.len(), 7);
        let repo = Repository::open(&root).unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.message().unwrap().trim(), "second");
        assert!(commit_blocking(&root_str(&root), "   ").is_err());
        assert!(commit_blocking(&root_str(&root), &"x".repeat(4001)).is_err());
    }

    /// Leaves the fixture in a merge whose tracked.txt and gone.txt conflict.
    fn conflicted_merge(repo: &Repository, root: &Path) {
        let raw = root_str(root);
        fs::write(root.join("gone.txt"), "base\n").unwrap();
        stage_blocking(&raw, &["gone.txt".to_string()]).unwrap();
        commit_blocking(&raw, "base").unwrap();
        let base = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("other", &base, false).unwrap();
        for (branch, text) in [("other", "theirs\n"), ("main", "ours\n")] {
            checkout_blocking(&raw, branch).unwrap();
            fs::write(root.join("tracked.txt"), text).unwrap();
            fs::write(root.join("gone.txt"), text).unwrap();
            stage_blocking(&raw, &["tracked.txt".to_string(), "gone.txt".to_string()]).unwrap();
            commit_blocking(&raw, branch).unwrap();
        }
        let other = repo.find_reference("refs/heads/other").unwrap();
        let theirs = repo.reference_to_annotated_commit(&other).unwrap();
        repo.merge(&[&theirs], None, None).unwrap();
        assert!(repo.index().unwrap().has_conflicts());
    }

    #[test]
    fn a_conflicted_merge_is_finished_by_staging_and_committing() {
        let (_dir, repo, root) = fixture();
        conflicted_merge(&repo, &root);
        let raw = root_str(&root);
        assert!(commit_blocking(&raw, "too early").is_err());

        // One conflict is settled by editing the file, one by deleting it.
        fs::write(root.join("tracked.txt"), "both\n").unwrap();
        fs::remove_file(root.join("gone.txt")).unwrap();
        stage_blocking(&raw, &["tracked.txt".to_string(), "gone.txt".to_string()]).unwrap();
        let mut index = repo.index().unwrap();
        index.read(true).unwrap();
        assert!(!index.has_conflicts());

        commit_blocking(&raw, "merged").unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.parent_count(), 2);
        assert_eq!(repo.state(), RepositoryState::Clean);
        assert!(head.tree().unwrap().get_name("gone.txt").is_none());
    }

    #[test]
    fn discard_returns_tracked_files_to_the_index() {
        let (_dir, _repo, root) = fixture();
        let raw = root_str(&root);
        fs::write(root.join("second.txt"), "staged\n").unwrap();
        stage_blocking(&raw, &["second.txt".to_string()]).unwrap();
        // One file edited after staging, one deleted, one left alone.
        fs::write(root.join("second.txt"), "later edit\n").unwrap();
        fs::remove_file(root.join("tracked.txt")).unwrap();
        discard_blocking(&raw, &["second.txt".to_string(), "tracked.txt".to_string()]).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("second.txt")).unwrap(),
            "staged\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "one\n"
        );
        assert!(discard_blocking(&raw, &["../outside.txt".to_string()]).is_err());
    }

    #[test]
    fn checkout_refuses_conflicts_then_switches() {
        let (_dir, repo, root) = fixture();
        // A second branch whose tracked.txt differs from main's.
        fs::write(root.join("tracked.txt"), "feature\n").unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(&repo).unwrap()).unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(
            Some("refs/heads/feature"),
            &sig,
            &sig,
            "feature",
            &tree,
            &[&parent],
        )
        .unwrap();
        // The index still holds the feature blob staged against main; a hard
        // reset returns index and worktree to main so the only local change
        // is the dirty file written below.
        let head_oid = repo.head().unwrap().peel_to_commit().unwrap().id();
        let head_obj = repo.find_object(head_oid, None).unwrap();
        repo.reset(&head_obj, git2::ResetType::Hard, None).unwrap();

        let listed = branches_blocking(&root_str(&root)).unwrap();
        assert_eq!(listed.current.as_deref(), Some("main"));
        let names: Vec<&str> = listed.branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, vec!["feature", "main"]);
        assert_eq!(listed.branches.iter().filter(|b| b.is_head).count(), 1);

        // Dirty main on a path feature changes: refused, file listed.
        fs::write(root.join("tracked.txt"), "dirty\n").unwrap();
        let err = checkout_blocking(&root_str(&root), "feature").unwrap_err();
        assert!(err.contains("tracked.txt"), "error was: {err}");

        // Clean again: the checkout succeeds and the worktree follows.
        fs::write(root.join("tracked.txt"), "one\n").unwrap();
        checkout_blocking(&root_str(&root), "feature").unwrap();
        let repo = Repository::open(&root).unwrap();
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "feature");
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "feature\n"
        );

        // A local change to a file both branches share survives the switch,
        // staged or not.
        fs::write(root.join("shared.txt"), "shared\n").unwrap();
        stage_blocking(&root_str(&root), &["shared.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "shared").unwrap();
        checkout_blocking(&root_str(&root), "main").unwrap();
        assert!(!root.join("shared.txt").exists());
        checkout_blocking(&root_str(&root), "feature").unwrap();
        repo.branch(
            "twin",
            &repo.head().unwrap().peel_to_commit().unwrap(),
            false,
        )
        .unwrap();
        fs::write(root.join("shared.txt"), "my work\n").unwrap();
        fs::write(root.join("tracked.txt"), "staged work\n").unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        checkout_blocking(&root_str(&root), "twin").unwrap();
        assert_eq!(repo.head().unwrap().shorthand().unwrap(), "twin");
        assert_eq!(
            fs::read_to_string(root.join("shared.txt")).unwrap(),
            "my work\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "staged work\n"
        );
    }

    #[test]
    fn push_and_pull_roundtrip_against_bare_remote() {
        let dir = tempfile::tempdir().unwrap();
        let bare_path = dir.path().join("remote.git");
        let bare = Repository::init_bare(&bare_path).unwrap();
        bare.set_head("refs/heads/main").unwrap();
        let bare_url = reqwest::Url::from_file_path(&bare_path)
            .unwrap()
            .to_string();

        let (_dir_a, _repo_a, root) = fixture();
        // Remote configured WITHOUT a merge ref: the first push must work and
        // record the merge ref itself.
        {
            let mut cfg = _repo_a.config().unwrap();
            cfg.set_str("remote.origin.url", &bare_url).unwrap();
            cfg.set_str("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
                .unwrap();
            cfg.set_str("branch.main.remote", "origin").unwrap();
        }
        assert_eq!(
            push_blocking(&root_str(&root), "origin", None).unwrap(),
            "main"
        );
        assert!(bare.find_reference("refs/heads/main").is_ok());
        {
            // String reads need a snapshot: libgit2 rejects them on a live config.
            let cfg = _repo_a.config().unwrap().snapshot().unwrap();
            assert_eq!(cfg.get_str("branch.main.merge").unwrap(), "refs/heads/main");
        }

        // A second worktree clones the bare remote and pushes its own commit.
        let clone_path = dir.path().join("clone");
        let clone = Repository::clone(&bare_url, &clone_path).unwrap();
        {
            let mut cfg = clone.config().unwrap();
            cfg.set_str("user.name", "Test").unwrap();
            cfg.set_str("core.autocrlf", "false").unwrap();
            cfg.set_str("user.email", "test@example.com").unwrap();
        }
        fs::write(clone_path.join("tracked.txt"), "b1\n").unwrap();
        stage_blocking(&root_str(&clone_path), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&clone_path), "from clone").unwrap();
        // The bare remote only sees what is pushed to it.
        push_blocking(&root_str(&clone_path), "origin", None).unwrap();

        // Pull merges it into the first worktree.
        let res = pull_blocking(&root_str(&root), "origin", "main", &bare_url, None).unwrap();
        assert_eq!(res.outcome, "merged");
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "b1\n"
        );
        // Nothing diverged, so it is a fast-forward, not a merge commit.
        let head = _repo_a.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.parent_count(), 1);
        assert!(
            _repo_a
                .statuses(Some(StatusOptions::new().include_untracked(true)))
                .unwrap()
                .is_empty()
        );
        // Second pull: nothing to do.
        let res = pull_blocking(&root_str(&root), "origin", "main", &bare_url, None).unwrap();
        assert_eq!(res.outcome, "up-to-date");

        // Divergent edits on the same path: pull reports the conflicted file.
        fs::write(clone_path.join("tracked.txt"), "b2\n").unwrap();
        stage_blocking(&root_str(&clone_path), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&clone_path), "clone diverges").unwrap();
        push_blocking(&root_str(&clone_path), "origin", None).unwrap();
        fs::write(root.join("tracked.txt"), "a2\n").unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "root diverges").unwrap();
        let res = pull_blocking(&root_str(&root), "origin", "main", &bare_url, None).unwrap();
        assert_eq!(res.outcome, "conflicts");
        assert!(res.conflicts.iter().any(|p| p == "tracked.txt"));

        // Neither a commit nor another pull may run over the open conflict.
        assert!(commit_blocking(&root_str(&root), "too early").is_err());
        assert!(pull_blocking(&root_str(&root), "origin", "main", &bare_url, None).is_err());

        // Resolved: the commit joins both sides and ends the merge.
        fs::write(root.join("tracked.txt"), "both\n").unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "resolve").unwrap();
        let head = _repo_a.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.parent_count(), 2);
        assert_eq!(_repo_a.state(), RepositoryState::Clean);
        push_blocking(&root_str(&root), "origin", None).unwrap();
        let res = pull_blocking(&root_str(&root), "origin", "main", &bare_url, None).unwrap();
        assert_eq!(res.outcome, "up-to-date");

        // A fast-forward never overwrites a local edit and leaves HEAD alone.
        let res = pull_blocking(&root_str(&clone_path), "origin", "main", &bare_url, None);
        assert_eq!(res.unwrap().outcome, "merged");
        fs::write(root.join("tracked.txt"), "b3\n").unwrap();
        stage_blocking(&root_str(&root), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "b3").unwrap();
        push_blocking(&root_str(&root), "origin", None).unwrap();
        fs::write(clone_path.join("tracked.txt"), "my edit\n").unwrap();
        let before = clone.head().unwrap().target();
        let refused = pull_blocking(&root_str(&clone_path), "origin", "main", &bare_url, None);
        assert!(refused.is_err_and(|e| e.contains("local changes")));
        assert_eq!(clone.head().unwrap().target(), before);
        assert_eq!(
            fs::read_to_string(clone_path.join("tracked.txt")).unwrap(),
            "my edit\n"
        );
    }

    #[test]
    fn push_the_server_turns_down_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bare_path = dir.path().join("remote.git");
        let bare = Repository::init_bare(&bare_path).unwrap();
        let (_dir, repo, root) = fixture();
        let url = reqwest::Url::from_file_path(&bare_path).unwrap();
        repo.remote("origin", url.as_str()).unwrap();
        // A locked ref makes the remote refuse the update after the upload.
        fs::create_dir_all(bare_path.join("refs/heads")).unwrap();
        fs::write(bare_path.join("refs/heads/main.lock"), "").unwrap();
        let err = push_blocking(&root_str(&root), "origin", None).unwrap_err();
        assert!(err.contains("rejected the push"), "{err}");
        assert!(bare.find_reference("refs/heads/main").is_err());
    }

    #[test]
    fn diff_takes_literal_names_untracked_files_and_cuts_inside_a_hunk() {
        let (_dir, repo, root) = fixture();
        // A folder name that reads as a glob character class.
        fs::create_dir(root.join("a[b]")).unwrap();
        fs::write(root.join("a[b]/c.txt"), "one\n").unwrap();
        stage_blocking(&root_str(&root), &["a[b]/c.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "glob name").unwrap();
        fs::write(root.join("a[b]/c.txt"), "two\n").unwrap();
        let diff = diff_blocking(&root_str(&root), "a[b]/c.txt").unwrap();
        assert!(diff.text.contains("+two"), "{}", diff.text);

        // An untracked file is all new lines.
        fs::write(root.join("fresh.txt"), "brand new\n").unwrap();
        let diff = diff_blocking(&root_str(&root), "fresh.txt").unwrap();
        assert!(diff.text.contains("+brand new"), "{}", diff.text);

        // Two dots inside a name are no path escape.
        fs::write(root.join("notes..txt"), "n\n").unwrap();
        stage_blocking(&root_str(&root), &["notes..txt".to_string()]).unwrap();
        assert!(has_index_change(
            &root,
            "notes..txt",
            git2::Status::INDEX_NEW
        ));
        drop(repo);

        // One hunk far past the cap stops near the cap, not at its end.
        let big = "a".repeat(40) + "\n";
        fs::write(root.join("tracked.txt"), big.repeat(20_000)).unwrap();
        let diff = diff_blocking(&root_str(&root), "tracked.txt").unwrap();
        assert!(diff.truncated);
        assert!(
            diff.text.len() < MAX_DIFF_BYTES + 1024,
            "{}",
            diff.text.len()
        );
    }

    #[test]
    fn a_repository_without_commits_takes_its_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let repo = Repository::init(&root).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        {
            let mut cfg = repo.config().unwrap();
            cfg.set_str("user.name", "Test").unwrap();
            cfg.set_str("core.autocrlf", "false").unwrap();
            cfg.set_str("user.email", "test@example.com").unwrap();
        }
        fs::write(root.join("first.txt"), "hello\n").unwrap();
        let files = vec!["first.txt".to_string()];
        stage_blocking(&root_str(&root), &files).unwrap();
        let diff = diff_blocking(&root_str(&root), "first.txt").unwrap();
        assert!(diff.text.contains("+hello"), "{}", diff.text);
        // Unstage without a HEAD: the file leaves the index and stays on disk.
        unstage_blocking(&root_str(&root), &files).unwrap();
        assert!(
            repo.index()
                .unwrap()
                .get_path(Path::new("first.txt"), 0)
                .is_none()
        );
        assert!(root.join("first.txt").is_file());
        stage_blocking(&root_str(&root), &files).unwrap();
        commit_blocking(&root_str(&root), "first").unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.parent_count(), 0);
        assert_eq!(head.message().unwrap(), "first");
    }

    /// A bare remote plus the fixture repo pushed to it, and a second clone
    /// with its own identity.
    fn remote_pair() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Repository,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let bare_path = dir.path().join("remote.git");
        let bare = Repository::init_bare(&bare_path).unwrap();
        bare.set_head("refs/heads/main").unwrap();
        let url = reqwest::Url::from_file_path(&bare_path)
            .unwrap()
            .to_string();
        let (fixture_dir, repo, root) = fixture();
        repo.remote("origin", &url).unwrap();
        // No branch.main.remote: the only remote is the push target.
        let (name, _) = push_target(&root_str(&root)).unwrap();
        assert_eq!(name, "origin");
        push_blocking(&root_str(&root), &name, None).unwrap();
        {
            let cfg = repo.config().unwrap().snapshot().unwrap();
            assert_eq!(cfg.get_str("branch.main.remote").unwrap(), "origin");
            assert_eq!(cfg.get_str("branch.main.merge").unwrap(), "refs/heads/main");
        }
        let clone_path = dir.path().join("clone");
        let clone = Repository::clone(&url, &clone_path).unwrap();
        let mut cfg = clone.config().unwrap();
        cfg.set_str("user.name", "Test").unwrap();
        cfg.set_str("core.autocrlf", "false").unwrap();
        cfg.set_str("user.email", "test@example.com").unwrap();
        (dir, fixture_dir, repo, root, clone_path, url)
    }

    #[test]
    fn pull_never_merges_another_branch_for_a_deleted_upstream() {
        let (dir, _fixture_dir, repo, root, clone_path, url) = remote_pair();
        // A feature branch, pushed and tracked.
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("feature", &head, false).unwrap();
        repo.set_head("refs/heads/feature").unwrap();
        push_blocking(&root_str(&root), "origin", None).unwrap();
        // The server deletes it (merged there), and main moves on.
        let bare = Repository::open(dir.path().join("remote.git")).unwrap();
        bare.find_reference("refs/heads/feature")
            .unwrap()
            .delete()
            .unwrap();
        fs::write(clone_path.join("tracked.txt"), "main moved\n").unwrap();
        stage_blocking(&root_str(&clone_path), &["tracked.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&clone_path), "main moves").unwrap();
        push_blocking(&root_str(&clone_path), "origin", None).unwrap();

        let before = repo.head().unwrap().target();
        let err = pull_blocking(&root_str(&root), "origin", "feature", &url, None)
            .err()
            .unwrap();
        assert!(err.contains("no longer exists"), "{err}");
        assert_eq!(repo.head().unwrap().target(), before);
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "one\n"
        );
    }

    #[test]
    fn a_merging_pull_refuses_staged_changes_before_it_starts() {
        let (_dir, _fixture_dir, repo, root, clone_path, url) = remote_pair();
        // Both sides commit, on different files: a real merge without conflict.
        fs::write(clone_path.join("theirs.txt"), "t\n").unwrap();
        stage_blocking(&root_str(&clone_path), &["theirs.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&clone_path), "theirs").unwrap();
        push_blocking(&root_str(&clone_path), "origin", None).unwrap();
        fs::write(root.join("ours.txt"), "o\n").unwrap();
        stage_blocking(&root_str(&root), &["ours.txt".to_string()]).unwrap();
        commit_blocking(&root_str(&root), "ours").unwrap();

        // A staged file the merge does not touch.
        let staged = vec!["staged.txt".to_string()];
        fs::write(root.join("staged.txt"), "s\n").unwrap();
        stage_blocking(&root_str(&root), &staged).unwrap();
        let err = pull_blocking(&root_str(&root), "origin", "main", &url, None)
            .err()
            .unwrap();
        assert!(err.contains("staged changes"), "{err}");
        assert_eq!(repo.state(), RepositoryState::Clean);
        assert!(!root.join("theirs.txt").exists());

        unstage_blocking(&root_str(&root), &staged).unwrap();
        let res = pull_blocking(&root_str(&root), "origin", "main", &url, None).unwrap();
        assert_eq!(res.outcome, "merged");
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        assert_eq!(head.parent_count(), 2);
        // The merge commit holds both sides and nothing else.
        let tree = head.tree().unwrap();
        assert!(tree.get_name("theirs.txt").is_some());
        assert!(tree.get_name("ours.txt").is_some());
        assert!(tree.get_name("staged.txt").is_none());
    }

    #[test]
    fn escaping_and_absolute_paths_are_refused() {
        let (_dir, _repo, root) = fixture();
        assert!(rel_path("a/../../evil").is_err());
        assert!(rel_path("notes..txt").is_ok());
        assert!(stage_blocking(&root_str(&root), &["../evil".to_string()]).is_err());
        assert!(unstage_blocking(&root_str(&root), &["/etc/passwd".to_string()]).is_err());
        assert!(diff_blocking(&root_str(&root), "../elsewhere").is_err());
        assert!(rel_path("").is_err());
    }
}
