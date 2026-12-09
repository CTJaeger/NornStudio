//! Per-conversation memory documents (Phase 3e). One markdown file per
//! conversation in the config dir: the code editor opens and saves it through
//! the normal file flow (`memory_path` hands the editor the real path), while
//! the runner injects it into chat turns' system section — best-effort, like
//! skills: a read error warns and skips, never fails the turn. The doc is on
//! by default and empty until written, so cost is zero until someone fills
//! it in.
//!
//! Phase 3f adds the write side: the `memory_note` tool lets the model append
//! timestamped bullets under a `## Model notes` heading. Append-only from the
//! model's side (it never rewrites or deletes user content; it "forgets" by
//! writing a correction note), bounded in size, no approval card.

use std::io::Read as _;
use std::path::PathBuf;

use tauri::{AppHandle, Manager as _};

use crate::providers::ToolSpec;

use super::checkpoints::validate_entity_id;

/// Injection cap: the memory rides in every chat turn's system section, so a
/// runaway doc must not eat the context window. Cuts are visible.
const MEMORY_INJECT_CAP: usize = 16 * 1024;

/// Heading under which the model's notes live. Everything above it is
/// user-written; the model only ever appends below it.
const NOTE_HEADING: &str = "## Model notes";

/// Hard size bound on the doc: past this, model appends are refused until
/// the user trims it in the editor. The injection cap cuts far smaller
/// anyway — this bounds the FILE, not the injection.
const MAX_NOTE_DOC_BYTES: usize = 256 * 1024;

