//! Chat history on disk. The webview's localStorage quota is fixed by the
//! platform and too small for heavy histories (QuotaExceededError), so the
//! conversations live in the config dir instead: one JSON file each in
//! `conversations/`, next to `index.json` with their order. A save writes only
//! the conversations that changed, so a long history does not make every
//! save slower. Every write is atomic (sibling temp + rename), so a crash
//! mid-write cannot destroy what was there; what cannot be read is set aside,
//! never overwritten. The payload is opaque here — the store's conversation
//! shape carries UI metadata the wire types do not — mirroring the
//! checkpoints module.
//!
//! Builds before this layout kept everything in one `conversations.json`. It
//! is read as long as the folder has no index, and kept under another name
//! once the folder holds every conversation.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

/// One conversation beyond this is refused: nothing sensible is that large,
/// and reading it back would stall the start.
const MAX_CONVERSATION_BYTES: usize = 512 * 1024 * 1024;
const INDEX: &str = "index.json";

/// What the store holds at start.
#[derive(Serialize)]
pub struct Stored {
    /// The conversations as one JSON array; None when nothing was ever stored.
    json: Option<String>,
    /// From the single document of older builds: the first save has to write
    /// every conversation.
    legacy: bool,
    /// Files that held no JSON and were set aside.
    set_aside: usize,
}

#[derive(Deserialize)]
pub struct Changed {
    id: String,
    json: String,
}

fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))
}

fn legacy_path(config: &Path) -> PathBuf {
    config.join("conversations.json")
}

fn store_dir(config: &Path) -> PathBuf {
    config.join("conversations")
}

/// The file of a conversation. Ids are UUIDs; one from an older build that is
/// no safe file name is spelled in hex instead.
fn file_name(id: &str) -> Result<String, String> {
    if id.is_empty() || id.len() > 100 {
        return Err("invalid conversation id".into());
    }
    if super::checkpoints::validate_entity_id(id).is_ok() && id != "index" {
        return Ok(format!("{id}.json"));
    }
    let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
    Ok(format!("x-{hex}.json"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("config dir vanished")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create config dir: {e}"))?;
    let temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), bytes).map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(path)
        .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    Ok(())
}

/// A free name next to `path` for something that is kept out of the way.
fn aside_name(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut aside = path.with_file_name(format!("{name}.{suffix}"));
    let mut n = 1;
    while aside.exists() {
        n += 1;
        aside = path.with_file_name(format!("{name}.{suffix}-{n}"));
    }
    aside
}

fn read_index(dir: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(dir.join(INDEX)).ok()?;
    serde_json::from_str(&text).ok()
}

fn load(config: &Path) -> Result<Stored, String> {
    let dir = store_dir(config);
    let Some(order) = read_index(&dir) else {
        // No index: nothing was saved in this layout yet (or the first save
        // was cut short before it, and the single document is still whole).
        return match std::fs::read_to_string(legacy_path(config)) {
            Ok(json) => Ok(Stored {
                json: Some(json),
                legacy: true,
                set_aside: 0,
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stored {
                json: None,
                legacy: true,
                set_aside: 0,
            }),
            Err(e) => Err(format!("cannot read chat history: {e}")),
        };
    };
    // The index gives the order; a file it does not name (a save cut short
    // after the file, before the index) still belongs to the history.
    let mut names: Vec<String> = order.iter().filter_map(|id| file_name(id).ok()).collect();
    let mut extra: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("cannot read chat history: {e}"))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json") && n != INDEX && !names.contains(n))
        .collect();
    extra.sort();
    names.append(&mut extra);

    let mut json = String::from("[");
    let mut set_aside = 0;
    for name in names {
        let path = dir.join(&name);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            // Not readable right now: its bytes may be fine, and a save only
            // touches the files it names — but the list must not go on
            // without it as if it were gone.
            Err(e) => return Err(format!("cannot read chat history: {e}")),
        };
        if serde_json::from_str::<serde::de::IgnoredAny>(&text).is_err() {
            std::fs::rename(&path, aside_name(&path, "unreadable"))
                .map_err(|e| format!("cannot set chat history aside: {e}"))?;
            set_aside += 1;
            continue;
        }
        if json.len() > 1 {
            json.push(',');
        }
        json.push_str(&text);
    }
    json.push(']');
    Ok(Stored {
        json: Some(json),
        legacy: false,
        set_aside,
    })
}

/// Writes the conversations that changed and the order of all of them, then
/// drops the files of conversations that are no longer in the list.
fn save(config: &Path, order: &[String], changed: &[Changed]) -> Result<(), String> {
    let dir = store_dir(config);
    for conv in changed {
        if conv.json.len() > MAX_CONVERSATION_BYTES {
            return Err(format!(
                "conversation too large ({} bytes > {MAX_CONVERSATION_BYTES} byte limit)",
                conv.json.len()
            ));
        }
        write_atomic(&dir.join(file_name(&conv.id)?), conv.json.as_bytes())?;
    }
    let mut names = Vec::with_capacity(order.len());
    for id in order {
        names.push(file_name(id)?);
    }
    // A conversation in the list without a file would be gone at the next
    // start: the caller's idea of what is stored is wrong, so nothing is
    // dropped and the single document of older builds stays where it is.
    if let Some(missing) = names.iter().find(|n| !dir.join(n).is_file()) {
        return Err(format!(
            "chat history incomplete: {missing} was never written"
        ));
    }
    let index = serde_json::to_vec(order).map_err(|e| format!("cannot write the index: {e}"))?;
    write_atomic(&dir.join(INDEX), &index)?;
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.ends_with(".json") && name != INDEX && !names.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    // Everything is in the folder now: the single document would only come
    // back as a stale history if the folder were ever lost.
    let legacy = legacy_path(config);
    if legacy.is_file() {
        let _ = std::fs::rename(&legacy, aside_name(&legacy, "migrated"));
    }
    Ok(())
}

