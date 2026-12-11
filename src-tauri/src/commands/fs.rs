//! Filesystem IPC commands for the explorer and editor views.
//!
//! Security posture (global rule §5C): every path is validated before use —
//! must be absolute and canonicalisable; all reads/writes are size-capped so a
//! malicious or broken frontend cannot exhaust memory. This is a local desktop
//! IDE, so arbitrary user-chosen paths are the point; the caps protect against
//! resource exhaustion, not path confinement.
//!
//! Save path review notes (Phase 0 specialist review, 2026-12-05):
//! - temp files are unique (tempfile crate, same directory) so a crashed save
//!   can never truncate an unrelated file, and tmp == target is impossible;
//! - the original file's permission bits are copied onto the temp before the
//!   rename, so editing a 0600 file does not widen it to the umask default;
//! - reads are bounded with `Read::take`, closing the stat-then-read TOCTOU
//!   gap for files growing while we read. The write-side cap remains
//!   post-deserialization (Tauri materialises the String before the command
//!   runs); it bounds memory for the *next* operation, not this one.
//!
//! Phase 0 follow-ups landed here: listings carry a `cyclic` flag so a
//! symlink that resolves into its own ancestor cannot create an infinite
//! tree (S7); saves take an in-flight guard per path (S8) and an expected
//! mtime so an external edit is never silently overwritten (S9); the
//! blocking bodies run on `spawn_blocking` so a slow network filesystem
//! cannot tie up the IPC threads (P5).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Hard cap for a single file read/write (5 MiB). Larger files are rejected
/// instead of loaded, keeping webview memory bounded.
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Upper bound on directory entries returned in one listing, so opening a
/// pathological directory cannot flood the IPC bridge.
const MAX_DIR_ENTRIES: usize = 1_000;

/// Paths with a save currently in flight (S8): a second save for the same
/// path while one runs is rejected instead of interleaving. A Vec (const-
/// empty in statics) is enough — the set holds one path per in-flight save.
static IN_FLIGHT_WRITES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Releases the reserved paths from the in-flight set on every exit path
/// (including a `?`-early return), the only reliable release point. Rename
/// reserves source and target together, so the set holds several paths.
pub(crate) struct InFlightGuard<'a> {
    set: MutexGuard<'a, Vec<PathBuf>>,
    paths: Vec<PathBuf>,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        for path in &self.paths {
            if let Some(pos) = self.set.iter().position(|p| p == path) {
                self.set.remove(pos);
            }
        }
    }
}

/// Reserves paths for one operation; a path already in flight (a save or
/// another op) is refused instead of interleaved.
pub(crate) fn reserve_in_flight(paths: Vec<PathBuf>) -> Result<InFlightGuard<'static>, String> {
    let mut set = IN_FLIGHT_WRITES
        .lock()
        .map_err(|_| "save guard lock poisoned".to_string())?;
    for path in &paths {
        if set.contains(path) {
            return Err(format!(
                "an operation on {} is already in flight",
                path.display()
            ));
        }
    }
    for path in &paths {
        set.push(path.clone());
    }
    Ok(InFlightGuard { set, paths })
}

/// One entry of a directory listing.
#[derive(serde::Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// True when the entry is a symlink; `is_dir` follows the link target.
    pub is_symlink: bool,
    /// True when a symlink resolves into its own ancestor (or itself):
    /// expanding it would grow an infinite tree (reparse points make this
    /// real on Windows). The explorer refuses to expand these.
    pub cyclic: bool,
}

/// Resolve and validate a frontend-supplied path.
///
/// Errors (as `String`, shown in the UI) cover: not absolute, not valid
/// UTF-8, or not resolvable on disk. Shared with the git commands (2a) so
/// every frontend-supplied path goes through one validator.
pub(crate) fn validate_path(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    // canonicalize resolves symlinks and `..`, giving a consistent identity
    // for the entry and catching nonexistent paths early.
    path.canonicalize()
        .map_err(|e| format!("cannot resolve path {raw}: {e}"))
}

/// A path the way the user writes it: Windows answers `canonicalize` with
/// `\\?\D:\x`, a spelling in which `/` no longer separates folders.
fn plain_path(path: &Path) -> String {
    let full = path.to_string_lossy();
    // Beyond the classic length limit only the long spelling works.
    if !cfg!(windows) || full.len() >= 260 {
        return full.into_owned();
    }
    match full.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        None => full.into_owned(),
    }
}

