//! A backup of what the user made in the app, as one zip file: the chats
//! with their checkpoints, the memory notes, the global rules, the ComfyUI
//! workflows, the skill sources and the settings the frontend hands over.
//!
//! Never in it, and never taken from one: the key vault and the lists of
//! what was allowed (folders, commands, machines) — a backup must not carry
//! secrets or grants to another computer. The MCP and search service files
//! stay out too, because they can hold keys.
//!
//! Reading a backup only ever ADDS: a file the config dir already holds is
//! left as it is. The chats are not written here at all — they go back to the
//! frontend, which adds the ones it does not know and saves them its usual
//! way, so the store's own bookkeeping stays the only writer of that folder.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";
const SETTINGS: &str = "settings.json";
const DATA: &str = "data/";
const CHATS: &str = "conversations";
/// The chats of builds before the one-file-per-chat layout.
const CHATS_LEGACY: &str = "conversations.json";
/// Folders of the config dir a backup holds, whole.
const FOLDERS: &[&str] = &[CHATS, "checkpoints", "memory", "rules"];
/// Single files of the config dir a backup holds.
const FILES: &[&str] = &[CHATS_LEGACY, "comfy-workflows.json", "skills/registry.json"];
/// Nothing sensible is larger; a crafted archive must not fill the disk.
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SETTINGS_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    app: String,
    version: String,
    created_ms: u64,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Written {
    files: usize,
    conversations: usize,
}

#[derive(Serialize, Debug)]
pub struct Restored {
    /// What the frontend stored under `settings.json`, untouched.
    settings: Option<String>,
    /// The chats of the backup as one JSON array.
    conversations: String,
    /// Files written because the config dir did not hold them.
    added: usize,
    /// Files left alone because the config dir holds them already.
    kept: usize,
}

/// Whether `rel` (with `/` between its parts) names something a backup may
/// hold. Also the only gate a path from an archive passes before it is
/// joined to the config dir.
fn belongs(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let plain = parts.iter().all(|p| {
        !p.is_empty()
            && *p != "."
            && *p != ".."
            && !p.contains([':', '\\', '\0'])
            && !p.ends_with([' ', '.'])
    });
    plain && (FILES.contains(&rel) || (parts.len() >= 2 && FOLDERS.contains(&parts[0])))
}

/// Every plain file below `dir`, as paths relative to `base`. Links are not
/// followed: a backup holds what lies in the config dir, nothing it points to.
fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.is_dir() {
            walk(base, &path, out);
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(base)
        {
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(rel.join("/"));
        }
    }
}

fn is_chat(rel: &str) -> bool {
    rel.strip_prefix("conversations/")
        .is_some_and(|name| !name.contains('/') && name.ends_with(".json") && name != "index.json")
}

fn write(config: &Path, target: &Path, settings: &str, version: &str) -> Result<Written, String> {
    let mut names = Vec::new();
    for folder in FOLDERS {
        walk(config, &config.join(folder), &mut names);
    }
    for file in FILES {
        if config.join(file).is_file() {
            names.push((*file).to_string());
        }
    }
    names.retain(|n| belongs(n));
    names.sort();

    let parent = target
        .parent()
        .filter(|p| p.is_dir())
        .ok_or("the folder for the backup does not exist")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("cannot create the backup file: {e}"))?;
    {
        let mut zip = zip::ZipWriter::new(temp.as_file_mut());
        let options = zip::write::SimpleFileOptions::default();
        let failed = |e: zip::result::ZipError| format!("cannot write the backup: {e}");
        let manifest = Manifest {
            format: FORMAT,
            app: "Norn Studio".to_string(),
            version: version.to_string(),
            created_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        };
        zip.start_file(MANIFEST, options).map_err(failed)?;
        zip.write_all(&serde_json::to_vec(&manifest).map_err(|e| e.to_string())?)
            .map_err(|e| format!("cannot write the backup: {e}"))?;
        zip.start_file(SETTINGS, options).map_err(failed)?;
        zip.write_all(settings.as_bytes())
            .map_err(|e| format!("cannot write the backup: {e}"))?;
        for name in &names {
            let mut path = config.to_path_buf();
            path.extend(name.split('/'));
            // Gone since the walk (a chat deleted meanwhile): not an error.
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            zip.start_file(format!("{DATA}{name}"), options)
                .map_err(failed)?;
            zip.write_all(&bytes)
                .map_err(|e| format!("cannot write the backup: {e}"))?;
        }
        zip.finish().map_err(failed)?;
    }
    temp.persist(target)
        .map_err(|e| format!("cannot write {}: {e}", target.display()))?;
    Ok(Written {
        files: names.len(),
        conversations: names.iter().filter(|n| is_chat(n)).count(),
    })
}