/// Moves what is stored out of the way, so the next save cannot overwrite
/// bytes the frontend could not use.
fn set_aside(config: &Path) -> Result<(), String> {
    for path in [legacy_path(config), store_dir(config)] {
        match std::fs::rename(&path, aside_name(&path, "unreadable")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot set chat history aside: {e}")),
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn conversations_load(app: AppHandle) -> Result<Stored, String> {
    tokio::task::spawn_blocking(move || load(&config_dir(&app)?))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn conversations_save(
    app: AppHandle,
    order: Vec<String>,
    changed: Vec<Changed>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || save(&config_dir(&app)?, &order, &changed))
        .await
        .map_err(|e| e.to_string())?
}

/// The frontend could not use what it was given: everything stored is set
/// aside, and the next save writes what it kept.
#[tauri::command]
pub async fn conversations_set_aside(app: AppHandle) -> Result<(), String> {
    tokio::task::spawn_blocking(move || set_aside(&config_dir(&app)?))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conv(id: &str, json: &str) -> Changed {
        Changed {
            id: id.to_string(),
            json: json.to_string(),
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_changed_conversations_are_written_and_removed_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path();
        save(
            cfg,
            &ids(&["a", "b"]),
            &[conv("a", r#"{"id":"a"}"#), conv("b", r#"{"id":"b"}"#)],
        )
        .unwrap();
        // Only b changes and moves to the front; a's file is not touched.
        let a_file = store_dir(cfg).join("a.json");
        let before = std::fs::metadata(&a_file).unwrap().modified().unwrap();
        save(cfg, &ids(&["b", "a"]), &[conv("b", r#"{"id":"b","n":2}"#)]).unwrap();
        assert_eq!(
            std::fs::metadata(&a_file).unwrap().modified().unwrap(),
            before
        );
        let stored = load(cfg).unwrap();
        assert_eq!(
            stored.json.as_deref(),
            Some(r#"[{"id":"b","n":2},{"id":"a"}]"#)
        );
        assert!(!stored.legacy);

        save(cfg, &ids(&["b"]), &[]).unwrap();
        assert!(!a_file.exists());
        assert_eq!(
            load(cfg).unwrap().json.as_deref(),
            Some(r#"[{"id":"b","n":2}]"#)
        );
        // No temp file is left behind.
        let left: Vec<String> = std::fs::read_dir(store_dir(cfg))
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    #[test]
    fn the_single_document_of_older_builds_moves_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path();
        assert!(load(cfg).unwrap().json.is_none());
        std::fs::write(legacy_path(cfg), r#"[{"id":"a"},{"id":"b"}]"#).unwrap();
        let stored = load(cfg).unwrap();
        assert!(stored.legacy);
        assert_eq!(stored.json.as_deref(), Some(r#"[{"id":"a"},{"id":"b"}]"#));

        // A save that does not hold every conversation changes nothing: the
        // document stays the history.
        let err = save(cfg, &ids(&["a", "b"]), &[conv("a", r#"{"id":"a"}"#)]).unwrap_err();
        assert!(err.contains("incomplete"), "{err}");
        assert!(load(cfg).unwrap().legacy);

        save(
            cfg,
            &ids(&["a", "b"]),
            &[conv("a", r#"{"id":"a"}"#), conv("b", r#"{"id":"b"}"#)],
        )
        .unwrap();
        assert!(!legacy_path(cfg).exists());
        assert_eq!(
            std::fs::read_to_string(cfg.join("conversations.json.migrated")).unwrap(),
            r#"[{"id":"a"},{"id":"b"}]"#
        );
        assert!(!load(cfg).unwrap().legacy);
    }

    #[test]
    fn a_damaged_file_is_set_aside_and_the_rest_loads() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path();
        save(
            cfg,
            &ids(&["a", "b"]),
            &[conv("a", r#"{"id":"a"}"#), conv("b", r#"{"id":"b"}"#)],
        )
        .unwrap();
        std::fs::write(store_dir(cfg).join("a.json"), "{ not json").unwrap();
        // Written, but the save ended before the index named it.
        std::fs::write(store_dir(cfg).join("c.json"), r#"{"id":"c"}"#).unwrap();
        let stored = load(cfg).unwrap();
        assert_eq!(stored.set_aside, 1);
        assert_eq!(stored.json.as_deref(), Some(r#"[{"id":"b"},{"id":"c"}]"#));
        assert_eq!(
            std::fs::read_to_string(store_dir(cfg).join("a.json.unreadable")).unwrap(),
            "{ not json"
        );

        // Everything aside: the folder and the bytes are kept, the store is empty.
        set_aside(cfg).unwrap();
        assert!(
            cfg.join("conversations.unreadable")
                .join("b.json")
                .is_file()
        );
        assert!(load(cfg).unwrap().json.is_none());
        set_aside(cfg).unwrap();
    }

    #[test]
    fn ids_become_safe_file_names() {
        assert_eq!(file_name("3f2a-b1").unwrap(), "3f2a-b1.json");
        assert_eq!(file_name("../x").unwrap(), "x-2e2e2f78.json");
        assert_eq!(file_name("index").unwrap(), "x-696e646578.json");
        assert!(file_name("").is_err());
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_CONVERSATION_BYTES + 1);
        let err = save(dir.path(), &ids(&["a"]), &[conv("a", &big)]).unwrap_err();
        assert!(err.contains("too large"), "{err}");
    }
}
