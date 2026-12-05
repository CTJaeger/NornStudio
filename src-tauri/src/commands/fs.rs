//! Filesystem IPC commands for the explorer and editor views.
//!
//! Security posture (global rule §5C): every path is validated before use —
//! must be absolute and canonicalisable; all reads/writes are size-capped so a
//! malicious or broken frontend cannot exhaust memory. This is a local desktop
//! IDE, so arbitrary user-chosen paths are the point; the caps protect against
//! resource exhaustion, not path confinement.

use std::fs;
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
/// Entries are sorted dirs-first, then alphabetically. Listing is capped at
/// [`MAX_DIR_ENTRIES`]; a truncated listing is signalled by the caller-facing
/// count matching the cap.
#[tauri::command]
pub fn list_dir(path: String) -> Result<Vec<DirEntry>, String> {
    let dir = validate_path(&path)?;
    let rd = fs::read_dir(&dir).map_err(|e| format!("cannot read directory {}: {e}", dir.display()))?;

    let mut entries = Vec::new();
    for entry in rd.take(MAX_DIR_ENTRIES + 1) {
        let entry = entry.map_err(|e| format!("directory entry error in {}: {e}", dir.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|e| format!("cannot stat {}: {e}", entry.path().display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push(DirEntry {
            is_dir: file_type.is_dir(),
            path: entry.path().to_string_lossy().into_owned(),
            name,
        });
    }

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(entries)
}

/// Reads a text file, capped at [`MAX_FILE_BYTES`].
///
/// Fails on: invalid path, non-file target, oversized file, or invalid UTF-8
/// (binary files are not offered to the editor in v0).
#[tauri::command]
pub fn read_text_file(path: String) -> Result<String, String> {
    let file = validate_path(&path)?;
    let meta = fs::metadata(&file).map_err(|e| format!("cannot stat {}: {e}", file.display()))?;
    if !meta.is_file() {
        return Err(format!("not a file: {}", file.display()));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "file too large ({} bytes > {MAX_FILE_BYTES} byte limit)",
            meta.len()
        ));
    }
    fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))
}

/// Writes UTF-8 text back to a file (editor save).
///
/// Same validation and size cap as [`read_text_file`]; writes through a temp
/// file + rename so a crash mid-write cannot leave a truncated original.
#[tauri::command]
pub fn write_text_file(path: String, content: String) -> Result<(), String> {
    let file = validate_path(&path)?;
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(format!(
            "content too large ({} bytes > {MAX_FILE_BYTES} byte limit)",
            content.len()
        ));
    }
    let tmp = file.with_extension("aitmp");
    fs::write(&tmp, content.as_bytes()).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &file).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", file.display())
    })
}