/// One note is a bullet, not an essay.
const MAX_NOTE_CHARS: usize = 2000;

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
        // create_new, not exists-then-write: a model note landing between
        // the check and the write must not be truncated by an empty file.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("cannot create memory doc: {e}")),
        }
        Ok(path.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whether the conversation's memory doc exists on disk — the conversation
/// delete's cleanup offer asks this before proposing a removal.
#[tauri::command]
pub fn memory_doc_exists(app: AppHandle, conversation_id: String) -> bool {
    doc_exists(&app, Some(&conversation_id))
}

/// Removes the conversation's memory doc (idempotent: a missing doc already
/// IS the desired end state). Used by the conversation-delete cleanup offer.
#[tauri::command]
pub async fn memory_delete(app: AppHandle, conversation_id: String) -> Result<(), String> {
    let id = conversation_id.clone();
    tokio::task::spawn_blocking(move || {
        let path = memory_file(&app, &id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot delete memory doc: {e}")),
        }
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
///
/// The read is bounded at the append cap: docs the model can still write to
/// (≤ the cap) are read whole, so heading detection is exact wherever the
/// notes start — a windowed head/tail read would miss a heading in the gap
/// between the windows and inject head-only, hiding the newest notes. A doc
/// past the cap is already in "trim it in the editor" territory: only its
/// first budget bytes are read, and it injects head-only.
pub fn load_for_turn(app: &AppHandle, conversation_id: Option<&str>) -> Option<String> {
    let id = conversation_id?;
    let path = match memory_file(app, id) {
        Ok(p) => p,
        Err(_) => return None,
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("memory: cannot read {}: {e}", path.display());
            return None;
        }
    };
    let budget = (MAX_NOTE_DOC_BYTES + 64) as u64;
    let mut buf = Vec::new();
    if (&mut file).take(budget).read_to_end(&mut buf).is_err() {
        log::warn!("memory: cannot read {}", path.display());
        return None;
    }
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf).into_owned();
    let body = inject_body(&text, size > budget)?;
    Some(format!(
        "Conversation memory (user-curated, keep in mind for this conversation):\n{}",
        body
    ))
}

/// Pure injection body: the capped copy of a memory doc. `truncated` means
/// the read stopped at the budget — the doc is past the append cap, so it
/// injects head-only without hunting for the notes heading. Split out of
/// `load_for_turn` so the branch logic is unit-testable without an
/// `AppHandle`.
fn inject_body(text: &str, truncated: bool) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    if !truncated
        && text.len() > MEMORY_INJECT_CAP
        && let Some(pos) = heading_pos(text)
    {
        return Some(cap_two_sided(text, pos));
    }
    Some(cap_head_only(text))
}

/// Position of the notes heading at the start of a line, if any. A plain
/// substring match would hit "### Model notes" or prose that merely mentions
/// the heading; the notes region only starts where a line begins with it.
fn heading_pos(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = text[from..].find(NOTE_HEADING) {
        let pos = from + rel;
        if pos == 0 || text.as_bytes()[pos - 1] == b'\n' {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

/// Head-only cut (Phase 3e behaviour): the first cap bytes at a char
/// boundary, a visible marker after. The cap is in BYTES (what the provider
/// counts), cut at a char boundary so a multibyte doc cannot inflate past it.
fn cap_head_only(text: &str) -> String {
    if text.len() <= MEMORY_INJECT_CAP {
        return text.to_string();
    }
    let mut injected = cut_head_bytes(text, MEMORY_INJECT_CAP).to_string();
    injected.push_str("\n\n[memory truncated at the injection cap]");
    injected
}

/// Two-sided cut for docs with model notes (Phase 3f): the head (user
/// content before `heading_pos`) and the tail (newest notes — corrections
/// arrive as new notes, so the tail matters as much as the head) each get
/// half the cap; the dropped middle is marked. Both cuts land on char
/// boundaries.
fn cap_two_sided(text: &str, heading_pos: usize) -> String {
    let half = MEMORY_INJECT_CAP / 2;
    let head_cut = cut_head_bytes(&text[..heading_pos], half);
    let tail_cut = cut_tail_bytes(&text[heading_pos..], half);
    if head_cut.trim().is_empty() {
        return tail_cut.to_string();
    }
    format!(
        "{}\n\n[memory middle omitted — the full doc is in the editor]\n\n{}",
        head_cut.trim_end(),
        tail_cut
    )
}

/// First `cap` bytes of `text`, walked back to a char boundary.
fn cut_head_bytes(text: &str, cap: usize) -> &str {
    let mut cut = cap.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

/// Last `cap` bytes of `text`, walked forward to a char boundary.
fn cut_tail_bytes(text: &str, cap: usize) -> &str {
    if text.len() <= cap {
        return text;
    }
    let mut start = text.len() - cap;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The tool spec for model-written memory notes (Phase 3f). The description
/// tells the model WHEN to use it — sparingly, for durable facts — so the
/// doc does not fill with trivia, and states the append-only contract.
pub fn memory_note_spec() -> ToolSpec {
    ToolSpec {
        name: "memory_note".into(),
        description: "Append one durable note to the user-visible memory doc for this \
conversation. Use sparingly: record facts, decisions and preferences that future turns \
of this conversation should remember. Notes are timestamped bullets under a \"Model notes\" \
heading; you cannot edit or delete earlier notes — to correct one, append a new note \
saying what changed."
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "One note: a single fact or short instruction (max 2000 chars)."
                }
            },
            "required": ["text"]
        }),
    }
}

/// The new doc for one note: existing content, then one bullet under the
/// model-notes heading. Pure so the append-only rules (heading once, bounds,
/// newline folding) are unit-testable without a filesystem.
fn build_note(existing: &str, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("memory note must not be empty".into());
    }
    if text.chars().count() > MAX_NOTE_CHARS {
        return Err(format!(
            "memory note is {} chars; the limit is {MAX_NOTE_CHARS}",
            text.chars().count()
        ));
    }
    if existing.len() > MAX_NOTE_DOC_BYTES {
        return Err(format!(
            "memory doc is already {} bytes (cap {MAX_NOTE_DOC_BYTES}); trim it in the editor first",
            existing.len()
        ));
    }
    let (_, header) = crate::commands::audit::utc_stamp();
    // One bullet per note: fold newlines so the doc stays line-addressable
    // and one call cannot smuggle in a whole section.
    let folded = text.replace('\n', " ");
    let mut out = String::with_capacity(existing.len() + folded.len() + 96);
    let base = existing.trim_end();
    if base.is_empty() {
        out.push_str(NOTE_HEADING);
        out.push('\n');
    } else {
        out.push_str(base);
        out.push('\n');
        if heading_pos(existing).is_none() {
            out.push('\n');
            out.push_str(NOTE_HEADING);
            out.push('\n');
        }
    }
    out.push_str("- [");
    out.push_str(&header);
    out.push_str("] ");
    out.push_str(&folded);
    out.push('\n');
    Ok(out)
}

/// Pure argument parse for the `memory_note` tool call: the model's
/// `{ "text": ... }` object, validated. Split out so the refusals are
/// unit-testable without a filesystem.
fn parse_note_arguments(arguments: &str) -> Result<String, String> {
    let parsed: serde_json::Value = serde_json::from_str(arguments)
        .map_err(|e| format!("invalid arguments: {e} — expected a JSON object with \"text\""))?;
    parsed
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::to_string)
        .ok_or_else(|| "arguments need a \"text\" string".to_string())
}

