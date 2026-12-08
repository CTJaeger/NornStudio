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

/// Releases one path from the in-flight set on every exit path (including a
/// `?`-early return), the only reliable release point.
struct InFlightGuard<'a> {
    set: MutexGuard<'a, Vec<PathBuf>>,
    path: PathBuf,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if let Some(pos) = self.set.iter().position(|p| p == &self.path) {
            self.set.remove(pos);
        }
    }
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
        let entry =
            entry.map_err(|e| format!("directory entry error in {}: {e}", dir.display()))?;
        if entries.len() == MAX_DIR_ENTRIES {
            truncated = true;
            break;
        }
        let entry_path = entry.path();
        // metadata() follows symlinks: a link to a directory must report
        // is_dir so the explorer can expand it.
        let meta = fs::metadata(&entry_path)
            .map_err(|e| format!("cannot stat {}: {e}", entry_path.display()))?;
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
            path: entry_path.to_string_lossy().into_owned(),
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
    // interleave with the first temp-write/rename sequence.
    let mut set = IN_FLIGHT_WRITES
        .lock()
        .map_err(|_| "save guard lock poisoned".to_string())?;
    if set.contains(&file) {
        return Err(format!(
            "a save for {} is already in flight",
            file.display()
        ));
    }
    set.push(file.clone());
    // The guard releases the slot on every exit path below, including the
    // conflict error and the atomic write's failures.
    let _guard = InFlightGuard {
        set,
        path: file.clone(),
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_symlinks_are_flagged() {
        let dir = std::env::temp_dir().join("norn-fs-cycle");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // self-link and ancestor-link both close a cycle on expansion.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, dir.join("self")).unwrap();
            fs::create_dir_all(dir.join("sub")).unwrap();
            std::os::unix::fs::symlink(&dir, dir.join("sub").join("up")).unwrap();
        }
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
}