/// Lists one directory level (lazy tree: the frontend expands on demand).
///
/// Entries are sorted dirs-first, then alphabetically. The listing is capped
/// at [`MAX_DIR_ENTRIES`]; the response carries a `truncated` flag when the
/// directory holds more.
#[derive(serde::Serialize)]
pub struct DirListing {
    pub entries: Vec<DirEntry>,
    pub truncated: bool,
}

fn list_dir_blocking(path: String) -> Result<DirListing, String> {
    let dir = validate_path(&path)?;
    let rd =
        fs::read_dir(&dir).map_err(|e| format!("cannot read directory {}: {e}", dir.display()))?;

    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in rd {
        // One unreadable entry must not hide the rest.
        let Ok(entry) = entry else { continue };
        if entries.len() == MAX_DIR_ENTRIES {
            truncated = true;
            break;
        }
        let entry_path = entry.path();
        // metadata() follows symlinks: a link to a directory must report
        // is_dir so the explorer can expand it.
        // A link whose target is gone is listed as what it is.
        let Ok(meta) = fs::metadata(&entry_path).or_else(|_| entry_path.symlink_metadata()) else {
            continue;
        };
        let is_symlink = entry
            .path()
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        // A symlink whose target is this directory or one of its ancestors
        // closes a cycle the moment the tree expands into it (S7).
        let cyclic = is_symlink
            && meta.is_dir()
            && entry_path
                .canonicalize()
                .is_ok_and(|target| target == dir || dir.starts_with(&target));
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push(DirEntry {
            name,
            path: plain_path(&entry_path),
            is_dir: meta.is_dir(),
            is_symlink,
            cyclic,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(DirListing { entries, truncated })
}

#[tauri::command]
pub async fn list_dir(path: String) -> Result<DirListing, String> {
    tokio::task::spawn_blocking(move || list_dir_blocking(path))
        .await
        .map_err(|e| format!("directory listing task failed: {e}"))?
}

/// A text file as the editor needs it: content plus the mtime the save
/// conflict check (S9) compares against.
#[derive(serde::Serialize)]
pub struct FileRead {
    pub content: String,
    /// Unix time in milliseconds, as the filesystem reported it.
    pub mtime_ms: u64,
}

fn mtime_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_text_file_blocking(path: String) -> Result<FileRead, String> {
    let file = validate_path(&path)?;
    let meta = fs::metadata(&file).map_err(|e| format!("cannot stat {}: {e}", file.display()))?;
    if !meta.is_file() {
        return Err(format!("not a file: {}", file.display()));
    }
    let mut handle =
        fs::File::open(&file).map_err(|e| format!("cannot open {}: {e}", file.display()))?;
    let mut buf: Vec<u8> = Vec::new();
    handle
        .by_ref()
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    if buf.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "file too large (> {MAX_FILE_BYTES} byte limit): {}",
            file.display()
        ));
    }
    let content = String::from_utf8(buf)
        .map_err(|_| format!("not valid UTF-8 (binary?): {}", file.display()))?;
    Ok(FileRead {
        content,
        mtime_ms: mtime_ms(&meta),
    })
}

/// Reads a text file, capped at [`MAX_FILE_BYTES`].
///
/// Fails on: invalid path, non-file target, oversized file, or invalid UTF-8
/// (binary files are not offered to the editor in v0). The read itself is
/// bounded with `take`, so a file growing during the read cannot exceed the
/// cap.
#[tauri::command]
pub async fn read_text_file(path: String) -> Result<FileRead, String> {
    tokio::task::spawn_blocking(move || read_text_file_blocking(path))
        .await
        .map_err(|e| format!("read task failed: {e}"))?
}

/// Upper bound for binary (image) reads — larger than the text cap because
/// cameras/renderers produce big PNGs, still bounded for webview memory.
const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024;

fn read_image_file_blocking(path: String) -> Result<tauri::ipc::Response, String> {
    let file = validate_path(&path)?;
    let meta = fs::metadata(&file).map_err(|e| format!("cannot stat {}: {e}", file.display()))?;
    if !meta.is_file() {
        return Err(format!("not a file: {}", file.display()));
    }
    if meta.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "image too large ({} bytes > {MAX_IMAGE_BYTES} byte limit)",
            meta.len()
        ));
    }
    let mut handle =
        fs::File::open(&file).map_err(|e| format!("cannot open {}: {e}", file.display()))?;
    let mut buf: Vec<u8> = Vec::new();
    handle
        .by_ref()
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    if buf.len() as u64 > MAX_IMAGE_BYTES {
        return Err(format!(
            "image too large (> {MAX_IMAGE_BYTES} byte limit): {}",
            file.display()
        ));
    }
    Ok(tauri::ipc::Response::new(buf))
}