/// Appends one model-written note to the conversation's memory doc
/// (Phase 3f). The runner calls this from the `memory_note` tool branch;
/// every refusal comes back as the tool result to the model, never as a
/// failed turn. The write is atomic (temp + rename), like the checkpoints.
pub fn append_note(
    app: &AppHandle,
    conversation_id: Option<&str>,
    arguments: &str,
) -> Result<(), String> {
    let id = conversation_id.ok_or_else(|| "no conversation scope for memory notes".to_string())?;
    let text = parse_note_arguments(arguments)?;
    let path = memory_file(app, id)?;
    let parent = path
        .parent()
        .ok_or_else(|| "invalid memory path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create memory dir: {e}"))?;
    // The doc has two writers — the editor save and the model — so the whole
    // read-build-rename span holds the same in-flight reservation the save
    // path takes: an append and a save (or a second append from another
    // turn) cannot interleave into a lost update. The loser of the race gets
    // the refusal, which flows back to the model as the tool result.
    let _guard = crate::commands::fs::reserve_in_flight(vec![path.clone()])?;
    // Size gate BEFORE the read: a doc the user let grow past the cap must
    // not be read into memory just to be refused.
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > MAX_NOTE_DOC_BYTES as u64
    {
        return Err(format!(
            "memory doc is already {} bytes (cap {MAX_NOTE_DOC_BYTES}); trim it in the editor first",
            meta.len()
        ));
    }
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read memory doc: {e}")),
    };
    let updated = build_note(&existing, &text)?;
    let temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), &updated)
        .map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(&path)
        .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_cap_cuts_runaway_docs_and_marks_the_cut() {
        let long = "x".repeat(MEMORY_INJECT_CAP + 500);
        let injected = cap_head_only(&long);
        let marker = "\n\n[memory truncated at the injection cap]";
        assert!(injected.ends_with(marker));
        // The cap is in bytes: the cut body plus the marker must fit it.
        assert!(injected.len() <= MEMORY_INJECT_CAP + marker.len());
        assert!(injected.len() >= MEMORY_INJECT_CAP);
    }

    #[test]
    fn head_cap_cuts_multibyte_docs_at_a_char_boundary() {
        let long = "ä".repeat(MEMORY_INJECT_CAP);
        let injected = cap_head_only(&long);
        let marker = "\n\n[memory truncated at the injection cap]";
        assert!(injected.ends_with(marker));
        assert!(injected.len() <= MEMORY_INJECT_CAP + marker.len());
    }

    #[test]
    fn short_docs_pass_through_untouched() {
        assert_eq!(cap_head_only("keep this"), "keep this");
    }

    #[test]
    fn two_sided_cap_keeps_head_and_newest_tail_with_a_marker() {
        let head = "user facts\n".repeat(4000); // ~40 KiB of user content
        let notes = "## Model notes\n- newest note one\n- newest note two\n";
        let text = format!("{head}{notes}");
        let pos = heading_pos(&text).unwrap();
        let injected = cap_two_sided(&text, pos);
        assert!(injected.starts_with("user facts"));
        assert!(injected.contains("[memory middle omitted"));
        assert!(injected.ends_with("- newest note two\n"));
        // Both halves fit the cap: body <= cap, marker on top (same
        // convention as the head-only cut).
        assert!(injected.len() <= MEMORY_INJECT_CAP + 128);
    }

    #[test]
    fn two_sided_cap_handles_a_multibyte_seam() {
        let head = "ä".repeat(MEMORY_INJECT_CAP);
        let notes = "## Model notes\n- ä".repeat(3000);
        let text = format!("{head}\n{notes}");
        let pos = heading_pos(&text).unwrap();
        let injected = cap_two_sided(&text, pos);
        assert!(injected.contains("[memory middle omitted"));
        assert!(injected.ends_with("- ä"));
    }

    #[test]
    fn two_sided_cap_without_user_content_injects_only_the_tail() {
        let text = "## Model notes\n- only notes here\n";
        let injected = cap_two_sided(text, 0);
        assert_eq!(injected, text);
    }

    #[test]
    fn heading_pos_requires_a_line_start() {
        assert_eq!(heading_pos("## Model notes\n- x"), Some(0));
        assert_eq!(heading_pos("user\n## Model notes\n- x"), Some(5));
        // "###" and prose mentions must not match: the notes region only
        // starts where a line begins with the exact heading.
        assert_eq!(heading_pos("### Model notes\n- x"), None);
        assert_eq!(heading_pos("prose ## Model notes here"), None);
        assert_eq!(heading_pos("no notes at all"), None);
    }

    #[test]
    fn inject_body_finds_a_heading_beyond_both_windows() {
        // W1 regression: user content past the old head window AND notes
        // past the old tail window must still produce the two-sided cut —
        // the newest notes are the point of the tail.
        let head = "u".repeat(20 * 1024);
        let notes = format!("{NOTE_HEADING}\n") + &"- newest correction\n".repeat(600);
        let text = format!("{head}\n{notes}");
        let body = inject_body(&text, false).unwrap();
        assert!(body.starts_with("uuu"));
        assert!(body.contains("[memory middle omitted"));
        assert!(body.contains("- newest correction"));
        assert!(body.len() <= MEMORY_INJECT_CAP + 128);
    }

    #[test]
    fn inject_body_without_a_heading_cuts_head_only() {
        let long = "x".repeat(MEMORY_INJECT_CAP + 500);
        let body = inject_body(&long, false).unwrap();
        assert!(body.ends_with("[memory truncated at the injection cap]"));
    }

    #[test]
    fn inject_body_truncated_docs_go_head_only_without_hunting_notes() {
        let text = format!("{}{NOTE_HEADING}\n- note\n", "x".repeat(MAX_NOTE_DOC_BYTES));
        let body = inject_body(&text, true).unwrap();
        assert!(body.ends_with("[memory truncated at the injection cap]"));
    }

    #[test]
    fn inject_body_empty_docs_inject_nothing() {
        assert_eq!(inject_body("", false), None);
        assert_eq!(inject_body("   \n ", false), None);
    }

    #[test]
    fn inject_body_short_docs_pass_through() {
        assert_eq!(inject_body("keep this", false).unwrap(), "keep this");
    }

    #[test]
    fn parse_note_arguments_validates_the_tool_call() {
        assert_eq!(
            parse_note_arguments(r#"{"text": "a fact"}"#).unwrap(),
            "a fact"
        );
        assert!(parse_note_arguments("not json").is_err());
        assert!(parse_note_arguments("{}").is_err());
        assert!(parse_note_arguments(r#"{"text": 42}"#).is_err());
        assert!(parse_note_arguments(r#"{"text": null}"#).is_err());
    }

    #[test]
    fn build_note_ignores_a_heading_lookalike_in_user_content() {
        let existing = "### Model notes\nuser wrote this\n";
        let out = build_note(existing, "a note").unwrap();
        // The lookalike does not suppress the real heading.
        assert_eq!(out.matches("\n## Model notes\n").count(), 1);
        assert!(out.ends_with("a note\n"));
    }

    #[test]
    fn tail_cut_walks_to_a_char_boundary() {
        // 100 ASCII bytes then 10 "äö" pairs (4 bytes each): a cut 17 bytes
        // from the end lands inside an "ö" and must walk forward to the
        // next "ä".
        let mut text = "a".repeat(100);
        text.push_str(&"äö".repeat(10));
        let cut = cut_tail_bytes(&text, 17);
        assert!(text.ends_with(cut));
        assert!(cut.len() <= 17 + 2);
        assert!(cut.starts_with('ä'));
    }

    #[test]
    fn build_note_starts_the_heading_on_an_empty_doc() {
        let out = build_note("", "the project uses git2").unwrap();
        // Shape checks instead of an exact stamp: heading first, one bullet.
        assert!(out.starts_with("## Model notes\n- ["));
        assert!(out.ends_with("the project uses git2\n"));
        assert_eq!(out.matches("## Model notes").count(), 1);
    }

    #[test]
    fn build_note_adds_the_heading_once_and_keeps_user_content() {
        let existing = "user wrote this first\n";
        let first = build_note(existing, "note one").unwrap();
        assert!(first.starts_with("user wrote this first\n"));
        assert_eq!(first.matches("## Model notes").count(), 1);
        let second = build_note(&first, "note two").unwrap();
        // The heading is not duplicated, bullets stay contiguous, and the
        // first note survives (append-only).
        assert_eq!(second.matches("## Model notes").count(), 1);
        assert!(second.contains("- [") && second.matches("- [").count() >= 2);
        assert!(second.contains("note one"));
        assert!(second.ends_with("note two\n"));
        assert!(second.contains("note one\n- ["));
    }

    #[test]
    fn build_note_folds_newlines_into_one_bullet() {
        let out = build_note("", "line one\nline two\nline three").unwrap();
        let bullet = out.lines().last().unwrap();
        assert!(bullet.starts_with("- ["));
        assert!(bullet.ends_with("line one line two line three"));
        assert_eq!(out.lines().count(), 2); // heading + one bullet
    }

    #[test]
    fn build_note_refuses_empty_overlong_and_full_docs() {
        assert!(build_note("", "   ").is_err());
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        assert!(build_note("", &long).is_err());
        assert!(build_note("", &"x".repeat(MAX_NOTE_CHARS)).is_ok());
        let full = "f".repeat(MAX_NOTE_DOC_BYTES + 1);
        assert!(build_note(&full, "note").is_err());
    }

    #[test]
    fn build_note_trims_surrounding_whitespace_of_the_note() {
        let out = build_note("", "  spaced note  ").unwrap();
        assert!(out.ends_with("] spaced note\n"));
    }
}