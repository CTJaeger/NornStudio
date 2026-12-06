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

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Hard cap for a single file read/write (5 MiB). Larger files are rejected
/// instead of loaded, keeping webview memory bounded.
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Upper bound on directory entries returned in one listing, so opening a
/// pathological directory cannot flood the IPC bridge.
const MAX_DIR_ENTRIES: usize = 1_000;

/// One entry of a directory listing.
#[derive(serde::Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    /// True when the entry is a symlink; `is_dir` follows the link target.
    pub is_symlink: bool,
}

/// Resolve and validate a frontend-supplied path.
///
/// Errors (as `String`, shown in the UI) cover: not absolute, not valid
/// UTF-8, or not resolvable on disk.
fn validate_path(raw: &str) -> Result<PathBuf, String> {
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

#[tauri::command]
pub fn list_dir(path: String) -> Result<DirListing, String> {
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
        // is_dir so the explorer can expand it (review finding C3).
        let meta = fs::metadata(&entry_path)
            .map_err(|e| format!("cannot stat {}: {e}", entry_path.display()))?;
        let is_symlink = entry
            .path()
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push(DirEntry {
            name,
            path: entry_path.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            is_symlink,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(DirListing { entries, truncated })
}

/// Reads a text file, capped at [`MAX_FILE_BYTES`].
///
/// Fails on: invalid path, non-file target, oversized file, or invalid UTF-8
/// (binary files are not offered to the editor in v0). The read itself is
/// bounded with `take`, so a file growing during the read cannot exceed the
/// cap (review finding S3).
#[tauri::command]
pub fn read_text_file(path: String) -> Result<String, String> {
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
    String::from_utf8(buf).map_err(|_| format!("not valid UTF-8 (binary?): {}", file.display()))
}

/// Upper bound for binary (image) reads — larger than the text cap because
/// cameras/renderers produce big PNGs, still bounded for webview memory.
const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024;

/// Reads an image/binary file as raw bytes (returned via `ipc::Response`,
/// which crosses the bridge as an ArrayBuffer instead of a giant JSON array).
///
/// Fails on: invalid path, non-file target, or files above [`MAX_IMAGE_BYTES`].
#[tauri::command]
pub fn read_image_file(path: String) -> Result<tauri::ipc::Response, String> {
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

/// Atomic text write for the editor save (review finding: an earlier inline
/// copy had drifted — missing the flush and the permission preservation).
///
/// Collision-safe: a uniquely-named temp file in the same directory
/// (O_EXCL semantics via `tempfile`) receives the content, inherits the
/// original file's permission bits when one exists, and is then renamed over
/// the target — so a crash mid-write cannot truncate the original, and
/// saving `foo.aitmp`-named files cannot collide (review findings S1/S2).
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

/// Writes UTF-8 text back to a file (editor save).
///
/// Atomic and collision-safe via [`write_file_atomic`]; same size cap as
/// reading ([`MAX_FILE_BYTES`]).
#[tauri::command]
pub fn write_text_file(path: String, content: String) -> Result<(), String> {
    let file = validate_path(&path)?;
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "content too large ({} bytes > {MAX_FILE_BYTES} byte limit)",
            content.len()
        ));
    }
    write_file_atomic(&file, &content)
}
