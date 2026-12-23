//! Memory documents (Phase 3e). One markdown file per project — a chat
//! outside a project keeps one of its own — in the config dir: the code editor opens and saves it through
//! the normal file flow (`memory_path` hands the editor the real path), while
//! the runner injects it into chat turns' system section — best-effort, like
//! skills: a read error warns and skips, never fails the turn. The doc is on
//! by default and empty until written, so cost is zero until someone fills
//! it in.
//!
//! Project memory (user ask 2026-12-18): what worked — how to reach a
//! machine, how to build, test or start the project — belongs to the
//! project, not to the one chat that found it out. Every chat in a project
//! reads and writes the same doc; a chat doc from before folds into its
//! project's doc on first use and is kept under `memory/merged/`.
//!
//! Phase 3f adds the write side: the `memory_note` tool lets the model append
//! timestamped bullets under a `## Model notes` heading. Append-only from the
//! model's side (it never rewrites or deletes user content; it "forgets" by
//! writing a correction note), bounded in size, no approval card.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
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

fn memory_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("memory"))
}

fn memory_file(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    validate_entity_id(id)?;
    Ok(memory_dir(app)?.join(format!("{id}.md")))
}

/// The project's doc, keyed by its root so it never lands inside the
/// project itself (no git, no sharing by accident).
fn project_file(app: &AppHandle, root: &str) -> Result<PathBuf, String> {
    Ok(memory_dir(app)?
        .join("projects")
        .join(format!("{}.md", project_key(root, cfg!(windows)))))
}

/// Stable file key of a project root: the same folder however it is spelled
/// (separator, trailing slash, and on Windows the letter case). SHA-256 of the
/// normalised root, truncated to 8 bytes (16 hex chars): a fixed, collision-
/// resistant digest, so two distinct roots cannot share a doc by hashing alike
/// (a hand-rolled 64-bit hash could). `fold_case` is set on Windows, where the
/// filesystem treats the letter case as equal.
fn project_key(root: &str, fold_case: bool) -> String {
    let mut norm = root.trim().replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    if fold_case {
        norm = norm.to_lowercase();
    }
    let digest = Sha256::digest(norm.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The doc a chat reads and writes: its project's, else its own. `None`
/// when there is neither a project nor a conversation scope.
pub fn doc_path(
    app: &AppHandle,
    conversation_id: Option<&str>,
    project_root: Option<&str>,
) -> Option<PathBuf> {
    if let Some(root) = project_root.filter(|r| !r.trim().is_empty()) {
        return project_file(app, root).ok();
    }
    memory_file(app, conversation_id?).ok()
}

/// Whether the conversation still has a doc of its own (a stat).
pub fn chat_doc_exists(app: &AppHandle, conversation_id: &str) -> bool {
    memory_file(app, conversation_id).is_ok_and(|p| p.exists())
}

/// Folds a chat's own doc into its project's doc, once: the user text is
/// added above, the notes join the project's notes, and the chat doc moves
/// to `memory/merged/` (kept, not deleted). `Ok(false)` when the chat has
/// no doc of its own.
pub fn merge_chat_into_project(
    app: &AppHandle,
    conversation_id: &str,
    root: &str,
) -> Result<bool, String> {
    let chat = memory_file(app, conversation_id)?;
    if !chat.exists() {
        return Ok(false);
    }
    let project = project_file(app, root)?;
    let parent = project
        .parent()
        .ok_or_else(|| "invalid memory path".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| format!("cannot create memory dir: {e}"))?;
    let _guard = crate::commands::fs::reserve_in_flight(vec![chat.clone(), project.clone()])?;
    let chat_text = match std::fs::read_to_string(&chat) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("cannot read memory doc: {e}")),
    };
    let project_text = match std::fs::read_to_string(&project) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read memory doc: {e}")),
    };
    let merged = merge_docs(&project_text, &chat_text);
    let temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), &merged).map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(&project)
        .map_err(|e| format!("cannot replace {}: {e}", project.display()))?;
    let kept = memory_dir(app)?.join("merged");
    std::fs::create_dir_all(&kept).map_err(|e| format!("cannot create memory dir: {e}"))?;
    let (stamp, _) = crate::commands::audit::utc_stamp();
    std::fs::rename(&chat, kept.join(format!("{conversation_id}-{stamp}.md")))
        .map_err(|e| format!("cannot move the merged chat doc: {e}"))?;
    Ok(true)
}