fn read_capped(entry: &mut impl std::io::Read, cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    entry
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read the backup: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err("the backup holds an entry that is too large".to_string());
    }
    Ok(bytes)
}

fn restore(config: &Path, source: &Path) -> Result<Restored, String> {
    let file = std::fs::File::open(source)
        .map_err(|e| format!("cannot open {}: {e}", source.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|_| "this file is no Norn Studio backup".to_string())?;
    let manifest: Manifest = {
        let mut entry = archive
            .by_name(MANIFEST)
            .map_err(|_| "this file is no Norn Studio backup".to_string())?;
        serde_json::from_slice(&read_capped(&mut entry, MAX_SETTINGS_BYTES)?)
            .map_err(|_| "this file is no Norn Studio backup".to_string())?
    };
    if manifest.format != FORMAT {
        return Err(format!(
            "this backup was made by another version of Norn Studio ({})",
            manifest.version
        ));
    }

    let mut settings = None;
    let mut chats: Vec<String> = Vec::new();
    let mut legacy = None;
    let (mut added, mut kept) = (0, 0);
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("cannot read the backup: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        // A name that cannot be read is nothing a backup holds.
        let Ok(name) = entry.name().map(|n| n.into_owned()) else {
            continue;
        };
        if name == SETTINGS {
            let bytes = read_capped(&mut entry, MAX_SETTINGS_BYTES)?;
            settings = String::from_utf8(bytes).ok();
            continue;
        }
        // Whatever else an archive holds is not looked at.
        let Some(rel) = name.strip_prefix(DATA).filter(|rel| belongs(rel)) else {
            continue;
        };
        if rel == CHATS_LEGACY || rel.starts_with("conversations/") {
            if rel != CHATS_LEGACY && !is_chat(rel) {
                continue;
            }
            let Ok(text) = String::from_utf8(read_capped(&mut entry, MAX_ENTRY_BYTES)?) else {
                continue;
            };
            if serde_json::from_str::<serde::de::IgnoredAny>(&text).is_err() {
                continue;
            }
            if rel == CHATS_LEGACY {
                legacy = Some(text);
            } else {
                chats.push(text);
            }
            continue;
        }
        let mut dest: PathBuf = config.to_path_buf();
        dest.extend(rel.split('/'));
        if dest.symlink_metadata().is_ok() {
            kept += 1;
            continue;
        }
        let bytes = read_capped(&mut entry, MAX_ENTRY_BYTES)?;
        let parent = dest.parent().ok_or("config dir vanished")?;
        std::fs::create_dir_all(parent).map_err(|e| format!("cannot create config dir: {e}"))?;
        let temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| format!("cannot create temp file: {e}"))?;
        std::fs::write(temp.path(), &bytes).map_err(|e| format!("cannot write temp file: {e}"))?;
        // Not over a file that appeared meanwhile.
        match temp.persist_noclobber(&dest) {
            Ok(_) => added += 1,
            Err(_) => kept += 1,
        }
    }
    let conversations = match legacy {
        // A backup of an old build: its one document is the list already.
        Some(list) if chats.is_empty() && list.trim_start().starts_with('[') => list,
        _ => format!("[{}]", chats.join(",")),
    };
    Ok(Restored {
        settings,
        conversations,
        added,
        kept,
    })
}

fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))
}

