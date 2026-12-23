//! Per-conversation rewind points (Phase 3e). One bounded JSON document per
//! conversation in the config dir holds the newest snapshots of its message
//! list; every write is atomic (sibling temp + rename), so a crash mid-write
//! cannot leave a half-written document. Restore is frontend-side: the
//! popover swaps a snapshot's messages into the open conversation, after
//! taking a safety snapshot of the current state, so a restore is itself
//! reversible. The list IPC never carries message payloads across the wire.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

/// Snapshots kept per conversation; the oldest is evicted first.
const MAX_SNAPSHOTS: usize = 10;

/// One snapshot's message blob must stay inside sane config-dir bounds; the
/// frontend's persisted view is already quota-bounded, this is the backstop.
const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub at_ms: u64,
    /// True when the frontend took it itself (pre-compaction, pre-restore);
    /// false for a manual "Snapshot now".
    pub auto: bool,
    /// The conversation's persisted message view, stored opaque: the store's
    /// message shape carries UI metadata (model labels, compaction flags) the
    /// wire `ChatMessage` does not, and a rewind must restore the conversation
    /// as it looked, not as the provider saw it. The backend never interprets
    /// it.
    pub messages: serde_json::Value,
}

/// The list row the popover renders — metadata only.
#[derive(Debug, Clone, Serialize)]
pub struct CheckpointInfo {
    pub id: String,
    pub at_ms: u64,
    pub auto: bool,
    pub message_count: usize,
}

#[derive(Serialize, Deserialize, Default)]
struct CheckpointDoc {
    snapshots: Vec<Checkpoint>,
}

/// Conversation ids are uuids on the wire; anything else is rejected so an id
/// can never escape the checkpoints dir.
pub(crate) fn validate_entity_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid conversation id".into());
    }
    Ok(())
}

fn checkpoints_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("checkpoints"))
}

fn doc_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// A missing or corrupt document reads as "no snapshots": the store is a
/// cache of the conversation, never a source of truth.
fn load_doc(path: &Path) -> CheckpointDoc {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_doc_atomic(dir: &Path, id: &str, doc: &CheckpointDoc) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create checkpoints dir: {e}"))?;
    let path = doc_path(dir, id);
    let bytes =
        serde_json::to_vec(doc).map_err(|e| format!("cannot serialize checkpoints: {e}"))?;
    let temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), &bytes).map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(&path)
        .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    Ok(())
}

/// One change of a document at a time: the automatic snapshot before a
/// compaction and a manual "Snapshot now" would each load the old document,
/// and the later write would drop the other's snapshot.
static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Loads the document, lets `change` alter it and writes it back when
/// `change` says it did. A document that cannot be read is kept beside the
/// new one instead of being replaced without a trace.
fn change_doc(
    dir: &Path,
    id: &str,
    change: impl FnOnce(&mut CheckpointDoc) -> bool,
) -> Result<CheckpointDoc, String> {
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let path = doc_path(dir, id);
    crate::commands::write_access::keep_if_unreadable::<CheckpointDoc>(&path);
    let mut doc = load_doc(&path);
    if change(&mut doc) {
        write_doc_atomic(dir, id, &doc)?;
    }
    Ok(doc)
}

fn info_of(cp: &Checkpoint) -> CheckpointInfo {
    CheckpointInfo {
        id: cp.id.clone(),
        at_ms: cp.at_ms,
        auto: cp.auto,
        message_count: cp.messages.as_array().map(|a| a.len()).unwrap_or(0),
    }
}

