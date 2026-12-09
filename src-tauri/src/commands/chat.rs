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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{Emitter, State};
use tokio::sync::oneshot;

use crate::commands::agents::{self, AgentState, AgentTask, TaskStatus, TaskTool};
use crate::commands::exec;
use crate::commands::file_tools;
use crate::commands::keys;
use crate::commands::rules::{self, ChatRulesRequest};
use crate::commands::search;
use crate::commands::skills;
use crate::commands::web;
use crate::providers::{self, ActionClass, ChatEvent, ChatMessage, ProviderConfig};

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

/// Tool-loop bound: a turn that keeps requesting tools after this many
/// rounds ends with whatever text it has (runaway loops burn slots).
const MAX_TOOL_ROUNDS: u32 = 8;

/// How long a command approval may sit unanswered before the turn treats it
/// as denied. Long on purpose: the user may be reading the argv carefully.
const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// The user's answer to a command approval card.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalDecision {
    /// Run this one command.
    Allow,
    /// Run this command AND remember the exact argv for this conversation.
    Always,
    /// Do not run it.
    Deny,
}

/// approval id -> (argv, reply channel). The tool loop parks on the
/// receiver; `chat_tool_decision` fills the sender. Dropped senders (turn
/// cancelled) read as "denied" — the loop never hangs on a dead turn.
type ApprovalMap = HashMap<String, (Vec<String>, oneshot::Sender<ApprovalDecision>)>;

/// Shared state for in-flight streams, cancellation handles, and the
/// command-approval machinery (Phase 1f).
#[derive(Default)]
pub struct ChatState {
    /// provider id -> in-flight stream count
    inflight: Arc<Mutex<HashMap<String, u32>>>,
    /// channel -> join handle of the running stream task
    cancels: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    approvals: Arc<Mutex<ApprovalMap>>,
    /// channel -> argv keys the user chose "always allow" for. Exact-match
    /// only: a different argv (even one flag apart) asks again.
    allowed: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// conversation -> action classes the user chose "always allow" for
    /// (Phase 3a). Class-level grants (a write that may proceed without
    /// re-asking), distinct from the exact-argv command set above.
    allowed_classes: Arc<Mutex<HashMap<String, Vec<ActionClass>>>>,
    /// Monotonic source of approval ids.
    approval_ids: Arc<AtomicU64>,
}

impl ChatState {
    /// The cancel-handle map: both stop paths (chat strip, follow view) abort
    /// through it, so they live in one place.
    pub(crate) fn cancels(&self) -> &Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>> {
        &self.cancels
    }
}

/// Stable identity of an argv for the "always allow" set: the JSON array
/// string, so no argv content can forge another command's identity.
fn argv_key(argv: &[String]) -> String {
    serde_json::to_string(argv).unwrap_or_else(|_| argv.join("\u{1f}"))
}

/// Releases the in-flight governor slot when dropped.
///
/// Drop — not sequential code — is the only reliable release point: when
/// `chat_cancel` aborts the task, the future is dropped at its current await
/// point and any code after the stream would never run (that leaked a slot
/// per cancel until restart).
struct SlotGuard {
    inflight: Arc<Mutex<HashMap<String, u32>>>,
    provider_id: String,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.inflight.lock()
            && let Some(used) = map.get_mut(&self.provider_id)
        {
            *used = used.saturating_sub(1);
        }
    }
}

/// Slot capacity report for the status strip.
#[derive(serde::Serialize)]
pub struct ChatStatus {
    /// Configured/detected parallel slots, if any.
    pub slots_total: Option<u32>,
    /// Our in-flight streams for this provider right now.
    pub inflight: u32,
    /// Governor cap: 75% of slots (min 1), or None when unlimited.
    pub governor_cap: Option<u32>,
}

/// Governor cap for a capacity: 75%, at least 1 when capacity is known.
pub fn governor_cap(slots_total: Option<u32>) -> Option<u32> {
    slots_total.map(|total| ((total as f64) * 0.75).floor().max(1.0) as u32)
}

