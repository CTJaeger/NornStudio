//! The versions the model's writes replaced. Every overwrite through
//! the write tools copies the old file here first, so it can be brought back
//! from the explorer's row menu. Files its commands delete are kept too.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager as _};

use crate::commands::fs::validate_path;

/// Versions kept per file; the oldest goes first.
const KEEP: usize = 30;
/// Holds the path of the file the versions next to it belong to.
const ORIGIN: &str = "path.txt";
/// Marks a kept file as one a command was about to delete. Only those are
/// offered as "deleted": a file that is missing for another reason (another
/// branch checked out, renamed or removed by the user) is no loss to undo.
const DELETED: &str = "deleted";
/// Deleted files offered at once.
const MAX_DELETED: usize = 20;

#[derive(serde::Serialize)]
pub struct DeletedFile {
    pub id: String,
    /// Relative to the folder asked about.
    pub path: String,
    pub at_ms: u64,
}

#[derive(serde::Serialize)]
pub struct FileBackup {
    pub at_ms: u64,
    pub size: u64,
}

pub fn base_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("file-backups"))
}

/// One folder per file, named by a stable hash (FNV-1a) of its path.
fn dir_for(base: &Path, file: &Path) -> PathBuf {
    let mut key = file.to_string_lossy().into_owned();
    if cfg!(windows) {
        key = key.to_lowercase();
    }
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    base.join(format!("{hash:016x}"))
}

/// Stored versions, newest first.
fn versions(dir: &Path) -> Vec<FileBackup> {
    let mut out: Vec<FileBackup> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name();
            let at_ms = name.to_str()?.strip_suffix(".bak")?.parse().ok()?;
            Some(FileBackup {
                at_ms,
                size: e.metadata().ok()?.len(),
            })
        })
        .collect();
    out.sort_by_key(|v| std::cmp::Reverse(v.at_ms));
    out
}

/// Keeps a copy of `file` as it is now; nothing to do when it does not exist
/// yet or already holds `next`. Returns the kept version's time.
pub fn save(base: &Path, file: &Path, next: &[u8]) -> Result<Option<u64>, String> {
    if !file.is_file() {
        return Ok(None);
    }
    let fail = |e: std::io::Error| format!("cannot back up {}: {e}", file.display());
    let source = file.canonicalize().map_err(fail)?;
    // Written again: whatever deleted it once, it is not gone.
    let _ = std::fs::remove_file(dir_for(base, &source).join(DELETED));
    let size = std::fs::metadata(&source).map_err(fail)?.len();
    if size == next.len() as u64 && std::fs::read(&source).map_err(fail)? == next {
        return Ok(None);
    }
    store(base, &source).map(Some)
}

/// Keeps a copy of a file that is about to be deleted.
pub fn keep(base: &Path, file: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("cannot back up {}: {e}", file.display());
    let source = file.canonicalize().map_err(fail)?;
    store(base, &source)?;
    std::fs::write(dir_for(base, &source).join(DELETED), b"").map_err(fail)
}

fn store(base: &Path, source: &Path) -> Result<u64, String> {
    let fail = |e: std::io::Error| format!("cannot back up {}: {e}", source.display());
    let dir = dir_for(base, source);
    std::fs::create_dir_all(&dir).map_err(fail)?;
    // The folder's name is a hash: this tells which file it was.
    std::fs::write(dir.join(ORIGIN), source.to_string_lossy().as_bytes()).map_err(fail)?;
    let mut at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    while dir.join(format!("{at_ms}.bak")).exists() {
        at_ms += 1;
    }
    // Copy under another name first: a copy cut short never counts as one.
    let part = dir.join(format!("{at_ms}.part"));
    std::fs::copy(source, &part).map_err(fail)?;
    std::fs::rename(&part, dir.join(format!("{at_ms}.bak"))).map_err(fail)?;
    for old in versions(&dir).iter().skip(KEEP) {
        let _ = std::fs::remove_file(dir.join(format!("{}.bak", old.at_ms)));
    }
    Ok(at_ms)
}

/// A kept version's content.
pub fn stored(base: &Path, file: &Path, at_ms: u64) -> Result<Vec<u8>, String> {
    std::fs::read(dir_for(base, file).join(format!("{at_ms}.bak")))
        .map_err(|e| format!("cannot read the stored version: {e}"))
}

/// Puts a stored version back; the current one is kept as a version too.
fn restore(base: &Path, file: &Path, at_ms: u64) -> Result<(), String> {
    let bytes = stored(base, file, at_ms)?;
    save(base, file, &bytes)?;
    let fail = |e: std::io::Error| format!("cannot restore {}: {e}", file.display());
    // With the rights of the file it replaces: a script stays executable.
    let temp = crate::commands::file_tools::temp_beside(file).map_err(fail)?;
    std::fs::write(temp.path(), &bytes).map_err(fail)?;
    temp.persist(file).map_err(|e| fail(e.error))?;
    Ok(())
}