/// The project doc with a chat doc folded in: the chat's user text joins
/// the project's (unless it is already there), its notes join the project's
/// notes (exact repeats once), under one notes heading.
fn merge_docs(project: &str, chat: &str) -> String {
    let (project_user, project_notes) = split_doc(project);
    let (chat_user, chat_notes) = split_doc(chat);
    let mut out = project_user.trim().to_string();
    let chat_user = chat_user.trim();
    if !chat_user.is_empty() && !out.contains(chat_user) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(chat_user);
    }
    let mut notes: Vec<&str> = project_notes
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    for line in chat_notes.lines().filter(|l| !l.trim().is_empty()) {
        if !notes.contains(&line) {
            notes.push(line);
        }
    }
    if !notes.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(NOTE_HEADING);
        out.push('\n');
        for line in notes {
            out.push_str(line);
            out.push('\n');
        }
    } else if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// A doc's user part and its notes (the text after the notes heading line).
fn split_doc(text: &str) -> (&str, &str) {
    match heading_pos(text) {
        Some(pos) => {
            let after = &text[pos + NOTE_HEADING.len()..];
            let notes = after.split_once('\n').map_or("", |(_, rest)| rest);
            (&text[..pos], notes)
        }
        None => (text, ""),
    }
}

/// Folds the given chats' own docs into the project's doc and says whether
/// the project has one — the project rail asks this, so the old chat docs
/// move over as soon as their project is opened.
#[tauri::command]
pub async fn memory_project_merge(
    app: AppHandle,
    workspace: String,
    conversation_ids: Vec<String>,
) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || {
        for id in &conversation_ids {
            if let Err(e) = merge_chat_into_project(&app, id, &workspace) {
                log::warn!("memory: cannot fold chat {id} into the project: {e}");
            }
        }
        let path = project_file(&app, &workspace)?;
        Ok(std::fs::metadata(&path).is_ok_and(|m| m.len() > 0))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The editor path of the chat's memory doc — its project's, or its own
/// outside a project. The file is created empty on demand so the editor can
/// open it like any other file; an empty doc injects nothing.
#[tauri::command]
pub async fn memory_path(
    app: AppHandle,
    conversation_id: String,
    workspace: Option<String>,
) -> Result<String, String> {
    let id = conversation_id.clone();
    tokio::task::spawn_blocking(move || {
        let root = workspace.filter(|w| !w.trim().is_empty());
        if let Some(root) = root.as_deref()
            && let Err(e) = merge_chat_into_project(&app, &id, root)
        {
            log::warn!("memory: cannot fold chat {id} into the project: {e}");
        }
        let path = doc_path(&app, Some(&id), root.as_deref())
            .ok_or_else(|| "no memory doc for this chat".to_string())?;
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

/// Existence check for the delete cleanup offer: does the conversation
/// still keep a doc of its own?
fn doc_exists(app: &AppHandle, conversation_id: Option<&str>) -> bool {
    conversation_id.is_some_and(|id| chat_doc_exists(app, id))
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
pub fn load_for_turn(path: &Path, project: bool) -> Option<String> {
    let mut file = match std::fs::File::open(path) {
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
    let title = if project {
        "Project memory (what worked in this project before: reach machines, build, test \
and start it the way written here before trying anything else):"
    } else {
        "Conversation memory (user-curated, keep in mind for this conversation):"
    };
    Some(format!("{title}\n{body}"))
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
pub fn memory_note_spec(project: bool) -> ToolSpec {
    let description = if project {
        "Append one durable note to this project's memory doc, which every chat in the \
project reads first. Record what worked here, once it worked in this turn: how to reach a \
machine (the exact ssh command, user and host), how to build, test or start the project, \
paths, and pitfalls with their fix. Never record a guess, and never a password, key, token \
or other secret. Notes are timestamped bullets under a \"Model notes\" heading; you cannot \
edit or delete earlier notes — to correct one, append a new note saying what changed."
    } else {
        "Append one durable note to the user-visible memory doc for this \
conversation. Use sparingly: record facts, decisions and preferences that future turns \
of this conversation should remember. Notes are timestamped bullets under a \"Model notes\" \
heading; you cannot edit or delete earlier notes — to correct one, append a new note \
saying what changed."
    };
    ToolSpec {
        name: "memory_note".into(),
        description: description.into(),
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

/// A note must not carry a secret: the doc rides along in every turn of the
/// project, to whatever provider the chat uses.
fn refuse_secret(text: &str) -> Result<(), String> {
    if looks_like_secret(text) {
        return Err(
            "memory notes must not contain keys, tokens or other secrets; note where \
the secret lives (a file name, a setting), never the secret itself"
                .into(),
        );
    }
    Ok(())
}

/// Whether a note carries a secret itself rather than a word about one.
/// The marks are the shapes real secrets have — a key block's first line,
/// the fixed prefixes of common tokens, a value behind `password=`, a
/// password inside an address — so "the private key lies in ~/.ssh/id_box"
/// stays a note.
fn looks_like_secret(text: &str) -> bool {
    use std::sync::LazyLock;
    static SHAPES: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)-----begin",
            // Token prefixes: GitHub, Anthropic/OpenAI, GitLab, Slack, AWS,
            // Google, Hugging Face, Stripe, npm.
            r"|\bgh[pousr]_[a-z0-9]{6,}",
            r"|\bgithub_pat_",
            r"|\bsk-(?:ant|proj)-",
            r"|\bsk-[a-z0-9_-]{20,}",
            r"|\bglpat-[a-z0-9_-]{8,}",
            r"|\bxox[abprs]-[a-z0-9-]{8,}",
            r"|(?-i:\b(?:AKIA|ASIA)[A-Z0-9]{16}\b)",
            r"|(?-i:\bAIza[A-Za-z0-9_-]{30,})",
            r"|\bhf_[a-z0-9]{20,}",
            r"|\b[sr]k_live_[a-z0-9]{8,}",
            r"|\bnpm_[a-z0-9]{20,}",
            // A JSON web token.
            r"|(?-i:\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.)",
            // `password=value`, `api_key=value` and alike. A path, a
            // variable or a placeholder behind it says where the secret
            // lives and is fine.
            r#"|(?:password|passwd|pwd|secret|token|api[_-]?key)=["']?[^\s"'<$~/.\\{\[(%][^\s"']{5,}"#,
            // `scheme://user:password@host`.
            r"|://[^\s/:@]+:[^\s/@]+@",
        ))
        .expect("a fixed pattern")
    });
    // `Authorization: Bearer <value>`: a long run with a digit in it — "the
    // bearer token-from-the-keyring" is prose.
    static BEARER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\bbearer\s+([a-z0-9._~+=-]{20,})").expect("a fixed pattern")
    });
    SHAPES.is_match(text)
        || BEARER
            .captures_iter(text)
            .any(|c| c[1].bytes().any(|b| b.is_ascii_digit()))
}

/// Appends one model-written note to the chat's memory doc — its project's,
/// or its own outside a project (Phase 3f). The runner calls this from the
/// `memory_note` tool branch; every refusal comes back as the tool result to
/// the model, never as a failed turn. The write is atomic (temp + rename),
/// like the checkpoints.
pub fn append_note(path: Option<&Path>, arguments: &str) -> Result<(), String> {
    let path = path
        .ok_or_else(|| "no conversation scope for memory notes".to_string())?
        .to_path_buf();
    let text = parse_note_arguments(arguments)?;
    refuse_secret(&text)?;
    let parent = path
        .parent()
        .ok_or_else(|| "invalid memory path".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| format!("cannot create memory dir: {e}"))?;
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
    std::fs::write(temp.path(), &updated).map_err(|e| format!("cannot write temp file: {e}"))?;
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

    #[test]
    fn a_project_keeps_its_key_however_the_root_is_spelled() {
        let key = project_key("D:\\Work\\shop", true);
        assert_eq!(key, project_key("d:/work/shop/", true));
        assert_eq!(key, project_key("  D:/Work/shop//", true));
        assert_ne!(key, project_key("D:/Work/shop2", true));
        assert_eq!(key.len(), 16);
        // Without case folding (Linux, macOS) the case tells folders apart.
        assert_ne!(
            project_key("/home/a/Shop", false),
            project_key("/home/a/shop", false)
        );
    }

    #[test]
    fn a_chat_doc_folds_into_the_project_doc() {
        let project = "Build with npm run build.\n\n## Model notes\n- [2026-12-17 10:00 UTC] tests: npm test\n";
        let chat = "Answer in German.\n\n## Model notes\n- [2026-12-01 09:00 UTC] host: ssh -i ~/.ssh/id_box someone@10.0.0.5\n- [2026-12-17 10:00 UTC] tests: npm test\n";
        let merged = merge_docs(project, chat);
        assert_eq!(
            merged,
            "Build with npm run build.\n\nAnswer in German.\n\n## Model notes\n\
- [2026-12-17 10:00 UTC] tests: npm test\n\
- [2026-12-01 09:00 UTC] host: ssh -i ~/.ssh/id_box someone@10.0.0.5\n"
        );
        // Folding the same chat again changes nothing.
        assert_eq!(merge_docs(&merged, chat), merged);
    }

    #[test]
    fn a_chat_doc_starts_an_empty_project_doc() {
        assert_eq!(
            merge_docs("", "## Model notes\n- [x] one\n"),
            "## Model notes\n- [x] one\n"
        );
        assert_eq!(merge_docs("", "only user text\n"), "only user text\n");
        assert_eq!(merge_docs("", ""), "");
    }

    #[test]
    fn notes_refuse_secrets_but_take_where_they_live() {
        assert!(refuse_secret("ssh -i ~/.ssh/id_box someone@10.0.0.5 works").is_ok());
        assert!(refuse_secret("the token is in Settings > Providers").is_ok());
        assert!(refuse_secret("-----BEGIN OPENSSH PRIVATE KEY----- abc").is_err());
        assert!(refuse_secret("use ghp_abcdef123 for the api").is_err());
        assert!(refuse_secret("key sk-ant-api03-xyz").is_err());
        // Where a key lives is exactly what a note is for.
        for fine in [
            "the private key lies in ~/.ssh/id_box",
            "deploy needs the secret from the vault, see docs/deploy.md",
            "token: stored in Settings > Providers",
            "run with --password=$DB_PASSWORD from the env file",
            "api_key=<your key> goes into .env",
            "the API wants an Authorization: Bearer header from the-keyring-of-the-system",
            "clone via https://git.example.test:8443/team/repo.git",
            "commit 3f2a9c1d8e7b6a5f4e3d2c1b0a9f8e7d6c5b4a39 fixed the build",
        ] {
            assert!(refuse_secret(fine).is_ok(), "{fine}");
        }
        // Built from pieces so no scanner takes a fixture for a real key.
        let run = "Ab1Cd2Ef3Gh4Ij5Kl6Mn7Op8Qr9St0Uv";
        for secret in [
            format!("{}{}", "AKIA", "ABCDEFGHIJKLMNOP"),
            format!("{}{}", "AIza", "Sy".repeat(18)),
            format!("{}{run}", "glpat-"),
            format!("{}{run}", "xoxb-"),
            format!("{}{run}", "sk-"),
            format!("{}{}", "hf_", run.to_lowercase()),
            format!("Authorization: Bearer {run}"),
            format!("DB_PASSWORD={run}"),
            format!("{}{run}", "?token="),
            "postgres://app:s3cret-word@db.example.test/main".to_string(),
        ] {
            assert!(
                refuse_secret(&format!("use {secret} here")).is_err(),
                "{secret}"
            );
        }
    }
}
