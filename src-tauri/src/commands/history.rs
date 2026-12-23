//! Phase 2d — commit history for the graphical repository page: `git_log`
//! (topological revwalk over all local branch heads, paged), the changed
//! files of one commit and the tag list. READ-ONLY and offline like
//! commands/git.rs: nothing here touches a remote, so a graph refresh can
//! never stall on the network.
//!
//! Posture mirrors the other git modules: every frontend-supplied path goes
//! through the shared `validate_path`, blocking work runs on `spawn_blocking`,
//! and the lists are capped with a `truncated`/`has_more` flag so a monorepo
//! can never force a huge allocation into one IPC call.

use std::collections::{HashMap, HashSet};

use git2::{BranchType, Delta, ObjectType, Repository, Sort};

use crate::commands::fs::validate_path;

/// One page of history. The graph renders a window of rows; the rest stays on
/// disk until the user scrolls (the frontend re-asks with a bigger `skip`).
const PAGE_SIZE: usize = 500;
/// Cap for the per-commit file list — same posture as the status list: a
/// pathological commit must not grow the IPC payload without bound.
const MAX_COMMIT_FILES: usize = 2000;

#[derive(serde::Serialize)]
pub struct GitCommitInfo {
    pub oid: String,
    /// First line of the commit message.
    pub summary: String,
    /// The message after the summary line (empty for one-liners).
    pub body: String,
    pub author: String,
    pub email: String,
    /// Unix seconds of the commit date.
    pub time: i64,
    /// Parent oids in order — the first parent is the line the commit
    /// continues, the rest are the merged-in side branches.
    pub parents: Vec<String>,
    /// Refs sitting exactly on this commit: the HEAD marker, local branch
    /// names, remote-tracking heads (`origin/main`) and tag names.
    pub refs: Vec<String>,
    /// True when a local remote-tracking ref (refs/remotes/*) reaches this
    /// commit, i.e. the commit is on the remote as of the last fetch/push.
    /// GitHub-side state (review comments) only exists for pushed commits.
    pub pushed: bool,
}

#[derive(serde::Serialize)]
pub struct GitLogPage {
    pub commits: Vec<GitCommitInfo>,
    /// True when more commits exist past this page.
    pub has_more: bool,
}

#[derive(serde::Serialize)]
pub struct GitCommitFile {
    pub path: String,
    /// Same vocabulary as the status entries: added | modified | deleted |
    /// renamed. Unknown deltas degrade to modified, never break a row.
    pub status: &'static str,
}

#[derive(serde::Serialize)]
pub struct GitCommitFiles {
    pub files: Vec<GitCommitFile>,
    pub truncated: bool,
}

#[derive(serde::Serialize)]
pub struct GitTagInfo {
    pub name: String,
    /// The commit the tag resolves to — annotated tags peeled to their target.
    pub oid: String,
}

fn open_repo(raw: &str) -> Result<Repository, String> {
    let path = validate_path(raw)?;
    Repository::discover(&path).map_err(|_| format!("`{raw}` is not inside a git repository"))
}