/// Reads an image/binary file as raw bytes (returned via `ipc::Response`,
/// which crosses the bridge as an ArrayBuffer instead of a giant JSON array).
///
/// Fails on: invalid path, non-file target, or files above [`MAX_IMAGE_BYTES`].
#[tauri::command]
pub async fn read_image_file(path: String) -> Result<tauri::ipc::Response, String> {
    tokio::task::spawn_blocking(move || read_image_file_blocking(path))
        .await
        .map_err(|e| format!("image read task failed: {e}"))?
}

/// Atomic text write for the editor save.
///
/// Collision-safe: a uniquely-named temp file in the same directory
/// (O_EXCL semantics via `tempfile`) receives the content, inherits the
/// original file's permission bits when one exists, and is then renamed over
/// the target — so a crash mid-write cannot truncate the original, and
/// saving `foo.aitmp`-named files cannot collide.
/// The caller owns path validation and any size cap.
fn write_file_atomic(file: &Path, content: &str) -> Result<(), String> {
    let dir = file
        .parent()
        .ok_or_else(|| format!("path has no parent directory: {}", file.display()))?;

    // Preserve the original mode (e.g. 0600 credential files) across the save.
    let original_mode = fs::metadata(file).ok().map(|m| m.permissions());

    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file in {}: {e}", dir.display()))?;
    use std::io::Write;
    tmp.write_all(content.as_bytes())
        .and_then(|_| tmp.flush())
        .map_err(|e| format!("cannot write temp file: {e}"))?;
    if let Some(perms) = original_mode {
        let _ = fs::set_permissions(tmp.path(), perms);
    }
    tmp.persist(file)
        .map_err(|e| format!("cannot replace {}: {}", file.display(), e.error))?;
    Ok(())
}

fn write_text_file_blocking(
    path: String,
    content: String,
    expected_mtime_ms: Option<u64>,
) -> Result<u64, String> {
    let file = validate_path(&path)?;
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "content too large ({} bytes > {MAX_FILE_BYTES} byte limit)",
            content.len()
        ));
    }
    // S8: one save per path at a time; a rapid second Ctrl+S must not
    // interleave with the first temp-write/rename sequence. The same set
    // also blocks explorer ops (2.5) from racing a save on one path.
    let _guard = reserve_in_flight(vec![file.clone()])?;
    // S9: the editor hands over the mtime it read the file with; if the disk
    // moved in between (external tool, another window), refuse instead of
    // silently clobbering (last-writer-wins was the old behaviour).
    if let Some(expected) = expected_mtime_ms {
        let current =
            fs::metadata(&file).map_err(|e| format!("cannot stat {}: {e}", file.display()))?;
        if mtime_ms(&current) != expected {
            return Err(format!(
                "{} changed on disk since it was opened — reload before saving",
                file.display()
            ));
        }
    }
    write_file_atomic(&file, &content)?;
    let after = fs::metadata(&file).map_err(|e| format!("cannot stat {}: {e}", file.display()))?;
    Ok(mtime_ms(&after))
}

/// Writes UTF-8 text back to a file (editor save).
///
/// Atomic and collision-safe via [`write_file_atomic`]; same size cap as
/// reading ([`MAX_FILE_BYTES`]). `expected_mtime_ms` is the mtime the
/// frontend read the file with (S9); the return value is the new mtime so
/// the next save compares against it.
#[tauri::command]
pub async fn write_text_file(
    path: String,
    content: String,
    expected_mtime_ms: Option<u64>,
) -> Result<u64, String> {
    tokio::task::spawn_blocking(move || write_text_file_blocking(path, content, expected_mtime_ms))
        .await
        .map_err(|e| format!("save task failed: {e}"))?
}

/// Validates a path for operations that CREATE an entry: absolute, parent
/// exists and canonicalises, and the entry itself does not exist yet (a
/// dangling symlink counts as existing — create_new must not clobber it).
/// Returns the child joined onto the canonical parent, so the in-flight set
/// and the filesystem agree on one identity.
fn validate_new_path(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("path has no file name: {raw}"))?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent directory: {raw}"))?;
    let parent = parent
        .canonicalize()
        .map_err(|e| format!("cannot resolve parent {}: {e}", parent.display()))?;
    let child = parent.join(name);
    if child.symlink_metadata().is_ok() {
        return Err(format!("already exists: {}", child.display()));
    }
    Ok(child)
}