/// One-line outcome for a tool-result event (UI log, not the model feed).
fn short_detail(text: &str) -> String {
    const MAX_CHARS: usize = 160;
    let one_line = text.replace('\n', " ");
    if one_line.chars().count() <= MAX_CHARS {
        return one_line;
    }
    let mut capped: String = one_line.chars().take(MAX_CHARS).collect();
    capped.push('…');
    capped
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
// Eleven parameters, but each IS one field of the IPC wire contract — grouping
// them would change what the frontend sends.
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
) -> Result<(), String> {
    let inflight = state.inflight.clone();
    let cancels = state.cancels.clone();
    let approvals = state.approvals.clone();
    let allowed = state.allowed.clone();
    let allowed_classes = state.allowed_classes.clone();
    let approval_ids = state.approval_ids.clone();
    let agents = agents.inner().clone();

    // Attachment boundary (Phase 1g): validate BEFORE the governor slot is
    // booked — a rejected turn must not cost capacity, and nothing reaches a
    // provider that the caps/mime/vision checks would have refused.
    validate_attachments(&messages, &config)?;

    // Governor: reject (with a clear message) when we already use our share.
    let cap = governor_cap(config.slots_total);
    {
        let mut map = inflight
            .lock()
            .map_err(|_| "state lock poisoned".to_string())?;
        let used = map.get(&config.id).copied().unwrap_or(0);
        if let Some(cap) = cap
            && used >= cap
        {
            return Err(format!(
                "provider busy: {used}/{} slots in use, governor cap {cap} (75% of configured slots)",
                config.slots_total.unwrap_or(0)
            ));
        }
        *map.entry(config.id.clone()).or_insert(0) += 1;
    }

    let provider_id = config.id.clone();
    let emit_channel = format!("chat://{channel}");
    let app_for_task = app.clone();
    let guard_provider = config.id.clone();
    let channel_for_map = channel.clone();
    let cancels_for_task = cancels.clone();
    let approvals_for_exit = approvals.clone();
    // Cloned OUTSIDE the task: the insert below still needs `channel`, and
    // the async-move block would otherwise capture it by move.
    let channel_for_approval = channel.clone();
    // The "always allow" set is keyed by CONVERSATION (exec_scope), not by
    // the per-send stream channel: a channel is a fresh UUID per send, so
    // keying on it would only suppress prompts within one turn. Falls back
    // to the channel when the frontend sends no scope.
    let allow_key_for_task = exec_scope.unwrap_or_else(|| channel.clone());
    let instructions = config.instructions.clone();
    // Follow-view task (Phase 3b): one entry per turn, closed by Done,
    // Failed or a stop; the id IS the stream channel.
    agents.register(
        &app,
        AgentTask {
            id: channel.clone(),
            parent: None,
            conversation: Some(allow_key_for_task.clone()),
            kind: "chat".to_string(),
            label: config.model.clone(),
            status: TaskStatus::Running,
            detail: "starting".to_string(),
            cancel_channel: Some(channel.clone()),
            started_ms: agents::now_ms(),
            tools: Vec::new(),
        },
    );
    let handle = tokio::spawn(async move {
        // The guard releases the slot on every exit path, including abort:
        // a dropped future runs Drop, not the code after the await (blocker 1).
        let _slot = SlotGuard {
            inflight: inflight.clone(),
            provider_id: guard_provider,
        };
        // The inner async block moves `agents`; the failure hook below still
        // needs a handle after it returns.
        let agents_outcome = agents.clone();
        // Pinned: the failure hook below borrows `message` for the registry
        // detail, and an unannotated error type would infer as `str` through
        // that coercion before ChatEvent::Failed pins it to String.
        let result: Result<(), String> = async {
            // Key read first: a turn about to fail for a
            // missing key must not pay the rules' file I/O (reads plus
            // canonicalisation) before failing. Both steps are inside the
            // cancellable task, so their order is free.
            let api_key = keys::read_secret(&app_for_task, &provider_id).await?;
            // Rules assembly runs INSIDE the task: before
            // the cancellable handle was registered, a Stop click during the
            // file I/O could not abort the turn at all — the stream would run
            // to completion behind a finalized UI. With the assembly here, an
            // abort drops the turn's future promptly: no events, slot released
            // via the guard. Note the blocking read itself is NOT cancellable
            // (spawn_blocking runs to completion); it only ties up a pool
            // thread, never the turn. A failure becomes a `failed` event like
            // any other stream error.
            let rules_text = match rules {
                Some(req) => {
                    let app_for_load = app_for_task.clone();
                    let root = req.project_root;
                    let enabled = req.enabled;
                    let report = tokio::task::spawn_blocking(move || {
                        rules::load_and_assemble(
                            &app_for_load,
                            root.as_deref(),
                            instructions.as_deref(),
                            &enabled,
                        )
                    })
                    .await
                    .map_err(|e| format!("rules load task failed: {e}"))??;
                    (!report.text.is_empty()).then_some(report.text)
                }
                None => None,
            };
            // Skills (Phase 1c): only the documents the user invoked with
            // /name join the system section, assembled inside the cancellable
            // task like the rules. Strictly best-effort: a corrupt registry or
            // a broken source degrades to "no skills" (warn + empty), never a
            // failed turn — skills are an add-on, the conversation must not
            // depend on them. No names, no scan: the common turn costs nothing.
            let skill_names = skill_names.unwrap_or_default();
            let skills_text = if skill_names.is_empty() {
                String::new()
            } else {
                match tokio::task::spawn_blocking({
                    let app_for_skills = app_for_task.clone();
                    move || skills::assemble_for_names(&app_for_skills, &skill_names)
                })
                .await
                {
                    Ok(Ok(text)) => text,
                    Ok(Err(e)) => {
                        log::warn!("skills: skipping skill injection: {e}");
                        String::new()
                    }
                    Err(e) => {
                        log::warn!("skills: skill assembly task failed: {e}");
                        String::new()
                    }
                }
            };
            // Rules first, skills after — one system section for every
            // provider, delivered through each one's normal system placement.
            let system = match (rules_text, skills_text.is_empty()) {
                (Some(rules), true) => Some(rules),
                (None, false) => Some(skills_text),
                (Some(rules), false) => Some(format!("{rules}\n\n{skills_text}")),
                (None, true) => None,
            };
            // Tool loop: the model may request workspace file tools (an open
            // workspace) and/or web tools (the conversation's web flag); each
            // round's results are fed back until it answers in plain text (or
            // the round bound hits). `Done` is emitted HERE, once per turn —
            // not per round — so the frontend finalizes only when the whole
            // turn (including tool rounds) is complete.
            let file_tools_on = workspace_root.is_some();
            let web_tools_on = web_tools.unwrap_or(false);
            // run_command works with OR without an open workspace: cwd is the
            // opened workspace root when there is one, else the user's home.
            // A wider root than the workspace is still explicitly approved —
            // the approval card shows the exact cwd on every command.
            let exec_tools_on = exec_tools.unwrap_or(false);
            let exec_cwd = workspace_root
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                });
            let tools_enabled = (file_tools_on || web_tools_on || exec_tools_on)
                && matches!(
                    config.kind,
                    providers::ProviderKind::OpenAiCompat
                        | providers::ProviderKind::Anthropic
                        | providers::ProviderKind::Gemini
                );
            let emit = |event: ChatEvent| {
                let _ = app_for_task.emit(&emit_channel, &event);
            };
            let root = workspace_root
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let approval_ctx = ApprovalCtx {
                approvals: approvals.clone(),
                allowed: allowed.clone(),
                allowed_classes: allowed_classes.clone(),
                approval_ids: approval_ids.clone(),
                app: app_for_task.clone(),
                agents: agents.clone(),
                task_id: channel_for_approval.clone(),
            };
            let mut history = messages;
            // Assigned on every loop iteration before any exit reads it.
            let mut usage;
            let mut rounds = 0u32;
            loop {
                let mut specs = Vec::new();
                if file_tools_on {
                    specs.extend(file_tools::tool_specs());
                    specs.extend(search::tool_specs());
                }
                if web_tools_on {
                    specs.extend(web::tool_specs());
                }
                if exec_tools_on {
                    specs.extend(exec::tool_specs());
                }
                let specs = (!specs.is_empty()).then_some(specs);
                let outcome = providers::stream_chat(
                    &config,
                    api_key.as_deref(),
                    &history,
                    system.as_deref(),
                    specs.as_deref(),
                    &emit,
                )
                .await?;
                usage = outcome.usage;
                if outcome.tool_calls.is_empty() {
                    break;
                }
                if !tools_enabled || rounds >= MAX_TOOL_ROUNDS {
                    // The turn ends with calls still unrun: announce each one
                    // AND close it as failed, so the bubble shows what the
                    // model asked for instead of a silent freeze.
                    let detail = if tools_enabled {
                        format!("the tool loop stopped: round limit of {MAX_TOOL_ROUNDS} reached")
                    } else {
                        "the tool loop is off for this turn".to_string()
                    };
                    for call in &outcome.tool_calls {
                        emit(ChatEvent::ToolCall {
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        });
                        emit(ChatEvent::ToolResult {
                            name: call.name.clone(),
                            ok: false,
                            detail: detail.clone(),
                        });
                    }
                    break;
                }
                rounds += 1;
                history.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: String::new(),
                    tool_calls: Some(outcome.tool_calls.clone()),
                    tool_call_id: None,
                    attachments: None,
                });
                for call in &outcome.tool_calls {
                    emit(ChatEvent::ToolCall {
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    });
                    agents.update(&app_for_task, &channel_for_approval, |t| {
                        let target = agents::tool_target(&call.arguments);
                        t.detail = target.clone();
                        t.tools.push(TaskTool {
                            name: call.name.clone(),
                            target,
                            ok: None,
                        });
                    });
                    // Each branch is gated on the SAME flag that decided the
                    // tool specs, so a hallucinated call can never reach a
                    // tool whose surface is off this turn: a model asking for
                    // web_fetch on a web-tools-off turn — or read_file on a
                    // workspace-less turn — hits the unknown-tool error
                    // instead of running. Without that gate a file call would
                    // resolve against the empty default root (the process CWD)
                    // and could write outside any opened folder.
                    let result = if web_tools_on
                        && matches!(call.name.as_str(), "web_search" | "web_fetch")
                    {
                        web::execute(&call.name, &call.arguments).await
                    } else if exec_tools_on && call.name == "run_command" {
                        run_command_approved(
                            &call.arguments,
                            &exec_cwd,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                    } else if file_tools_on && call.name == "write_file" {
                        // Phase 3a: writes ask the user (class-level allow),
                        // unlike the read-only file tools and search.
                        write_file_approved(
                            &call.arguments,
                            &root,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                    } else if file_tools_on && call.name == "search" {
                        // The walk and per-file reads can tie up a worker for
                        // a second on a big workspace; keep them off the async
                        // pool like the rules/skills loads above.
                        let root_for_search = root.clone();
                        let name = call.name.clone();
                        let arguments = call.arguments.clone();
                        tokio::task::spawn_blocking(move || {
                            search::execute(&name, &arguments, &root_for_search)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("search task failed: {e}")))
                    } else if file_tools_on {
                        file_tools::execute(&call.name, &call.arguments, &root)
                    } else {
                        Err(format!("unknown tool: {}", call.name))
                    };
                    let (ok, detail) = match &result {
                        Ok(text) => (true, short_detail(text)),
                        Err(e) => (false, short_detail(e)),
                    };
                    agents.update(&app_for_task, &channel_for_approval, |t| {
                        if let Some(tool) = t
                            .tools
                            .iter_mut()
                            .rev()
                            .find(|x| x.name == call.name && x.ok.is_none())
                        {
                            tool.ok = Some(ok);
                        }
                        t.detail = detail.clone();
                    });
                    emit(ChatEvent::ToolResult {
                        name: call.name.clone(),
                        ok,
                        detail,
                    });
                    history.push(ChatMessage {
                        role: "tool".to_string(),
                        content: result.unwrap_or_else(|e| format!("error: {e}")),
                        tool_calls: None,
                        tool_call_id: Some(call.id.clone()),
                        attachments: None,
                    });
                }
            }
            agents.update(&app_for_task, &channel_for_approval, |t| {
                t.status = TaskStatus::Done;
            });
            emit(ChatEvent::Done { usage });
            Ok(())
        }
        .await;

        if let Err(message) = result {
            agents_outcome.update(&app_for_task, &channel_for_approval, |t| {
                t.status = TaskStatus::Failed;
                t.detail = short_detail(&message);
            });
            let _ = app_for_task.emit(&emit_channel, &ChatEvent::Failed { message });
        }
        // Remove our own handle so the map does not grow one entry per turn;
        // chat_cancel removes it earlier when aborting. Any approval this turn
        // left parked (task aborted while the card was open) goes with it —
        // dropping the sender reads as "denied" on the loop side, but the map
        // entry itself must not survive the turn.
        if let Ok(mut map) = cancels_for_task.lock() {
            map.remove(&channel_for_map);
        }
        if let Ok(mut map) = approvals_for_exit.lock() {
            let prefix = format!("{channel_for_map}:");
            map.retain(|id, _| !id.starts_with(&prefix));
        }
    });

    if let Ok(mut map) = cancels.lock() {
        map.insert(channel, handle);
    }
    Ok(())
}