/// Kept files under `folder` that are gone, latest first.
fn deleted_in(base: &Path, folder: &Path) -> Vec<DeletedFile> {
    let mut out: Vec<DeletedFile> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let dir = e.ok()?.path();
            if !dir.join(DELETED).exists() {
                return None;
            }
            let file = PathBuf::from(std::fs::read_to_string(dir.join(ORIGIN)).ok()?);
            let path = file.strip_prefix(folder).ok()?.display().to_string();
            if file.exists() {
                return None;
            }
            Some(DeletedFile {
                id: dir.file_name()?.to_str()?.to_string(),
                path,
                at_ms: versions(&dir).first()?.at_ms,
            })
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.at_ms));
    out.truncate(MAX_DELETED);
    out
}

/// Puts a deleted file back as it was last kept; never over another file.
fn undelete(base: &Path, id: &str) -> Result<(), String> {
    if id.len() != 16 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("unknown file".to_string());
    }
    let dir = base.join(id);
    let gone = |e: std::io::Error| format!("cannot read the kept file: {e}");
    let file = PathBuf::from(std::fs::read_to_string(dir.join(ORIGIN)).map_err(gone)?);
    let newest = versions(&dir).first().map(|v| v.at_ms).unwrap_or(0);
    let bytes = std::fs::read(dir.join(format!("{newest}.bak"))).map_err(gone)?;
    let fail = |e: std::io::Error| format!("cannot restore {}: {e}", file.display());
    let parent = file.parent().ok_or("the path has no parent directory")?;
    std::fs::create_dir_all(parent).map_err(fail)?;
    let temp = crate::commands::file_tools::temp_beside(&file).map_err(fail)?;
    std::fs::write(temp.path(), &bytes).map_err(fail)?;
    temp.persist_noclobber(&file).map_err(|e| fail(e.error))?;
    let _ = std::fs::remove_file(dir.join(DELETED));
    Ok(())
}

