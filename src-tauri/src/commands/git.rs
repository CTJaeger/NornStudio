//! Phase 2a — Local git core: repository detection and status for the
//! explorer pane. READ-ONLY: commit/push/pull land with 2c. Ahead/behind is
//! computed against the LOCAL upstream ref only — nothing here touches the
//! network, so a status refresh can never leak or stall on a remote.
//!
//! Posture mirrors `commands/fs.rs`: every frontend-supplied path goes
//! through the shared `validate_path`, all blocking work runs on
//! `spawn_blocking`, and the status list is capped with a `truncated` flag
//! (listDir precedent) so a monorepo can never force a huge allocation.

use std::collections::HashMap;
use std::path::{Component, Path};

use git2::{Branch, Repository, StatusOptions};

use crate::commands::fs::validate_path;

/// Status-entry cap per repo: the explorer renders a windowed tree, but the
/// status map is built whole — a pathological repo must not grow it without
/// bound. Beyond the cap the rest is dropped and `truncated` says so.
const MAX_STATUS_ENTRIES: usize = 2000;

/// One changed path, relative to the repo workdir. `status` is one of
/// modified | added | deleted | renamed | untracked | conflicted — the
/// frontend maps it to a glyph; unknown values must degrade to a neutral
/// marker, never break a row.
#[derive(serde::Serialize)]
pub struct GitStatusEntry {
    pub path: String,
    pub status: &'static str,
    /// True when the INDEX differs from HEAD for this path (staged for the
    /// next commit), independently of the worktree state in `status`. The
    /// source-control pane splits stage/unstage on this flag.
    pub staged: bool,
    /// True when the WORKTREE differs from the index for this path (also
    /// untracked and conflicted files). A file staged and then edited again
    /// carries both flags: the commit takes the staged state, the newer
    /// edit is still to stage.
    pub unstaged: bool,
}

/// Worst status inside a directory (computed here, one walk, so the tree
/// stays O(visible rows) — no frontend recursion per refresh).
#[derive(serde::Serialize)]
pub struct GitDirRollup {
    /// Repo-relative directory path ("" = the repo root).
    pub dir: String,
    pub status: &'static str,
}

#[derive(serde::Serialize)]
pub struct GitStatus {
    /// False for non-repo folders: the explorer then shows nothing
    /// git-related (zero regression for non-git workspaces).
    pub is_repo: bool,
    /// Local branch name; null on a detached HEAD.
    pub branch: Option<String>,
    /// Short HEAD sha — shown even when detached.
    pub head_short: Option<String>,
    /// False when the branch has no upstream: ahead/behind stay 0 and the
    /// UI must not imply a sync state that was never measured.
    pub has_upstream: bool,
    /// Commits the local branch has that the upstream ref does not —
    /// measured against the LOCAL upstream ref, no fetch involved.
    pub ahead: u32,
    /// Commits the upstream ref has that the local branch does not.
    pub behind: u32,
    /// The repo has submodules: reported so the UI can say "not supported
    /// yet" instead of misreporting their state (planner risk #2 — never
    /// silent, never partial).
    pub submodules: bool,
    /// A merge is open (a pull that ended in conflicts): it is finished by a
    /// commit or taken back.
    pub merging: bool,
    /// Absolute repo workdir: entry/rollup paths are RELATIVE to this, and
    /// the workspace may be a subfolder of the repo — the frontend maps its
    /// absolute tree paths through this prefix.
    pub repo_root: Option<String>,
    pub entries: Vec<GitStatusEntry>,
    pub dir_rollup: Vec<GitDirRollup>,
    pub truncated: bool,
}

fn not_a_repo() -> GitStatus {
    GitStatus {
        is_repo: false,
        branch: None,
        head_short: None,
        has_upstream: false,
        ahead: 0,
        behind: 0,
        submodules: false,
        merging: false,
        repo_root: None,
        entries: Vec::new(),
        dir_rollup: Vec::new(),
        truncated: false,
    }
}

/// git2 status flags → the UI vocabulary. Order matters: a conflicted entry
/// can carry several other flags too; conflict wins, then the worktree-side
/// states, then the index-side ones.
fn map_status(s: git2::Status) -> &'static str {
    if s.contains(git2::Status::CONFLICTED) {
        "conflicted"
    } else if s.contains(git2::Status::WT_NEW) {
        "untracked"
    } else if s.contains(git2::Status::WT_DELETED) {
        "deleted"
    } else if s.contains(git2::Status::INDEX_NEW) {
        "added"
    } else if s.contains(git2::Status::INDEX_DELETED) {
        "deleted"
    } else if s.contains(git2::Status::WT_RENAMED) || s.contains(git2::Status::INDEX_RENAMED) {
        "renamed"
    } else {
        "modified"
    }
}