/// One run_command call: ask the user (unless this exact argv is already
/// allowed for the conversation), then run it. The approval card pauses the
/// whole turn — that is the point: nothing executes that the user has not
/// seen, and a denied command never reaches the process layer.
/// The shared approval machinery, bundled so the helper stays under the
/// argument-count lint.
struct ApprovalCtx {
    approvals: Arc<Mutex<ApprovalMap>>,
    allowed: Arc<Mutex<HashMap<String, Vec<String>>>>,
    allowed_classes: Arc<Mutex<HashMap<String, Vec<ActionClass>>>>,
    approval_ids: Arc<AtomicU64>,
    /// Registry + task so the parked card shows up in the follow view, and
    /// the app handle to push the snapshot with.
    app: tauri::AppHandle,
    agents: AgentState,
    task_id: String,
}

/// Parks the turn on a user approval card and waits for the decision. Returns
/// `Err` when the user denies, the card times out, or the turn is cancelled
/// (the dropped sender reads as "denied"). "Always" is recorded per class of
/// grant: the exact argv for commands, the action class for writes.
// The approval flow needs the card context, the allow-lists and the emit
// closure side by side; splitting them would scatter one decision path.
#[allow(clippy::too_many_arguments)]
async fn await_approval(
    class: ActionClass,
    target: String,
    argv: Vec<String>,
    cwd: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    // + Sync: the emit closure only borrows Send+Sync captures (AppHandle +
    // channel name), and tokio::spawn needs the whole future Send.
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(), String> {
    let preapproved = match class {
        ActionClass::Command => ctx
            .allowed
            .lock()
            .map(|m| {
                let key = argv_key(&argv);
                m.get(scope)
                    .is_some_and(|list| list.iter().any(|a| a == &key))
            })
            .unwrap_or(false),
        ActionClass::Write => ctx
            .allowed_classes
            .lock()
            .map(|m| {
                m.get(scope)
                    .is_some_and(|list| list.contains(&ActionClass::Write))
            })
            .unwrap_or(false),
    };
    if preapproved {
        return Ok(());
    }
    // The id keeps the CHANNEL prefix (not the scope): chat_cancel and the
    // task-exit cleanup purge a turn's parked approvals by that prefix, and a
    // scope (conversation id) must survive the turn.
    let id = format!(
        "{channel}:{}",
        ctx.approval_ids.fetch_add(1, Ordering::Relaxed)
    );
    let (tx, rx) = oneshot::channel();
    ctx.approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .insert(id.clone(), (argv.clone(), tx));
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        t.status = TaskStatus::WaitingApproval;
        t.detail = target.clone();
    });
    emit(ChatEvent::ApprovalRequest {
        id: id.clone(),
        class,
        target,
        argv: argv.clone(),
        cwd: cwd.display().to_string(),
    });
    let decision = match tokio::time::timeout(APPROVAL_TIMEOUT, rx).await {
        Ok(Ok(d)) => d,
        // Timed out, or the turn was cancelled (sender dropped): deny.
        _ => ApprovalDecision::Deny,
    };
    if let Ok(mut map) = ctx.approvals.lock() {
        map.remove(&id);
    }
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        if t.status == TaskStatus::WaitingApproval {
            t.status = TaskStatus::Running;
        }
    });
    match decision {
        ApprovalDecision::Deny => {
            let noun = match class {
                ActionClass::Command => "command",
                ActionClass::Write => "write",
            };
            Err(format!("the user denied this {noun}"))
        }
        ApprovalDecision::Allow => Ok(()),
        ApprovalDecision::Always => {
            match class {
                ActionClass::Command => {
                    let key = argv_key(&argv);
                    if let Ok(mut map) = ctx.allowed.lock() {
                        map.entry(scope.to_string()).or_default().push(key);
                    }
                }
                ActionClass::Write => {
                    if let Ok(mut map) = ctx.allowed_classes.lock() {
                        map.entry(scope.to_string())
                            .or_default()
                            .push(ActionClass::Write);
                    }
                }
            }
            Ok(())
        }
    }
}