#[tauri::command]
pub async fn checkpoint_list(
    app: AppHandle,
    conversation_id: String,
) -> Result<Vec<CheckpointInfo>, String> {
    let id = conversation_id.clone();
    tokio::task::spawn_blocking(move || {
        validate_entity_id(&id)?;
        let dir = checkpoints_dir(&app)?;
        let doc = load_doc(&doc_path(&dir, &id));
        // Newest first for the popover.
        Ok(doc.snapshots.iter().rev().map(info_of).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn checkpoint_create(
    app: AppHandle,
    conversation_id: String,
    id: String,
    auto: bool,
    messages: serde_json::Value,
) -> Result<CheckpointInfo, String> {
    let id_arg = conversation_id.clone();
    let cp_id = id.clone();
    tokio::task::spawn_blocking(move || {
        validate_entity_id(&id_arg)?;
        validate_entity_id(&cp_id)?;
        if !messages.is_array() {
            return Err("checkpoint messages must be a JSON array".into());
        }
        let bytes = serde_json::to_vec(&messages)
            .map_err(|e| format!("cannot serialize checkpoint messages: {e}"))?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(format!(
                "checkpoint too large ({} bytes > {MAX_SNAPSHOT_BYTES} byte limit)",
                bytes.len()
            ));
        }
        let dir = checkpoints_dir(&app)?;
        let at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let doc = change_doc(&dir, &id_arg, |doc| {
            doc.snapshots.push(Checkpoint {
                id: cp_id,
                at_ms,
                auto,
                messages,
            });
            // Bounded: evict oldest first so one conversation cannot grow the
            // config dir without limit.
            if doc.snapshots.len() > MAX_SNAPSHOTS {
                let drop = doc.snapshots.len() - MAX_SNAPSHOTS;
                doc.snapshots.drain(..drop);
            }
            true
        })?;
        let cp = doc.snapshots.last().expect("just pushed");
        Ok(info_of(cp))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn checkpoint_delete(
    app: AppHandle,
    conversation_id: String,
    id: String,
) -> Result<(), String> {
    let id_arg = conversation_id.clone();
    let cp_id = id.clone();
    tokio::task::spawn_blocking(move || {
        validate_entity_id(&id_arg)?;
        validate_entity_id(&cp_id)?;
        let dir = checkpoints_dir(&app)?;
        change_doc(&dir, &id_arg, |doc| {
            let before = doc.snapshots.len();
            doc.snapshots.retain(|s| s.id != cp_id);
            doc.snapshots.len() != before
        })
        .map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Reads one snapshot's messages for the restore path. The payload stays on
/// the backend side of the wire only for this one command.
#[tauri::command]
pub async fn checkpoint_read(
    app: AppHandle,
    conversation_id: String,
    id: String,
) -> Result<serde_json::Value, String> {
    let id_arg = conversation_id.clone();
    let cp_id = id.clone();
    tokio::task::spawn_blocking(move || {
        validate_entity_id(&id_arg)?;
        validate_entity_id(&cp_id)?;
        let dir = checkpoints_dir(&app)?;
        let doc = load_doc(&doc_path(&dir, &id_arg));
        doc.snapshots
            .iter()
            .find(|s| s.id == cp_id)
            .map(|s| s.messages.clone())
            .ok_or_else(|| "checkpoint not found".to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_id_validation_rejects_path_characters() {
        assert!(validate_entity_id("550e8400-e29b-41d4-a716-446655440000").is_ok());
        assert!(validate_entity_id("a_b-c").is_ok());
        assert!(validate_entity_id("").is_err());
        assert!(validate_entity_id("../etc").is_err());
        assert!(validate_entity_id("a/b").is_err());
        assert!(validate_entity_id("a\\b").is_err());
        assert!(validate_entity_id("id with space").is_err());
    }

    #[test]
    fn doc_round_trips_and_evicts_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut doc = CheckpointDoc::default();
        for i in 0..(MAX_SNAPSHOTS + 3) {
            doc.snapshots.push(Checkpoint {
                id: format!("cp-{i}"),
                at_ms: i as u64,
                auto: false,
                messages: serde_json::json!([]),
            });
        }
        let drop = doc.snapshots.len() - MAX_SNAPSHOTS;
        doc.snapshots.drain(..drop);
        write_doc_atomic(dir.path(), "conv", &doc).unwrap();
        let loaded = load_doc(&doc_path(dir.path(), "conv"));
        assert_eq!(loaded.snapshots.len(), MAX_SNAPSHOTS);
        assert_eq!(loaded.snapshots.first().unwrap().id, "cp-3");
        assert_eq!(
            loaded.snapshots.last().unwrap().id,
            format!("cp-{}", MAX_SNAPSHOTS + 2)
        );
    }

    #[test]
    fn snapshots_taken_at_the_same_moment_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let add = |i: usize| {
            change_doc(dir.path(), "conv", |doc| {
                doc.snapshots.push(Checkpoint {
                    id: format!("cp-{i}"),
                    at_ms: i as u64,
                    auto: false,
                    messages: serde_json::json!([]),
                });
                true
            })
            .unwrap();
        };
        std::thread::scope(|scope| {
            for i in 0..8 {
                scope.spawn(move || add(i));
            }
        });
        assert_eq!(load_doc(&doc_path(dir.path(), "conv")).snapshots.len(), 8);
        // Nothing changed: nothing written.
        let doc = change_doc(dir.path(), "other", |_| false).unwrap();
        assert!(doc.snapshots.is_empty() && !doc_path(dir.path(), "other").exists());
    }

    #[test]
    fn a_damaged_doc_is_kept_beside_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(doc_path(dir.path(), "conv"), "{ not json").unwrap();
        change_doc(dir.path(), "conv", |_| true).unwrap();
        let bad = dir.path().join("conv.json.bad");
        assert_eq!(std::fs::read_to_string(bad).unwrap(), "{ not json");
    }

    #[test]
    fn corrupt_doc_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(doc_path(dir.path(), "conv"), "{ not json").unwrap();
        assert!(load_doc(&doc_path(dir.path(), "conv")).snapshots.is_empty());
        assert!(
            load_doc(&doc_path(dir.path(), "missing"))
                .snapshots
                .is_empty()
        );
    }
}
