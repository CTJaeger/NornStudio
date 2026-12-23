//! Chat streaming commands: dispatch into the provider bus, emit events to
//! the frontend, and enforce the local-slot concurrency governor.
//!
//! Governor rule: when a backend reports (or the
//! user configures) its parallel-slot capacity, Norn Studio uses at most 75% of
//! it for our own streams, leaving headroom for other processes on the same
//! machine (typical for local LLM servers like the gx10 box).
//!
//! Secrets are fetched here from the key store (commands/keys.rs) inside Rust;
//! the frontend never handles raw API keys in chat payloads.

use tauri::State;

use crate::commands::agents::AgentState;
use crate::commands::keys;
use crate::commands::rules::ChatRulesRequest;
use crate::commands::runner::{self, ApprovalDecision, ChatState, ChatStatus};
use crate::providers::{self, ChatMessage, ProviderConfig};

/// Phase 1g attachment caps, in DECODED bytes. The base64 length ceiling is
/// derived from these (4/3 of the byte cap, rounded up to whole quadruples),
/// so one constant pair drives both the per-attachment and the per-turn
/// budget. 8 MiB matches the composer's image cap; the per-turn total keeps
/// a burst of attachments from booking more request memory than the largest
/// single provider payload we support.
const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_TURN_ATTACHMENT_BYTES: usize = 24 * 1024 * 1024;

fn max_base64_len(byte_cap: usize) -> usize {
    (byte_cap / 3 + 1) * 4
}

/// The mime allowlist: the exact image types every supported wire shape
/// accepts, PDF (Anthropic only — routed by kind below), and text-ish types
/// that ride as fenced text blocks everywhere. Deliberately concrete:
/// `image/*` would let SVG through (scriptable, and no provider wire shape
/// accepts it), and an open `text/*`... is fine — text is text on every bus.
fn attachment_mime_allowed(mime: &str) -> bool {
    matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/webp"
            | "image/gif"
            | "application/pdf"
            | "application/json"
    ) || mime.starts_with("text/")
}