/// Validates an absolute path that must exist WITHOUT following symlinks:
/// rename sources and delete targets are the link itself, never its target.
/// (validate_path canonicalises, which would rename/delete the target.)
fn validate_existing_raw(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    if path.symlink_metadata().is_err() {
        return Err(format!("cannot resolve path {raw}: no such file"));
    }
    // The parent is resolved like a new path's, so both spell one folder the
    // same way.
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => parent
            .canonicalize()
            .map(|p| p.join(name))
            .map_err(|e| format!("cannot resolve parent {}: {e}", parent.display())),
        _ => Ok(path.to_path_buf()),
    }
}

/// Creates one directory; the parent must exist (no implicit mkdir -p).
fn create_dir_blocking(path: String) -> Result<(), String> {
    let dir = validate_new_path(&path)?;
    let _guard = reserve_in_flight(vec![dir.clone()])?;
    fs::create_dir(&dir).map_err(|e| format!("cannot create directory {}: {e}", dir.display()))
}

/// Creates an empty file; an existing path (even a dangling symlink) is
/// refused instead of truncated.
fn create_file_blocking(path: String) -> Result<(), String> {
    let file = validate_new_path(&path)?;
    let _guard = reserve_in_flight(vec![file.clone()])?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map(|_| ())
        .map_err(|e| format!("cannot create file {}: {e}", file.display()))
}

/// Moves one entry; a directory may not be moved into its own subtree.
fn rename_entry_blocking(from: String, to: String) -> Result<(), String> {
    let source = validate_existing_raw(&from)?;
    let target = validate_new_path(&to)?;
    if source.is_dir() && target.starts_with(&source) {
        return Err(format!(
            "cannot move {} into its own subtree: {}",
            source.display(),
            target.display()
        ));
    }
    let _guard = reserve_in_flight(vec![source.clone(), target.clone()])?;
    fs::rename(&source, &target).map_err(|e| {
        format!(
            "cannot rename {} to {}: {e}",
            source.display(),
            target.display()
        )
    })
}

/// Deletes one entry: into the system trash, or for good where the user said
/// so (a drive without one). A symlink is
/// unlinked itself, never followed into its target; the filesystem root is
/// refused.
fn delete_entry_blocking(path: String, permanent: bool) -> Result<(), String> {
    let target = validate_existing_raw(&path)?;
    if target.parent().is_none() {
        return Err("refusing to delete the filesystem root".to_string());
    }
    let _guard = reserve_in_flight(vec![target.clone()])?;
    let meta = target
        .symlink_metadata()
        .map_err(|e| format!("cannot stat {}: {e}", target.display()))?;
    if !permanent {
        return trash::delete(plain_path(&target))
            .map_err(|e| format!("cannot move {} to the trash: {e}", target.display()));
    }
    if meta.is_dir() && !meta.is_symlink() {
        fs::remove_dir_all(&target).map_err(|e| format!("cannot delete {}: {e}", target.display()))
    } else {
        fs::remove_file(&target).map_err(|e| format!("cannot delete {}: {e}", target.display()))
    }
}

/// 2.5 explorer file management: create / rename / delete entries under the
/// opened workspace.
#[tauri::command]
pub async fn fs_create_dir(path: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || create_dir_blocking(path))
        .await
        .map_err(|e| format!("create dir task failed: {e}"))?
}

#[tauri::command]
pub async fn fs_create_file(path: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || create_file_blocking(path))
        .await
        .map_err(|e| format!("create file task failed: {e}"))?
}

#[tauri::command]
pub async fn fs_rename(from: String, to: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || rename_entry_blocking(from, to))
        .await
        .map_err(|e| format!("rename task failed: {e}"))?
}