/// oid → the refs sitting on it. One pass per log call, shared by every row:
/// HEAD first, then local branches, then remote-tracking heads, then tags
/// peeled to their commit. A ref that does not resolve to a commit (a blob
/// tag, a broken ref) is skipped — the graph decorates history, not
/// arbitrary objects.
fn decorate_refs(repo: &Repository) -> HashMap<git2::Oid, Vec<String>> {
    let mut map: HashMap<git2::Oid, Vec<String>> = HashMap::new();
    if let Ok(head) = repo.head()
        && let Ok(commit) = head.peel_to_commit()
    {
        map.entry(commit.id()).or_default().push("HEAD".to_string());
    }
    if let Ok(branches) = repo.branches(Some(BranchType::Local)) {
        for entry in branches {
            let Ok((branch, _kind)) = entry else { continue };
            let Ok(Some(name)) = branch.name() else {
                continue;
            };
            if let Ok(commit) = branch.get().peel_to_commit() {
                map.entry(commit.id()).or_default().push(name.to_string());
            }
        }
    }
    // Remote-tracking heads decorate too: the Repositories page tells the
    // GitHub story as well as the local one (user ask 2026-12-13) — where
    // the remote actually stands, per commit. The old local-only posture
    // hid that; chips refresh after a fetch, which is the point. origin/HEAD
    // is a symref alias of the default branch and would duplicate its chip.
    if let Ok(remotes) = repo.references_glob("refs/remotes/*") {
        for entry in remotes {
            let Ok(reference) = entry else { continue };
            let Ok(full) = reference.name() else {
                continue;
            };
            if full.ends_with("/HEAD") {
                continue;
            }
            let Ok(commit) = reference.peel_to_commit() else {
                continue;
            };
            let short = full.trim_start_matches("refs/remotes/").to_string();
            map.entry(commit.id()).or_default().push(short);
        }
    }
    if let Ok(names) = repo.tag_names(None) {
        for item in &names {
            let Ok(Some(name)) = item else { continue };
            let Ok(reference) = repo.find_reference(&format!("refs/tags/{name}")) else {
                continue;
            };
            // peel() resolves annotated tags to their target commit; a tag on
            // a non-commit object fails here and is skipped.
            if let Ok(object) = reference.peel(ObjectType::Commit) {
                map.entry(object.id()).or_default().push(name.to_string());
            }
        }
    }
    map
}

/// Every commit a local remote-tracking ref reaches — the local knowledge of
/// "is this on the remote", without touching the network.
fn remote_reachable(repo: &Repository) -> HashSet<git2::Oid> {
    let mut set = HashSet::new();
    if let Ok(mut walk) = repo.revwalk()
        && walk.push_glob("refs/remotes/*").is_ok()
    {
        for oid in walk.flatten() {
            set.insert(oid);
        }
    }
    set
}

/// Where the remote-tracking refs stand: name and target, sorted. Two equal
/// states reach the same commits.
fn remote_ref_state(repo: &Repository) -> Vec<(String, git2::Oid)> {
    let mut state = Vec::new();
    if let Ok(remotes) = repo.references_glob("refs/remotes/*") {
        for reference in remotes.flatten() {
            let Ok(name) = reference.name().map(str::to_string) else {
                continue;
            };
            if let Some(target) = reference.resolve().ok().and_then(|r| r.target()) {
                state.push((name, target));
            }
        }
    }
    state.sort();
    state
}

/// [`remote_reachable`], kept for the repository last asked about while its
/// remote refs stand where they stood. The set is the same for every page
/// of one history, and walking everything the remotes reach again for each
/// page made every further page of a large repository slower.
fn remote_reachable_cached(repo: &Repository) -> std::sync::Arc<HashSet<git2::Oid>> {
    type Kept = (
        std::path::PathBuf,
        Vec<(String, git2::Oid)>,
        std::sync::Arc<HashSet<git2::Oid>>,
    );
    static LAST: std::sync::Mutex<Option<Kept>> = std::sync::Mutex::new(None);
    let git_dir = repo.path().to_path_buf();
    let state = remote_ref_state(repo);
    // A poisoned lock only means another walk panicked; the kept value is
    // checked against the refs before use either way.
    if let Some((dir, refs, set)) = &*LAST.lock().unwrap_or_else(|e| e.into_inner())
        && *dir == git_dir
        && *refs == state
    {
        return set.clone();
    }
    let set = std::sync::Arc::new(remote_reachable(repo));
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((git_dir, state, set.clone()));
    set
}