/// Validates every attachment riding the turn BEFORE the governor slot is
/// booked (a rejected turn must not cost capacity) and before any provider
/// sees them. Fails loudly with a payload-free message: size, mime, kind/
/// mime consistency, vision support for images, PDF routing to Anthropic,
/// and the presence of a payload. Error strings name the file, never carry
/// its content.
fn validate_attachments(messages: &[ChatMessage], config: &ProviderConfig) -> Result<(), String> {
    // Only the turn being sent (the LAST message) is gated against the current
    // provider. History attachments are the user's earlier choices under
    // whatever model was active then; re-gating them here dead-ends a
    // conversation the moment the user switches models — a screenshot attached
    // under a vision model would block every later send under a text-only one
    // — and lets resent history payloads eat the per-turn budget. The frontend
    // strips history attachments the current provider cannot accept before they
    // reach the wire, so stale ones never hit a rejecting (or 500-ing) server.
    let last_index = messages.len().checked_sub(1);
    let mut turn_bytes: usize = 0;
    for (idx, m) in messages.iter().enumerate() {
        let Some(atts) = m.attachments.as_deref() else {
            continue;
        };
        let current_turn = Some(idx) == last_index;
        for a in atts {
            if a.kind != "image" && a.kind != "file" {
                return Err(format!(
                    "attachment `{}`: unknown kind `{}`",
                    a.name, a.kind
                ));
            }
            if !attachment_mime_allowed(&a.mime) {
                return Err(format!(
                    "attachment `{}`: file type {} is not supported",
                    a.name, a.mime
                ));
            }
            // Kind and mime must agree: an "image" that is not an image (or
            // vice versa) means the composer and the wire disagree about what
            // is being sent — refuse instead of guessing.
            let mime_is_image = a.mime.starts_with("image/");
            if (a.kind == "image") != mime_is_image {
                return Err(format!(
                    "attachment `{}`: kind `{}` does not match its file type {}",
                    a.name, a.kind, a.mime
                ));
            }
            let data = a.data.as_deref().ok_or_else(|| {
                format!(
                    "attachment `{}`: no payload stored for this session",
                    a.name
                )
            })?;
            if data.len() > max_base64_len(MAX_ATTACHMENT_BYTES) {
                return Err(format!(
                    "attachment `{}`: too large (limit {} MiB)",
                    a.name,
                    MAX_ATTACHMENT_BYTES / (1024 * 1024)
                ));
            }
            // Provider-dependent gates and the turn budget apply to the turn
            // being sent only (see the note above).
            if !current_turn {
                continue;
            }
            turn_bytes += data.len() * 3 / 4;
            if mime_is_image && !providers::config_supports_vision(config) {
                return Err(format!(
                    "model `{}` does not accept images — attach one via the provider's image setting, or pick a vision model",
                    config.model
                ));
            }
            if a.mime == "application/pdf" && config.kind != providers::ProviderKind::Anthropic {
                return Err(format!(
                    "PDF attachments need an Anthropic provider this phase (`{}` is {})",
                    config.name,
                    match config.kind {
                        providers::ProviderKind::OpenAiCompat => "OpenAI-compatible",
                        providers::ProviderKind::Anthropic => "Anthropic",
                        providers::ProviderKind::Gemini => "Gemini",
                    }
                ));
            }
        }
    }
    if turn_bytes > MAX_TURN_ATTACHMENT_BYTES {
        return Err(format!(
            "attachments in one turn are too large in total (limit {} MiB)",
            MAX_TURN_ATTACHMENT_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Streams a chat turn. Emits `chat://<channel>` events:
/// `{type:"delta",text}` per token, `{type:"done",usage}`, `{type:"failed",message}`,
/// and while a workspace is open `{type:"tool_call"}`/`{type:"tool_result"}`
/// around every workspace file tool the model requests.
///
/// `rules` (Phase 1e) selects the rule scopes to assemble into the system
/// section for this turn; loading happens here — inside Rust — so rule files
/// are only ever read from the configured scopes (global config dir, the
/// opened workspace root), never from arbitrary frontend-supplied paths.
///
/// Skills (Phase 1c) are explicit: `skill_names` carries the `/name` tokens
/// the user typed in the composer; the invoked documents are assembled from
/// their own registry (config dir) and appended after the rules section. A
/// turn without names pays no skill I/O at all.
///
/// `workspace_root` enables the workspace file tools (read/write/list inside
/// the opened folder); `web_tools` (Phase 1d) enables the web_search/web_fetch
/// tools regardless of the workspace; `exec_tools` (Phase 1f) enables
/// run_command, whose cwd is the workspace root when one is open and the
/// user's home otherwise — the approval card shows the exact cwd per command.
/// All feed the same tool loop; Gemini has no tool wire shape yet, so it
/// always answers in plain text. `web_tools` and `exec_tools` fail CLOSED: the
/// frontend computes the policy (per-conversation toggle + settings opt-out,
/// default on) and sends it explicitly — an absent flag means the tool surface
/// is off, never "guess the user's intent". `exec_scope` is the conversation
/// id the "always allow" set is keyed by (a stream channel is per-send, so
/// keying on it would only suppress prompts within one turn).
// `auto_approve` (per-conversation approval mode) skips the approval cards
// for write_file when on; it fails CLOSED like the tool flags
// — absent means ask.
// `local_tools` carries the Tools page's endpoint list for the system note
// and the generate_image surface; absent = nothing known.
// `ui_language` carries the resolved interface language ('en'/'de') as the
// fallback reply language; the runner whitelist-checks it.
// Each parameter IS one field of the IPC wire contract — grouping them would
// change what the frontend sends.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn chat_stream(
    app: tauri::AppHandle,
    state: State<'_, ChatState>,
    agents: State<'_, AgentState>,
    channel: String,
    config: ProviderConfig,
    messages: Vec<ChatMessage>,
    rules: Option<ChatRulesRequest>,
    workspace_root: Option<String>,
    skill_names: Option<Vec<String>>,
    web_tools: Option<bool>,
    exec_tools: Option<bool>,
    exec_scope: Option<String>,
    auto_approve: Option<bool>,
    command_auto: Option<bool>,
    local_tools: Option<Vec<runner::LocalToolEndpoint>>,
    ui_language: Option<String>,
    answer_symbols: Option<bool>,
    ssh_targets: Option<bool>,
) -> Result<(), String> {
    let agents = agents.inner().clone();

    // Attachment boundary (Phase 1g): validate BEFORE the governor slot is
    // booked — a rejected turn must not cost capacity, and nothing reaches a
    // provider that the caps/mime/vision checks would have refused.
    validate_attachments(&messages, &config)?;

    // The turn itself lives in runner.rs (Phase 3b stage 2): governor,
    // approval parking, tool loop, registry and exit paths in one place, so
    // workflows can reuse the exact same machinery.
    runner::start_turn(
        app,
        &state,
        agents,
        channel,
        runner::TurnRequest {
            // label reads config.model before config moves into the request.
            kind: "chat".into(),
            label: config.model.clone(),
            config,
            messages,
            rules,
            workspace_root,
            skill_names,
            web_tools,
            exec_tools,
            exec_scope,
            auto_approve: auto_approve.unwrap_or(false),
            command_auto: command_auto.unwrap_or(false),
            report_finding: false,
            local_tools,
            ui_language,
            answer_symbols: answer_symbols.unwrap_or(true),
            ssh_targets: ssh_targets.unwrap_or(true),
        },
    )?;
    Ok(())
}

/// What the user typed with a denial, as one short line for the model.
fn denial_reason(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}

/// Delivers the user's answer to a parked command approval. `always` also
/// remembers the exact argv for this conversation (the Rust side knows the
/// argv — the frontend never echoes it back).
#[tauri::command]
pub fn chat_tool_decision(
    state: State<'_, ChatState>,
    id: String,
    decision: ApprovalDecision,
    reason: Option<String>,
) -> Result<(), String> {
    let entry = state
        .approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(&id);
    match entry {
        Some(runner::Parked::Command { tx, .. }) => {
            let _ = tx.send((decision, denial_reason(reason.as_deref().unwrap_or(""))));
            Ok(())
        }
        Some(runner::Parked::Question { .. }) => {
            Err("that id parks a question — answer it with chat_question_answer".to_string())
        }
        None => {
            Err("no such pending approval (already answered, or its turn has ended)".to_string())
        }
    }
}

/// Delivers the user's answer to a parked ask_user question: the chosen
/// option's text or free text typed into the "other" line. The runner feeds
/// it back to the model as the tool result.
#[tauri::command]
pub fn chat_question_answer(
    state: State<'_, ChatState>,
    id: String,
    answer: String,
) -> Result<(), String> {
    let entry = state
        .approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(&id);
    match entry {
        Some(runner::Parked::Question { tx }) => {
            let _ = tx.send(answer);
            Ok(())
        }
        Some(runner::Parked::Command { .. }) => Err("that id parks a command approval".to_string()),
        None => {
            Err("no such pending question (already answered, or its turn has ended)".to_string())
        }
    }
}

/// Aborts a running stream; the frontend shows the partial text as final.
#[tauri::command]
pub fn chat_cancel(
    app: tauri::AppHandle,
    state: State<'_, ChatState>,
    agents: State<'_, AgentState>,
    channel: String,
) -> Result<(), String> {
    runner::cancel_turn(&app, &state, agents.inner(), &channel).map(|_| ())
}

/// A message typed while a turn runs: it joins the running turn at the next
/// round boundary (the frontend still queues it as the fallback when the turn
/// ends first, so nothing is dropped either way).
#[tauri::command]
pub fn chat_inject(channel: String, text: String) {
    runner::midturn_inject(&channel, text);
}

/// Current slot usage + governor cap for one provider (status strip).
#[tauri::command]
pub fn chat_status(state: State<'_, ChatState>, config: ProviderConfig) -> ChatStatus {
    let inflight = state
        .inflight
        .lock()
        .map(|m| m.get(&config.id).copied().unwrap_or(0))
        .unwrap_or(0);
    ChatStatus {
        slots_total: config.slots_total,
        inflight,
        governor_cap: runner::governor_cap(config.slots_total),
    }
}

/// Lists models for a provider, reading its secret from the key store.
#[tauri::command]
pub async fn provider_models_with_key(
    app: tauri::AppHandle,
    config: ProviderConfig,
) -> Result<Vec<String>, String> {
    let api_key = keys::read_secret(&app, &config.id).await?;
    providers::list_models(&config, api_key.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Attachment;

    fn config(
        kind: providers::ProviderKind,
        model: &str,
        override_: Option<bool>,
    ) -> ProviderConfig {
        ProviderConfig {
            id: "p".into(),
            name: "Test".into(),
            kind,
            model: model.into(),
            base_url: None,
            slots_total: None,
            instructions: None,
            context_window: None,
            context_window_model: None,
            vision_override: override_,
        }
    }

    fn att(kind: &str, mime: &str, data: Option<&str>) -> Attachment {
        Attachment {
            kind: kind.into(),
            name: "f".into(),
            mime: mime.into(),
            data: data.map(Into::into),
        }
    }

    fn turn(atts: Vec<Attachment>) -> Vec<ChatMessage> {
        vec![ChatMessage {
            role: "user".into(),
            content: "look".into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: Some(atts),
        }]
    }

    #[test]
    fn a_plain_image_turn_passes_on_a_vision_model() {
        let cfg = config(providers::ProviderKind::OpenAiCompat, "qwen4-vl", None);
        let msgs = turn(vec![att("image", "image/png", Some("aGVsbG8="))]);
        assert!(validate_attachments(&msgs, &cfg).is_ok());
    }

    #[test]
    fn images_need_vision_support_unless_overridden() {
        let cfg = config(providers::ProviderKind::OpenAiCompat, "llama3.1", None);
        let msgs = turn(vec![att("image", "image/png", Some("aGVsbG8="))]);
        let err = validate_attachments(&msgs, &cfg).unwrap_err();
        assert!(err.contains("does not accept images"), "{err}");
        // The override flips the same turn to accepted.
        let forced = config(
            providers::ProviderKind::OpenAiCompat,
            "llama3.1",
            Some(true),
        );
        assert!(validate_attachments(&msgs, &forced).is_ok());
    }

    #[test]
    fn pdfs_route_to_anthropic_only() {
        let claude = config(
            providers::ProviderKind::Anthropic,
            "claude-sonnet-5-5",
            None,
        );
        let ok = turn(vec![att("file", "application/pdf", Some("aGk="))]);
        assert!(validate_attachments(&ok, &claude).is_ok());
        let llama = config(providers::ProviderKind::OpenAiCompat, "llama3.1", None);
        let err = validate_attachments(&ok, &llama).unwrap_err();
        assert!(err.contains("Anthropic"), "{err}");
    }

    #[test]
    fn mime_kind_and_payload_are_enforced() {
        let cfg = config(
            providers::ProviderKind::Anthropic,
            "claude-sonnet-5-5",
            None,
        );
        // SVG is scriptable and no wire shape accepts it: refused.
        let svg = turn(vec![att("image", "image/svg+xml", Some("aGk="))]);
        assert!(validate_attachments(&svg, &cfg).is_err());
        // Kind and mime must agree.
        let mismatch = turn(vec![att("image", "text/plain", Some("aGk="))]);
        assert!(validate_attachments(&mismatch, &cfg).is_err());
        // A payload-less placeholder must fail loudly, never vanish.
        let empty = turn(vec![att("image", "image/png", None)]);
        let err = validate_attachments(&empty, &cfg).unwrap_err();
        assert!(err.contains("no payload"), "{err}");
        // Unknown kind refused.
        let weird = turn(vec![att("video", "image/png", Some("aGk="))]);
        assert!(validate_attachments(&weird, &cfg).is_err());
    }

    #[test]
    fn oversized_attachments_are_refused_before_any_provider_sees_them() {
        let cfg = config(
            providers::ProviderKind::Anthropic,
            "claude-sonnet-5-5",
            None,
        );
        // One base64 char ≈ 0.75 bytes; past the cap the turn is refused.
        let big = "A".repeat(max_base64_len(MAX_ATTACHMENT_BYTES) + 1);
        let msgs = turn(vec![att("image", "image/png", Some(&big))]);
        let err = validate_attachments(&msgs, &cfg).unwrap_err();
        assert!(err.contains("too large"), "{err}");
        // The per-turn budget bounds the TOTAL across attachments too: four
        // pieces each under the per-attachment cap (7 MiB < 8 MiB) still sum
        // past 24 MiB, and the sum — not any single piece — is refused.
        let piece = "A".repeat(max_base64_len(7 * 1024 * 1024));
        let four = turn(vec![
            att("image", "image/png", Some(&piece)),
            att("image", "image/png", Some(&piece)),
            att("image", "image/png", Some(&piece)),
            att("image", "image/png", Some(&piece)),
        ]);
        let err = validate_attachments(&four, &cfg).unwrap_err();
        assert!(err.contains("total"), "{err}");
    }

    fn msg(role: &str, content: &str, atts: Option<Vec<Attachment>>) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            tool_call_id: None,
            attachments: atts,
        }
    }

    #[test]
    fn history_attachments_are_not_regated_against_the_current_model() {
        // A screenshot was attached under a vision model; the user then switched
        // to a text-only model and sends a plain-text turn. The stale image sits
        // in HISTORY (not the last message), so it must not be re-validated
        // against the new model — that would dead-end the conversation.
        let cfg = config(providers::ProviderKind::OpenAiCompat, "llama3.1", None);
        let msgs = vec![
            msg(
                "user",
                "what is this?",
                Some(vec![att("image", "image/png", Some("aGVsbG8="))]),
            ),
            msg("assistant", "a cat", None),
            msg("user", "thanks", None),
        ];
        assert!(validate_attachments(&msgs, &cfg).is_ok());
    }

    #[test]
    fn the_turn_budget_counts_only_the_current_turn() {
        // History attachments are re-sent with every turn. The per-turn total
        // must bound only the turn being sent (the last message), not the
        // re-sent history — otherwise an attachment-heavy conversation would
        // eventually reject every send, compaction included.
        let cfg = config(
            providers::ProviderKind::Anthropic,
            "claude-sonnet-5-5",
            None,
        );
        // Four ~7 MiB history images (each under the 8 MiB per-attachment cap)
        // sum past 24 MiB; only the small NEW turn is counted, so it passes.
        let big = "A".repeat(max_base64_len(7 * 1024 * 1024));
        let msgs = vec![
            msg(
                "user",
                "old",
                Some(vec![
                    att("image", "image/png", Some(&big)),
                    att("image", "image/png", Some(&big)),
                    att("image", "image/png", Some(&big)),
                    att("image", "image/png", Some(&big)),
                ]),
            ),
            msg("assistant", "old answer", None),
            msg(
                "user",
                "new",
                Some(vec![att("image", "image/png", Some("aGVsbG8="))]),
            ),
        ];
        assert!(validate_attachments(&msgs, &cfg).is_ok());
    }
}
