//! Per-conversation memory documents (Phase 3e). One markdown file per
//! conversation in the config dir: the code editor opens and saves it through
//! the normal file flow (`memory_path` hands the editor the real path), while
//! the runner injects it into chat turns' system section — best-effort, like
//! skills: a read error warns and skips, never fails the turn. The doc is on
//! by default and empty until written, so cost is zero until someone fills
//! it in.

use std::io::Read as _;
use std::path::PathBuf;

use tauri::{AppHandle, Manager as _};

use super::checkpoints::validate_entity_id;

/// Injection cap: the memory rides in every chat turn's system section, so a
/// runaway doc must not eat the context window. Cuts are visible.
const MEMORY_INJECT_CAP: usize = 16 * 1024;

fn memory_file(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    validate_entity_id(id)?;
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("memory").join(format!("{id}.md")))
}

/// The editor path of a conversation's memory doc. The file is created empty
/// on demand so the editor can open it like any other file; an empty doc
/// injects nothing.
#[tauri::command]
pub async fn memory_path(app: AppHandle, conversation_id: String) -> Result<String, String> {
    let id = conversation_id.clone();
    tokio::task::spawn_blocking(move || {
        let path = memory_file(&app, &id)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create memory dir: {e}"))?;
        }
        if !path.exists() {
            std::fs::write(&path, "")
                .map_err(|e| format!("cannot create memory doc: {e}"))?;
        }
        Ok(path.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Cheap existence check for the runner's early-out: the common chat turn has
/// no memory doc (it is created on first editor open), so the turn should not
/// pay a blocking-pool hop for a stat. Microseconds against a multi-second
/// turn.
pub fn doc_exists(app: &AppHandle, conversation_id: Option<&str>) -> bool {
    let Some(id) = conversation_id else {
        return false;
    };
    match memory_file(app, id) {
        Ok(p) => p.exists(),
        Err(_) => false,
    }
}

/// The injection text for one chat turn: `None` when there is no doc, it is
/// empty, or reading it failed (a failure warns and skips — memory is an
/// add-on, the conversation must not pay for it).
pub fn load_for_turn(app: &AppHandle, conversation_id: Option<&str>) -> Option<String> {
    let id = conversation_id?;
    let path = match memory_file(app, id) {
        Ok(p) => p,
        Err(_) => return None,
    };
    // Bounded read: the cap exists because docs can grow past it, so the
    // per-turn read must not allocate the whole file. The window is the cap
    // plus the truncation marker plus a margin; anything bigger gets cut.
    let mut file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("memory: cannot read {}: {e}", path.display());
            return None;
        }
    };
    let mut buf = Vec::new();
    let mut limited = (&mut file).take((MEMORY_INJECT_CAP + 64) as u64);
    if limited.read_to_end(&mut buf).is_err() {
        log::warn!("memory: cannot read {}", path.display());
        return None;
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    if text.trim().is_empty() {
        return None;
    }
    Some(format!(
        "Conversation memory (user-curated, keep in mind for this conversation):\n{}",
        cap_for_injection(&text)
    ))
}

/// Capped copy of a memory doc for the system section; the cut is visible.
/// The cap is in BYTES (what the provider counts), cut at a char boundary so
/// a multibyte doc cannot inflate past it.
fn cap_for_injection(text: &str) -> String {
    if text.len() <= MEMORY_INJECT_CAP {
        return text.to_string();
    }
    let mut cut = MEMORY_INJECT_CAP;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut injected = text[..cut].to_string();
    injected.push_str("\n\n[memory truncated at the injection cap]");
    injected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_cuts_runaway_docs_and_marks_the_cut() {
        let long = "x".repeat(MEMORY_INJECT_CAP + 500);
        let injected = cap_for_injection(&long);
        let marker = "\n\n[memory truncated at the injection cap]";
        assert!(injected.ends_with(marker));
        // The cap is in bytes: the cut body plus the marker must fit it.
        assert!(injected.len() <= MEMORY_INJECT_CAP + marker.len());
        assert!(injected.len() >= MEMORY_INJECT_CAP);
    }

    #[test]
    fn cap_cuts_multibyte_docs_at_a_char_boundary() {
        let long = "ä".repeat(MEMORY_INJECT_CAP);
        let injected = cap_for_injection(&long);
        let marker = "\n\n[memory truncated at the injection cap]";
        assert!(injected.ends_with(marker));
        assert!(injected.len() <= MEMORY_INJECT_CAP + marker.len());
    }

    #[test]
    fn short_docs_pass_through_untouched() {
        assert_eq!(cap_for_injection("keep this"), "keep this");
    }
}