#[tauri::command]
pub async fn fs_delete(path: String, permanent: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || delete_entry_blocking(path, permanent))
        .await
        .map_err(|e| format!("delete task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_broken_link_does_not_hide_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("dead")).unwrap();
        let list = list_dir_blocking(dir.path().to_string_lossy().into_owned()).unwrap();
        assert_eq!(list.entries.len(), 2);
    }

    // Making a link needs extra rights on Windows.
    #[cfg(unix)]
    #[test]
    fn cyclic_symlinks_are_flagged() {
        let dir = std::env::temp_dir().join("norn-fs-cycle");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // self-link and ancestor-link both close a cycle on expansion.
        std::os::unix::fs::symlink(&dir, dir.join("self")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("sub").join("up")).unwrap();
        let listing = list_dir_blocking(dir.to_string_lossy().into_owned()).unwrap();
        let self_entry = listing.entries.iter().find(|e| e.name == "self").unwrap();
        assert!(self_entry.cyclic, "self-link must be cyclic");
        let sub = listing.entries.iter().find(|e| e.name == "sub").unwrap();
        let sub_listing = list_dir_blocking(sub.path.clone()).unwrap();
        let up = sub_listing.entries.iter().find(|e| e.name == "up").unwrap();
        assert!(up.cyclic, "ancestor-link must be cyclic");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_conflict_detects_external_mtime_change() {
        let dir = std::env::temp_dir().join("norn-fs-conflict");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, "one").unwrap();
        let read = read_text_file_blocking(file.to_string_lossy().into_owned());
        let read = read.unwrap();
        // External change with a deterministic mtime jump: the write moves
        // the timestamp to "now", then it is rewound 10 s — rewinding rather
        // than relying on the forward move avoids racing the filesystem's
        // tick (two back-to-back writes can land in the same millisecond).
        fs::write(&file, "two").unwrap();
        let stale = std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(read.mtime_ms / 1000 - 10);
        let handle = fs::OpenOptions::new().write(true).open(&file).unwrap();
        handle
            .set_times(std::fs::FileTimes::new().set_modified(stale))
            .unwrap();
        // Windows replaces no file that is still open.
        drop(handle);
        let err = write_text_file_blocking(
            file.to_string_lossy().into_owned(),
            "mine".to_string(),
            Some(read.mtime_ms),
        )
        .unwrap_err();
        assert!(err.contains("changed on disk"), "{err}");
        // With the fresh mtime the same save succeeds and returns the new mtime.
        let fresh = fs::metadata(&file).unwrap();
        let new_mtime = write_text_file_blocking(
            file.to_string_lossy().into_owned(),
            "mine".to_string(),
            Some(mtime_ms(&fresh)),
        )
        .unwrap();
        assert!(new_mtime > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn listed_paths_can_be_built_on() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let list = list_dir_blocking(dir.path().to_string_lossy().into_owned()).unwrap();
        let sub = &list.entries[0].path;
        assert!(!sub.starts_with(r"\\?\"), "{sub}");
        for name in [format!("{sub}\\a.txt"), format!("{sub}/b.txt")] {
            create_file_blocking(name).unwrap();
        }
        rename_entry_blocking(format!("{sub}\\a.txt"), format!("{sub}\\c.txt")).unwrap();
        assert!(dir.path().join("sub").join("c.txt").is_file());
        assert_eq!(
            plain_path(Path::new(r"\\?\UNC\server\share\x")),
            r"\\server\share\x"
        );
    }

    #[test]
    fn explorer_ops_create_rename_delete() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = |s: &str| root.join(s).to_string_lossy().into_owned();

        // Create an empty file and a directory; a second create is refused.
        create_file_blocking(p("new.txt")).unwrap();
        assert!(root.join("new.txt").exists());
        assert!(
            create_file_blocking(p("new.txt"))
                .unwrap_err()
                .contains("already exists")
        );
        create_dir_blocking(p("sub")).unwrap();
        assert!(root.join("sub").is_dir());
        // A missing parent fails loudly instead of mkdir -p-ing.
        assert!(create_file_blocking(p("ghost/x.txt")).is_err());

        // Rename moves the entry; an existing target is refused.
        rename_entry_blocking(p("new.txt"), p("moved.txt")).unwrap();
        assert!(!root.join("new.txt").exists());
        assert!(root.join("moved.txt").exists());
        assert!(
            rename_entry_blocking(p("moved.txt"), p("moved.txt"))
                .unwrap_err()
                .contains("already exists")
        );

        // A directory cannot be moved into its own subtree.
        let err = rename_entry_blocking(p("sub"), p("sub/inner")).unwrap_err();
        assert!(err.contains("own subtree"), "{err}");

        // Delete: files, recursive dirs, and symlinks unlinked not followed.
        std::fs::write(root.join("gone.txt"), "x").unwrap();
        delete_entry_blocking(p("gone.txt"), true).unwrap();
        assert!(!root.join("gone.txt").exists());
        std::fs::create_dir_all(root.join("tree/a")).unwrap();
        std::fs::write(root.join("tree/a/b.txt"), "y").unwrap();
        delete_entry_blocking(p("tree"), true).unwrap();
        assert!(!root.join("tree").exists());
        #[cfg(unix)]
        {
            std::fs::write(root.join("real.txt"), "z").unwrap();
            std::os::unix::fs::symlink(root.join("real.txt"), root.join("link")).unwrap();
            delete_entry_blocking(p("link"), true).unwrap();
            assert!(!root.join("link").exists());
            assert!(
                root.join("real.txt").exists(),
                "unlink must not follow the link"
            );
        }
        // The filesystem root is refused.
        assert!(delete_entry_blocking("/".to_string(), true).is_err());
    }
}