fn commit_info(
    commit: &git2::Commit<'_>,
    refs: Option<&Vec<String>>,
    pushed: bool,
) -> GitCommitInfo {
    // message_bytes + lossy decode: one invalid byte in a commit message must
    // not fail the whole page.
    let message = String::from_utf8_lossy(commit.message_bytes()).into_owned();
    let (summary, body) = match message.split_once('\n') {
        Some((head, rest)) => (head.trim_end().to_string(), rest.trim().to_string()),
        None => (message.trim().to_string(), String::new()),
    };
    let author = commit.author();
    GitCommitInfo {
        oid: commit.id().to_string(),
        summary,
        body,
        author: author.name().unwrap_or("").to_string(),
        email: author.email().unwrap_or("").to_string(),
        time: commit.time().seconds(),
        parents: commit.parent_ids().map(|p| p.to_string()).collect(),
        refs: refs.cloned().unwrap_or_default(),
        pushed,
    }
}

fn log_blocking(raw: &str, skip: usize) -> Result<GitLogPage, String> {
    let repo = open_repo(raw)?;

    let mut walk = repo
        .revwalk()
        .map_err(|e| format!("opening the revwalk failed: {e}"))?;
    // Topological order is what the lane layout needs (every parent renders
    // after its children); TIME keeps same-day commits in date order inside
    // that constraint, like `git log --topo-order --date-order`.
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
        .map_err(|e| format!("sorting the revwalk failed: {e}"))?;
    // All local branch heads, so side branches render as lanes; HEAD joins
    // when the checkout is detached (push_head on an unborn HEAD just fails,
    // which the empty walk below handles as "no commits yet").
    walk.push_glob("refs/heads/*")
        .map_err(|e| format!("pushing the branch heads failed: {e}"))?;
    let _ = walk.push_head();

    let refs = decorate_refs(&repo);
    let pushed = remote_reachable_cached(&repo);
    let mut commits = Vec::new();
    let mut seen = 0usize;
    let mut has_more = false;
    for oid in walk {
        let oid = oid.map_err(|e| format!("walking history failed: {e}"))?;
        if seen < skip {
            seen += 1;
            continue;
        }
        // Stop one commit past the page: the walk still yielding here is what
        // makes has_more exact instead of a guess from a full page.
        if commits.len() >= PAGE_SIZE {
            has_more = true;
            break;
        }
        let commit = repo
            .find_commit(oid)
            .map_err(|e| format!("reading a commit failed: {e}"))?;
        commits.push(commit_info(&commit, refs.get(&oid), pushed.contains(&oid)));
        seen += 1;
    }
    Ok(GitLogPage { commits, has_more })
}

#[tauri::command]
pub async fn git_log(path: String, skip: usize) -> Result<GitLogPage, String> {
    tokio::task::spawn_blocking(move || log_blocking(&path, skip))
        .await
        .map_err(|e| format!("log task failed: {e}"))?
}

fn map_delta(delta: Delta) -> &'static str {
    match delta {
        Delta::Added => "added",
        Delta::Deleted => "deleted",
        Delta::Renamed => "renamed",
        // MODIFIED and everything else the default options can emit read as
        // "modified" — the UI vocabulary has four words and unknown values
        // must degrade, never break a row.
        _ => "modified",
    }
}

fn commit_files_blocking(raw: &str, oid: &str) -> Result<GitCommitFiles, String> {
    let repo = open_repo(raw)?;
    let target =
        git2::Oid::from_str(oid).map_err(|_| format!("`{oid}` is not a valid commit id"))?;
    let commit = repo
        .find_commit(target)
        .map_err(|_| format!("commit `{oid}` was not found"))?;
    let tree = commit
        .tree()
        .map_err(|e| format!("reading the commit tree failed: {e}"))?;
    // First parent = the line the commit continues; a root commit diffs
    // against the empty tree so every file shows as added.
    let parent_tree = match commit.parent(0) {
        Ok(parent) => Some(
            parent
                .tree()
                .map_err(|e| format!("reading the parent tree failed: {e}"))?,
        ),
        Err(_) => None,
    };
    let mut diff = repo
        .diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), None)
        .map_err(|e| format!("diffing the commit failed: {e}"))?;
    // Rename detection is best effort: when it fails the moved file reads as
    // a delete plus an add, which the list shows honestly.
    let _ = diff.find_similar(None);

    let mut files = Vec::new();
    let mut truncated = false;
    for delta in diff.deltas() {
        if files.len() >= MAX_COMMIT_FILES {
            truncated = true;
            break;
        }
        let path = match delta.status() {
            Delta::Deleted => delta.old_file().path(),
            _ => delta.new_file().path(),
        };
        let Some(path) = path else { continue };
        files.push(GitCommitFile {
            path: path.to_string_lossy().replace('\\', "/"),
            status: map_delta(delta.status()),
        });
    }
    Ok(GitCommitFiles { files, truncated })
}