/// Writes the backup to `path`, the file the user picked in the save dialog.
#[tauri::command]
pub async fn backup_write(
    app: AppHandle,
    path: String,
    settings: String,
) -> Result<Written, String> {
    tokio::task::spawn_blocking(move || {
        write(
            &config_dir(&app)?,
            Path::new(&path),
            &settings,
            env!("CARGO_PKG_VERSION"),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Reads the backup at `path`, the file the user picked in the open dialog.
#[tauri::command]
pub async fn backup_read(app: AppHandle, path: String) -> Result<Restored, String> {
    tokio::task::spawn_blocking(move || restore(&config_dir(&app)?, Path::new(&path)))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn names(zip_file: &Path) -> Vec<String> {
        let mut archive = zip::ZipArchive::new(std::fs::File::open(zip_file).unwrap()).unwrap();
        (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().into_owned())
            .collect()
    }

    #[test]
    fn a_backup_holds_the_users_work_and_no_secret_or_grant() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("config");
        put(
            &config,
            "conversations/a.json",
            r#"{"id":"a","messages":[]}"#,
        );
        put(&config, "conversations/index.json", r#"["a"]"#);
        put(&config, "checkpoints/a.json", "[]");
        put(&config, "memory/projects/x.md", "note");
        put(&config, "rules/global.md", "rule");
        put(&config, "skills/registry.json", "[]");
        put(&config, "secrets.age", "secret");
        put(&config, "command-access.json", "{}");
        put(&config, "write-access.json", "{}");
        put(&config, "machine-access.json", "{}");
        put(&config, "mcp.json", "{}");
        put(&config, "search-services.json", "{}");
        put(&config, "file-backups/1/x.bak", "x");
        let target = tmp.path().join("backup.zip");

        let written = write(&config, &target, r#"{"k":"v"}"#, "1.2.3").unwrap();
        assert_eq!(
            written,
            Written {
                files: 6,
                conversations: 1
            }
        );
        let mut held = names(&target);
        held.sort();
        assert_eq!(
            held,
            [
                "data/checkpoints/a.json",
                "data/conversations/a.json",
                "data/conversations/index.json",
                "data/memory/projects/x.md",
                "data/rules/global.md",
                "data/skills/registry.json",
                "manifest.json",
                "settings.json",
            ]
        );
    }

    #[test]
    fn reading_a_backup_adds_what_is_missing_and_keeps_what_is_there() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        put(&old, "conversations/a.json", r#"{"id":"a","messages":[]}"#);
        put(&old, "conversations/b.json", r#"{"id":"b","messages":[]}"#);
        put(&old, "conversations/index.json", r#"["a","b"]"#);
        put(&old, "conversations/c.json.unreadable", "{");
        put(&old, "memory/merged/m.md", "from the backup");
        put(&old, "rules/global.md", "from the backup");
        let target = tmp.path().join("backup.zip");
        write(&old, &target, "SETTINGS", "1.2.3").unwrap();

        let new = tmp.path().join("new");
        put(&new, "rules/global.md", "mine");
        let restored = restore(&new, &target).unwrap();
        assert_eq!(restored.settings.as_deref(), Some("SETTINGS"));
        let chats: Vec<serde_json::Value> = serde_json::from_str(&restored.conversations).unwrap();
        assert_eq!(chats.len(), 2);
        assert_eq!((restored.added, restored.kept), (1, 1));
        // The chats go to the frontend, never straight into the folder.
        assert!(!new.join("conversations").exists());
        assert_eq!(
            std::fs::read_to_string(new.join("memory/merged/m.md")).unwrap(),
            "from the backup"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("rules/global.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn an_archive_cannot_write_outside_what_a_backup_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("crafted.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&source).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            let manifest = r#"{"format":1,"app":"x","version":"1","created_ms":0}"#;
            for (name, text) in [
                (MANIFEST, manifest),
                ("data/../escaped.txt", "x"),
                ("data/memory/../../escaped.txt", "x"),
                ("data/secrets.age", "x"),
                ("data/command-access.json", "x"),
                ("data/mcp.json", "x"),
                ("data/memory/C:/x.md", "x"),
                ("/abs.txt", "x"),
                ("other.txt", "x"),
                ("data/memory/ok.md", "fine"),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        let config = tmp.path().join("inner").join("config");
        let restored = restore(&config, &source).unwrap();
        assert_eq!((restored.added, restored.kept), (1, 0));
        assert_eq!(restored.conversations, "[]");
        let mut found = Vec::new();
        walk(tmp.path(), tmp.path(), &mut found);
        found.sort();
        assert_eq!(found, ["crafted.zip", "inner/config/memory/ok.md"]);
    }

    #[test]
    fn another_format_and_a_foreign_file_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let newer = tmp.path().join("newer.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&newer).unwrap());
            zip.start_file(MANIFEST, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(br#"{"format":2,"app":"x","version":"9.0.0","created_ms":0}"#)
                .unwrap();
            zip.finish().unwrap();
        }
        assert!(restore(tmp.path(), &newer).unwrap_err().contains("9.0.0"));
        let foreign = tmp.path().join("notes.txt");
        std::fs::write(&foreign, "hello").unwrap();
        assert!(restore(tmp.path(), &foreign).is_err());
    }

    #[test]
    fn a_backup_of_an_old_build_gives_its_one_document() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("old");
        put(&old, "conversations.json", r#"[{"id":"a","messages":[]}]"#);
        let target = tmp.path().join("backup.zip");
        write(&old, &target, "{}", "0.1.0").unwrap();
        let restored = restore(&tmp.path().join("new"), &target).unwrap();
        assert_eq!(restored.conversations, r#"[{"id":"a","messages":[]}]"#);
    }
}