#[tauri::command]
pub async fn file_backup_deleted(
    app: AppHandle,
    folder: String,
) -> Result<Vec<DeletedFile>, String> {
    let base = base_dir(&app)?;
    tokio::task::spawn_blocking(move || {
        let folder = validate_path(&folder)?;
        let folder = folder.canonicalize().unwrap_or(folder);
        Ok(deleted_in(&base, &folder))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn file_backup_undelete(app: AppHandle, id: String) -> Result<(), String> {
    let base = base_dir(&app)?;
    tokio::task::spawn_blocking(move || undelete(&base, &id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn file_backup_list(app: AppHandle, path: String) -> Result<Vec<FileBackup>, String> {
    let base = base_dir(&app)?;
    tokio::task::spawn_blocking(move || Ok(versions(&dir_for(&base, &validate_path(&path)?))))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn file_backup_restore(app: AppHandle, path: String, at_ms: u64) -> Result<(), String> {
    let base = base_dir(&app)?;
    tokio::task::spawn_blocking(move || restore(&base, &validate_path(&path)?, at_ms))
        .await
        .map_err(|e| e.to_string())?
}

/// One file a rewind takes back: to a kept version, or away when the turns
/// that are rewound created it.
#[derive(serde::Deserialize)]
pub struct Rewind {
    pub path: String,
    pub backup: Option<u64>,
}

/// The file as the versions are filed under, also when it is gone by now
/// (edited first, deleted later): its folder still tells where it was.
fn rewind_target(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if path.exists() {
        return validate_path(raw);
    }
    let (Some(parent), Some(name)) = (path.parent().and_then(Path::to_str), path.file_name())
    else {
        return Err(format!("cannot resolve path {raw}"));
    };
    Ok(validate_path(parent)?.join(name))
}

/// Takes the files back and returns those it could not, each with the reason.
/// Nothing is lost on the way: the version a file holds now is kept first.
fn rewind(base: &Path, items: &[Rewind]) -> Vec<String> {
    let mut failed = Vec::new();
    for item in items {
        // A file the rewound turns created and that is gone already.
        if item.backup.is_none() && !Path::new(&item.path).exists() {
            continue;
        }
        let done = rewind_target(&item.path).and_then(|file| match item.backup {
            Some(at_ms) => restore(base, &file, at_ms),
            None if file.is_file() => {
                keep(base, &file)?;
                std::fs::remove_file(&file)
                    .map_err(|e| format!("cannot remove {}: {e}", file.display()))
            }
            None => Ok(()),
        });
        if let Err(e) = done {
            failed.push(format!("{}: {e}", item.path));
        }
    }
    failed
}

#[tauri::command]
pub async fn file_backup_rewind(app: AppHandle, items: Vec<Rewind>) -> Result<Vec<String>, String> {
    let base = base_dir(&app)?;
    tokio::task::spawn_blocking(move || rewind(&base, &items))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::file_tools;

    #[test]
    fn a_rewind_takes_writes_back_and_keeps_what_it_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cfg");
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let edited = root.join("edited.txt");
        let created = root.join("created.txt");
        std::fs::write(&edited, "first").unwrap();
        let at = save(&base, &edited, b"second").unwrap().unwrap();
        std::fs::write(&edited, "second").unwrap();
        std::fs::write(&created, "new").unwrap();
        let item = |p: &Path, backup| Rewind {
            path: p.to_string_lossy().into_owned(),
            backup,
        };
        let failed = rewind(
            &base,
            &[
                item(&edited, Some(at)),
                item(&created, None),
                item(&root.join("never.txt"), None),
                item(&edited, Some(1)),
            ],
        );
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "first");
        assert!(!created.exists());
        // Edited and deleted since: it comes back as well.
        std::fs::remove_file(&edited).unwrap();
        assert!(rewind(&base, &[item(&edited, Some(at))]).is_empty());
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "first");
        // The missing version is the only failure; the rest went through.
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains("edited.txt"));
        // What the rewind replaced or removed can be fetched again.
        let canon = edited.canonicalize().unwrap();
        let kept = versions(&dir_for(&base, &canon));
        assert!(
            kept.iter()
                .any(|v| stored(&base, &canon, v.at_ms).unwrap() == b"second")
        );
        assert_eq!(deleted_in(&base, &root.canonicalize().unwrap()).len(), 1);
    }

    #[test]
    fn overwritten_versions_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cfg");
        let root = dir.path().join("ws");
        std::fs::create_dir(&root).unwrap();
        let write = |text: &str| {
            let args = serde_json::json!({"path": "a.txt", "content": text}).to_string();
            let (target, content) = file_tools::write_plan("write_file", &args, &root).unwrap();
            save(&base, &target, content.as_bytes()).unwrap();
            file_tools::execute("write_file", &args, &root).unwrap();
        };
        write("one");
        write("two");
        write("two");
        let file = root.join("a.txt").canonicalize().unwrap();
        let list = versions(&dir_for(&base, &file));
        assert_eq!(list.len(), 1);
        restore(&base, &file, list[0].at_ms).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
        // The replaced state is a version of its own: a restore is undoable.
        let list = versions(&dir_for(&base, &file));
        assert_eq!(list.len(), 2);
        restore(&base, &file, list[0].at_ms).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        for i in 0..KEEP + 3 {
            write(&format!("v{i}"));
        }
        assert_eq!(versions(&dir_for(&base, &file)).len(), KEEP);
    }

    #[test]
    fn deleted_files_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cfg");
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root = root.canonicalize().unwrap();
        let file = root.join("sub").join("a.txt");
        std::fs::write(&file, "one").unwrap();
        keep(&base, &file).unwrap();
        assert!(deleted_in(&base, &root).is_empty());
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(root.join("sub")).unwrap();
        let list = deleted_in(&base, &root);
        assert_eq!(list.len(), 1);
        assert!(deleted_in(&base, &root.join("other")).is_empty());
        undelete(&base, &list[0].id).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
        // Back already: never written over.
        assert!(undelete(&base, &list[0].id).is_err());
        assert!(undelete(&base, "../x").is_err());
        // Brought back and removed by other means: no loss of a command.
        std::fs::remove_file(&file).unwrap();
        assert!(deleted_in(&base, &root).is_empty());
    }

    #[test]
    fn a_file_missing_for_another_reason_is_not_offered_as_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("cfg");
        let root = dir.path().join("ws");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let file = root.join("a.txt");
        // Overwritten by a write, then gone (another branch, a rename).
        std::fs::write(&file, "one").unwrap();
        save(&base, &file, b"two").unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(deleted_in(&base, &root).is_empty());
        // Deleted by a command, written anew, then gone again.
        std::fs::write(&file, "one").unwrap();
        keep(&base, &file).unwrap();
        save(&base, &file, b"two").unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(deleted_in(&base, &root).is_empty());
    }

    #[test]
    fn scratch_writes_are_backed_up_where_they_land() {
        let dir = tempfile::tempdir().unwrap();
        let args = r#"{"path":"debug1.txt","content":"x"}"#;
        let (target, _) = file_tools::write_plan("write_file", args, dir.path()).unwrap();
        assert_eq!(target, dir.path().join(".norn").join("debug1.txt"));
    }
}