/// One run_command call: ask the user (unless this exact argv is already
/// allowed for the conversation), then run it.
async fn run_command_approved(
    arguments: &str,
    cwd: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<String, String> {
    let argv = exec::parse_argv(arguments)?;
    let target = argv.join(" ");
    await_approval(
        ActionClass::Command,
        target,
        argv.clone(),
        cwd,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    exec::run(&argv, cwd).await
}

/// One write_file call (Phase 3a): ask the user (unless writes are already
/// allowed for this conversation), then write. Read-only file tools and
/// search skip this entirely.
async fn write_file_approved(
    arguments: &str,
    root: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<String, String> {
    let args: serde_json::Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    let target = args
        .get("path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?")
        .to_string();
    await_approval(
        ActionClass::Write,
        target,
        Vec::new(),
        root,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    file_tools::execute("write_file", arguments, root)
}

/// Delivers the user's answer to a parked command approval. `always` also
/// remembers the exact argv for this conversation (the Rust side knows the
/// argv — the frontend never echoes it back).
#[tauri::command]
pub fn chat_tool_decision(
    state: State<'_, ChatState>,
    id: String,
    decision: ApprovalDecision,
) -> Result<(), String> {
    let entry = state
        .approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(&id);
    match entry {
        Some((_, tx)) => {
            let _ = tx.send(decision);
            Ok(())
        }
        None => Err("no such pending approval (already answered or timed out)".to_string()),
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
    let handle = state
        .cancels
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(&channel);
    if let Some(handle) = handle {
        handle.abort();
        // The follow view must not keep a dead turn as "running".
        agents.update(&app, &channel, |t| {
            t.status = TaskStatus::Stopped;
            t.detail = "stopped by the user".to_string();
        });
    }
    // Parked approvals for this channel die with the turn.
    if let Ok(mut map) = state.approvals.lock() {
        let prefix = format!("{channel}:");
        map.retain(|id, _| !id.starts_with(&prefix));
    }
    Ok(())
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
        governor_cap: governor_cap(config.slots_total),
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