/// Severity order for the dir rollup: the worst status inside a directory
/// wins, so a conflict anywhere in a subtree marks every ancestor.
fn severity(status: &str) -> u8 {
    match status {
        "conflicted" => 5,
        "deleted" => 4,
        "modified" => 3,
        "added" => 2,
        "renamed" => 1,
        _ => 0, // untracked and anything unknown
    }
}

/// `pub(crate)`: the Phase 3c review workflows assemble their material on
/// a blocking thread and cannot await the async command.
pub(crate) fn git_status_blocking(raw: &str) -> Result<GitStatus, String> {
    let path = validate_path(raw)?;
    // discover() walks up from the path: a workspace that IS a subfolder of
    // a repo reports that repo, which is what the explorer header wants.
    let repo = match Repository::discover(&path) {
        Ok(repo) => repo,
        // A non-repo (or unreadable .git) is a normal state here, not an
        // error: the explorer shows nothing git-related.
        Err(_) => return Ok(not_a_repo()),
    };
    let workdir = repo
        .workdir()
        .ok_or_else(|| "a bare repository has no working tree to show".to_string())?;

    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        // Per-file markers need the files INSIDE an untracked directory,
        // not one entry per directory.
        .recurse_untracked_dirs(true)
        .include_ignored(false);

    let mut entries: Vec<GitStatusEntry> = Vec::new();
    let mut truncated = false;
    let statuses = repo
        .statuses(Some(&mut opts))
        .map_err(|e| format!("git status failed: {e}"))?;
    for status in &statuses {
        // path() is a Result in git2 0.21; an unreadable path is skipped
        // rather than failing the whole status.
        let Some(rel) = status.path().ok() else {
            continue;
        };
        if entries.len() == MAX_STATUS_ENTRIES {
            truncated = true;
            break;
        }
        // Defensive: git only emits workdir-relative paths, but a path that
        // escapes the workdir must never reach the frontend tree.
        // Per component: a name that merely contains two dots
        // (`notes..txt`) is an ordinary file and must stay visible.
        if Path::new(rel).is_absolute()
            || Path::new(rel)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            continue;
        }
        let s = status.status();
        // Index-side changes vs HEAD, independent of the worktree-side worst
        // status in `status` above.
        let staged = s.contains(git2::Status::INDEX_NEW)
            || s.contains(git2::Status::INDEX_DELETED)
            || s.contains(git2::Status::INDEX_RENAMED)
            || s.contains(git2::Status::INDEX_TYPECHANGE)
            || s.contains(git2::Status::INDEX_MODIFIED);
        let unstaged = s.contains(git2::Status::WT_NEW)
            || s.contains(git2::Status::WT_MODIFIED)
            || s.contains(git2::Status::WT_DELETED)
            || s.contains(git2::Status::WT_TYPECHANGE)
            || s.contains(git2::Status::WT_RENAMED)
            || s.contains(git2::Status::CONFLICTED);
        entries.push(GitStatusEntry {
            path: rel.to_string(),
            status: map_status(s),
            staged,
            unstaged,
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    // Dir rollup: every ancestor directory of every entry gets the worst
    // status found inside it (one map pass, no recursion per refresh).
    let mut rollup_rank: HashMap<String, u8> = HashMap::new();
    let mut rollup_status: HashMap<String, &'static str> = HashMap::new();
    for entry in &entries {
        let rank = severity(entry.status);
        let mut dir = entry
            .path
            .rsplit_once('/')
            .map(|(parent, _)| parent.to_string());
        let mut depth = 0usize;
        loop {
            let current = dir.take().unwrap_or_default();
            let better = rollup_rank
                .get(&current)
                .map(|old| rank > *old)
                .unwrap_or(true);
            if better {
                rollup_rank.insert(current.clone(), rank);
                rollup_status.insert(current.clone(), entry.status);
            }
            depth += 1;
            if current.is_empty() || depth > 64 {
                break;
            }
            dir = current
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string());
        }
    }
    let mut dir_rollup: Vec<GitDirRollup> = rollup_status
        .into_iter()
        .map(|(dir, status)| GitDirRollup { dir, status })
        .collect();
    dir_rollup.sort_by(|a, b| a.dir.cmp(&b.dir));

    // HEAD state: branch name + ahead/behind against the LOCAL upstream.
    let (branch, head_short, has_upstream, ahead, behind) = match repo.head() {
        Ok(head) => {
            // The short sha comes from the peeled commit: on a branch,
            // shorthand() would give the branch name, not a sha.
            let short = head
                .peel_to_commit()
                .ok()
                .map(|c| c.id().to_string().chars().take(7).collect::<String>());
            let mut branch_name = None;
            let mut has_upstream = false;
            let mut ahead = 0u32;
            let mut behind = 0u32;
            if head.is_branch() {
                let b = Branch::wrap(head);
                branch_name = b.name().ok().flatten().map(|s| s.to_string());
                if let Ok(upstream) = b.upstream() {
                    has_upstream = true;
                    if let (Some(local), Some(up_oid)) = (b.get().target(), upstream.get().target())
                        && let Ok((a, d)) = repo.graph_ahead_behind(local, up_oid)
                    {
                        ahead = a as u32;
                        behind = d as u32;
                    }
                }
            }
            (branch_name, short, has_upstream, ahead, behind)
        }
        // Born-but-never-committed repo (or unreadable HEAD): no commit and
        // no counts. The branch the first commit will create is still named
        // by the symbolic HEAD, so the header can show it.
        Err(_) => (unborn_branch(&repo), None, false, 0u32, 0u32),
    };

    let submodules = repo
        .submodules()
        .map(|list| !list.is_empty())
        .unwrap_or(false);

    Ok(GitStatus {
        is_repo: true,
        branch,
        head_short,
        has_upstream,
        ahead,
        behind,
        submodules,
        merging: repo.state() == git2::RepositoryState::Merge,
        // git2's workdir() carries a trailing slash; the frontend matches
        // tree paths against `repo_root + "/"`, so hand out a clean root.
        repo_root: Some({
            let mut root = workdir.to_string_lossy().into_owned();
            while root.len() > 1 && root.ends_with('/') {
                root.pop();
            }
            root
        }),
        entries,
        dir_rollup,
        truncated,
    })
}

/// The branch an unborn HEAD points at (`refs/heads/main` → `main`).
fn unborn_branch(repo: &Repository) -> Option<String> {
    let head = repo.find_reference("HEAD").ok()?;
    let target = head.symbolic_target().ok().flatten()?;
    target.strip_prefix("refs/heads/").map(str::to_string)
}

#[tauri::command]
pub async fn git_status(path: String) -> Result<GitStatus, String> {
    tokio::task::spawn_blocking(move || git_status_blocking(&path))
        .await
        .map_err(|e| format!("git status task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::Signature;
    use std::fs;
    use std::path::PathBuf;

    /// Fixture repo on a deterministic branch ("main") with two committed
    /// files, ready for status scenarios.
    fn fixture_repo() -> (tempfile::TempDir, Repository, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let repo = Repository::init(root.clone()).unwrap();
        // git2's default HEAD branch varies with the libgit2 build; pin it.
        repo.set_head("refs/heads/main").unwrap();
        fs::write(root.join("tracked.txt"), "one\n").unwrap();
        fs::write(root.join("doomed.txt"), "bye\n").unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.add_path(Path::new("doomed.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(&repo).unwrap()).unwrap();
        repo.commit(Some("refs/heads/main"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        // The tree and index borrow the repo; drop them before it moves out.
        drop(tree);
        drop(index);
        // No reset needed: the commit advances main (HEAD already points
        // there) and the worktree matches the index it was committed from.
        (dir, repo, root)
    }

    fn status_of(root: &Path) -> GitStatus {
        git_status_blocking(&root.to_string_lossy()).unwrap()
    }

    #[test]
    fn non_repo_reports_is_repo_false() {
        let dir = tempfile::tempdir().unwrap();
        let status = git_status_blocking(&dir.path().to_string_lossy()).unwrap();
        assert!(!status.is_repo);
        assert!(status.entries.is_empty());
    }

    #[test]
    fn clean_repo_has_no_entries() {
        let (_dir, _repo, root) = fixture_repo();
        let status = status_of(&root);
        assert!(status.is_repo);
        assert_eq!(status.branch.as_deref(), Some("main"));
        // git spells the folder its own way on Windows.
        assert_eq!(
            Path::new(&status.repo_root.unwrap())
                .canonicalize()
                .unwrap(),
            root.canonicalize().unwrap()
        );
        assert!(status.entries.is_empty());
        assert!(!status.truncated);
    }

    #[test]
    fn detects_modified_deleted_untracked_and_added() {
        let (_dir, _repo, root) = fixture_repo();
        // tracked file modified (stays on disk)
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        // tracked file deleted
        fs::remove_file(root.join("doomed.txt")).unwrap();
        // untracked file inside a NEW directory (recurse_untracked_dirs)
        fs::create_dir(root.join("fresh")).unwrap();
        fs::write(root.join("fresh/new.txt"), "x\n").unwrap();
        // new file staged
        fs::write(root.join("staged.txt"), "s\n").unwrap();
        let repo = Repository::open(&root).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("staged.txt")).unwrap();
        index.write().unwrap();

        let status = status_of(&root);
        let by_path: HashMap<&str, &str> = status
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.status))
            .collect();
        assert_eq!(by_path.get("tracked.txt"), Some(&"modified"));
        assert_eq!(by_path.get("doomed.txt"), Some(&"deleted"));
        assert_eq!(by_path.get("fresh/new.txt"), Some(&"untracked"));
        assert_eq!(by_path.get("staged.txt"), Some(&"added"));
    }

    #[test]
    fn dir_rollup_marks_ancestors_with_worst_status() {
        let (_dir, _repo, root) = fixture_repo();
        fs::create_dir_all(root.join("src/deep")).unwrap();
        fs::write(root.join("src/deep/file.txt"), "new\n").unwrap();
        let status = status_of(&root);
        let dirs: HashMap<&str, &str> = status
            .dir_rollup
            .iter()
            .map(|r| (r.dir.as_str(), r.status))
            .collect();
        // The untracked file marks its directory and every ancestor.
        assert_eq!(dirs.get("src/deep"), Some(&"untracked"));
        assert_eq!(dirs.get("src"), Some(&"untracked"));
    }

    #[test]
    fn ahead_behind_against_local_upstream() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("remote.git");
        Repository::init_bare(&bare).unwrap();
        let (_fixture, repo, root) = fixture_repo();

        // Push main to the bare remote, track it, fetch the ref back.
        let url = url::Url::from_file_path(&bare).unwrap().to_string();
        let mut remote = repo.remote("origin", &url).unwrap();
        remote.connect(git2::Direction::Push).unwrap();
        remote
            .push(&["refs/heads/main:refs/heads/main"], None)
            .unwrap();
        let mut cfg = repo.config().unwrap();
        cfg.set_str("branch.main.remote", "origin").unwrap();
        cfg.set_str("branch.main.merge", "refs/heads/main").unwrap();
        drop(cfg);
        let mut origin = repo.find_remote("origin").unwrap();
        origin
            .fetch(&["refs/heads/main:refs/remotes/origin/main"], None, None)
            .unwrap();

        let status = status_of(&root);
        assert!(status.has_upstream);
        assert_eq!((status.ahead, status.behind), (0, 0));

        // One local commit ahead of the upstream ref.
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(&repo).unwrap()).unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let parent = repo.head().unwrap().peel_to_commit().unwrap();
        repo.commit(
            Some("refs/heads/main"),
            &sig,
            &sig,
            "second",
            &tree,
            &[&parent],
        )
        .unwrap();

        let status = status_of(&root);
        assert_eq!(status.ahead, 1);
        assert_eq!(status.behind, 0);
    }

    #[test]
    fn a_file_staged_and_edited_again_is_both_staged_and_unstaged() {
        let (_dir, repo, root) = fixture_repo();
        fs::write(root.join("tracked.txt"), "two\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("tracked.txt")).unwrap();
        index.write().unwrap();
        let entry = |root: &Path| {
            let status = status_of(root);
            let e = status
                .entries
                .iter()
                .find(|e| e.path == "tracked.txt")
                .unwrap();
            (e.staged, e.unstaged)
        };
        assert_eq!(entry(&root), (true, false));
        fs::write(root.join("tracked.txt"), "three\n").unwrap();
        assert_eq!(entry(&root), (true, true));
        // Untracked and names with two dots: visible, to stage.
        fs::write(root.join("notes..txt"), "n\n").unwrap();
        let status = status_of(&root);
        let dotted = status
            .entries
            .iter()
            .find(|e| e.path == "notes..txt")
            .unwrap();
        assert_eq!((dotted.staged, dotted.unstaged), (false, true));
    }

    #[test]
    fn a_repository_without_commits_names_its_branch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        let status = status_of(dir.path());
        assert!(status.is_repo);
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.head_short, None);
    }

    #[test]
    fn plain_repo_has_no_submodules() {
        let (_dir, _repo, root) = fixture_repo();
        assert!(!status_of(&root).submodules);
    }

    #[test]
    fn detached_head_has_no_branch() {
        let (_dir, repo, root) = fixture_repo();
        let head = repo
            .revparse_single("HEAD")
            .unwrap()
            .peel_to_commit()
            .unwrap();
        repo.set_head_detached(head.id()).unwrap();
        let status = status_of(&root);
        assert!(status.is_repo);
        assert_eq!(status.branch, None);
        assert!(status.head_short.is_some());
    }

    #[test]
    fn relative_and_missing_paths_are_refused() {
        assert!(git_status_blocking("relative/path").is_err());
        assert!(git_status_blocking("/nonexistent/definitely/not/here").is_err());
    }
}