#[tauri::command]
pub async fn git_commit_files(path: String, oid: String) -> Result<GitCommitFiles, String> {
    tokio::task::spawn_blocking(move || commit_files_blocking(&path, &oid))
        .await
        .map_err(|e| format!("commit-files task failed: {e}"))?
}

fn tag_list_blocking(raw: &str) -> Result<Vec<GitTagInfo>, String> {
    let repo = open_repo(raw)?;
    let mut tags = Vec::new();
    if let Ok(names) = repo.tag_names(None) {
        for item in &names {
            let Ok(Some(name)) = item else { continue };
            let Ok(reference) = repo.find_reference(&format!("refs/tags/{name}")) else {
                continue;
            };
            if let Ok(object) = reference.peel(ObjectType::Commit) {
                tags.push(GitTagInfo {
                    name: name.to_string(),
                    oid: object.id().to_string(),
                });
            }
        }
    }
    // refdb order is insertion order; sort so the pane is stable across
    // fetches that add tags.
    tags.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(tags)
}

#[tauri::command]
pub async fn git_tag_list(path: String) -> Result<Vec<GitTagInfo>, String> {
    tokio::task::spawn_blocking(move || tag_list_blocking(&path))
        .await
        .map_err(|e| format!("tag-list task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use git2::{Repository, Signature};
    use std::fs;
    use std::path::Path;

    /// Fixture repo on "main" with one committed file and a local identity —
    /// the same shape as the scm.rs fixture.
    fn fixture() -> (tempfile::TempDir, Repository, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let repo = Repository::init(root.clone()).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        {
            let mut cfg = repo.config().unwrap();
            cfg.set_str("user.name", "Test").unwrap();
            cfg.set_str("user.email", "test@example.com").unwrap();
        }
        (dir, repo, root)
    }

    fn root_str(root: &Path) -> String {
        root.to_string_lossy().into_owned()
    }

    /// Commit the current workdir state onto `branch`, optionally on top of
    /// `parents`; returns the new commit's oid.
    fn commit_all(
        repo: &Repository,
        branch: &str,
        msg: &str,
        parents: &[&git2::Commit],
    ) -> git2::Oid {
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"], git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(repo).unwrap()).unwrap();
        let oid = repo
            .commit(
                Some(&format!("refs/heads/{branch}")),
                &sig,
                &sig,
                msg,
                &tree,
                parents,
            )
            .unwrap();
        drop(tree);
        drop(index);
        oid
    }

    fn write(root: &Path, name: &str, content: &str) {
        fs::write(root.join(name), content).unwrap();
    }

    /// The kept set follows the remote refs: after a ref moved (a fetch, a
    /// push) the next page sees the new commits as pushed.
    #[test]
    fn pushed_marks_follow_the_remote_refs() {
        let (_dir, repo, root) = fixture();
        write(&root, "a.txt", "1\n");
        let c1 = commit_all(&repo, "main", "initial", &[]);
        write(&root, "b.txt", "2\n");
        let c2 = commit_all(&repo, "main", "second", &[&repo.find_commit(c1).unwrap()]);
        assert!(remote_reachable_cached(&repo).is_empty());

        repo.reference("refs/remotes/origin/main", c1, true, "test")
            .unwrap();
        let first = remote_reachable_cached(&repo);
        assert!(first.contains(&c1) && !first.contains(&c2));
        assert_eq!(*remote_reachable_cached(&repo), *first);

        repo.reference("refs/remotes/origin/main", c2, true, "test")
            .unwrap();
        let moved = remote_reachable_cached(&repo);
        assert!(moved.contains(&c1) && moved.contains(&c2));
        let page = log_blocking(&root_str(&root), 0).unwrap();
        assert!(page.commits.iter().all(|c| c.pushed));
    }

    #[test]
    fn log_is_topological_with_refs_and_paging() {
        let (_dir, repo, root) = fixture();
        write(&root, "a.txt", "1\n");
        let c1 = commit_all(&repo, "main", "initial", &[]);
        write(&root, "b.txt", "2\n");
        let c2 = commit_all(
            &repo,
            "main",
            "second on main",
            &[&repo.find_commit(c1).unwrap()],
        );
        // Feature branch from c1, then a merge into main: the merge commit has
        // two parents and must render first.
        let c1c = repo.find_commit(c1).unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        write(&root, "f.txt", "feature\n");
        let c3 = commit_all(&repo, "feature", "feature work", &[&c1c]);
        let c2c = repo.find_commit(c2).unwrap();
        let c3c = repo.find_commit(c3).unwrap();
        fs::remove_file(root.join("f.txt")).unwrap();
        write(&root, "b.txt", "2\n");
        let merge = commit_all(&repo, "main", "merge feature", &[&c2c, &c3c]);

        let page = log_blocking(&root_str(&root), 0).unwrap();
        let oids: Vec<String> = page.commits.iter().map(|c| c.oid.clone()).collect();
        assert!(!page.has_more);
        assert_eq!(oids.len(), 4);
        // Topological: the merge (2 parents) comes first, the root last.
        assert_eq!(oids[0], merge.to_string());
        assert_eq!(*oids.last().unwrap(), c1.to_string());
        let merge_info = &page.commits[0];
        assert_eq!(merge_info.parents.len(), 2);
        // main and HEAD sit on the merge; the feature branch still points at
        // its own tip, so its decoration belongs to that row.
        assert!(merge_info.refs.contains(&"main".to_string()));
        assert!(merge_info.refs.contains(&"HEAD".to_string()));
        let feature_row = page
            .commits
            .iter()
            .find(|c| c.oid == c3.to_string())
            .unwrap();
        assert!(feature_row.refs.contains(&"feature".to_string()));
        assert_eq!(merge_info.summary, "merge feature");
        // The author identity comes from the commit, not the machine config.
        assert_eq!(merge_info.author, "Test");
        // Nothing is pushed while no remote-tracking ref exists…
        assert!(page.commits.iter().all(|c| !c.pushed));
        // …and a remote ref on the second commit marks exactly its ancestry
        // pushed: the merge (which continues past it) and the feature tip are
        // not. The remote name is still no decoration.
        repo.reference("refs/remotes/origin/main", c2, true, "")
            .unwrap();
        let with_remote = log_blocking(&root_str(&root), 0).unwrap();
        let row = |oid: git2::Oid| {
            with_remote
                .commits
                .iter()
                .find(|c| c.oid == oid.to_string())
                .unwrap()
        };
        assert!(row(c2).pushed);
        assert!(row(c1).pushed);
        assert!(!row(merge).pushed);
        assert!(!row(c3).pushed);
        assert!(!row(merge).refs.iter().any(|r| r.contains("origin")));

        // Paging: skipping the merge yields the rest; has_more stays false
        // because the walk ends inside the page.
        let rest = log_blocking(&root_str(&root), 1).unwrap();
        assert_eq!(rest.commits.len(), 3);
        assert!(!rest.has_more);
        // Skipping past the end yields an empty page, not an error.
        let beyond = log_blocking(&root_str(&root), 99).unwrap();
        assert!(beyond.commits.is_empty());
        assert!(!beyond.has_more);
    }

    #[test]
    fn log_pages_at_the_cap() {
        let (_dir, repo, root) = fixture();
        write(&root, "a.txt", "x\n");
        let mut prev: Option<git2::Commit> = None;
        let mut root_oid = String::new();
        for i in 0..(PAGE_SIZE + 2) {
            write(&root, "a.txt", &format!("v{i}\n"));
            let parents: Vec<&git2::Commit> = match &prev {
                Some(c) => vec![c],
                None => vec![],
            };
            let oid = commit_all(&repo, "main", &format!("commit {i}"), &parents);
            if i == 0 {
                root_oid = oid.to_string();
            }
            prev = Some(repo.find_commit(oid).unwrap());
        }
        let page = log_blocking(&root_str(&root), 0).unwrap();
        assert_eq!(page.commits.len(), PAGE_SIZE);
        assert!(page.has_more);
        // The second page holds the remainder; its last row is the root.
        let second = log_blocking(&root_str(&root), PAGE_SIZE).unwrap();
        assert_eq!(second.commits.len(), 2);
        assert!(!second.has_more);
        assert_eq!(second.commits.last().unwrap().parents.len(), 0);
        assert_eq!(root_oid, second.commits.last().unwrap().oid);
    }

    #[test]
    fn commit_files_reports_statuses_against_first_parent() {
        let (_dir, repo, root) = fixture();
        write(&root, "tracked.txt", "1\n");
        let c1 = commit_all(&repo, "main", "initial", &[]);

        // Root commit: everything reads as added.
        let files = commit_files_blocking(&root_str(&root), &c1.to_string()).unwrap();
        assert!(!files.truncated);
        assert_eq!(files.files.len(), 1);
        assert_eq!(files.files[0].path, "tracked.txt");
        assert_eq!(files.files[0].status, "added");

        // A commit that adds a file, so the next commit can delete it.
        write(&root, "extra.txt", "e\n");
        let c2 = commit_all(
            &repo,
            "main",
            "add extra",
            &[&repo.find_commit(c1).unwrap()],
        );
        // Modify + add + delete in one commit against c2.
        write(&root, "tracked.txt", "2\n");
        write(&root, "new.txt", "n\n");
        fs::remove_file(root.join("extra.txt")).unwrap();
        let c3 = commit_all(
            &repo,
            "main",
            "modify, add and delete",
            &[&repo.find_commit(c2).unwrap()],
        );
        let files = commit_files_blocking(&root_str(&root), &c3.to_string()).unwrap();
        let by_path: HashMap<&str, &str> = files
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status))
            .collect();
        assert_eq!(by_path.get("tracked.txt"), Some(&"modified"));
        assert_eq!(by_path.get("new.txt"), Some(&"added"));
        assert_eq!(by_path.get("extra.txt"), Some(&"deleted"));

        // Unknown oid and malformed ids are refused, not guessed.
        assert!(commit_files_blocking(&root_str(&root), "nope").is_err());
        assert!(commit_files_blocking(&root_str(&root), &"0".repeat(40)).is_err());
    }

    #[test]
    fn tag_list_peels_annotated_tags_to_commits() {
        let (_dir, repo, root) = fixture();
        write(&root, "a.txt", "1\n");
        let c1 = commit_all(&repo, "main", "initial", &[]);
        let sig = Signature::now("Test", "test@example.com").unwrap();

        let target = repo.find_object(c1, None).unwrap();
        // Lightweight tag: a direct reference at the commit.
        repo.tag_lightweight("v1-light", &target, false).unwrap();
        // Annotated tag: a tag object that peels to the same commit.
        repo.tag("v2-annotated", &target, &sig, "notes", false)
            .unwrap();

        let tags = tag_list_blocking(&root_str(&root)).unwrap();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].name, "v1-light");
        assert_eq!(tags[0].oid, c1.to_string());
        assert_eq!(tags[1].name, "v2-annotated");
        assert_eq!(tags[1].oid, c1.to_string());
    }
}
