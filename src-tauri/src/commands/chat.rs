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
use std::sync::{Arc, Mutex};

use tauri::{Emitter, State};

use crate::commands::file_tools;
use crate::commands::keys;
use crate::commands::rules::{self, ChatRulesRequest};
use crate::commands::skills;
use crate::commands::web;
use crate::providers::{self, ChatEvent, ChatMessage, ProviderConfig};

/// Tool-loop bound: a turn that keeps requesting tools after this many
/// rounds ends with whatever text it has (runaway loops burn slots).
const MAX_TOOL_ROUNDS: u32 = 8;

/// Shared state for in-flight streams and cancellation handles.
#[derive(Default)]
pub struct ChatState {
    /// provider id -> in-flight stream count
    inflight: Arc<Mutex<HashMap<String, u32>>>,
    /// channel -> join handle of the running stream task
    cancels: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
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
/// tools regardless of the workspace. Both feed the same tool loop; Gemini has
/// no tool wire shape yet, so it always answers in plain text. `web_tools`
/// fails CLOSED: the frontend computes the policy (per-conversation toggle +
/// settings opt-out, default on) and sends it explicitly — an absent flag
/// means no web tools, never "guess the user's intent".
// Nine parameters, but each IS one field of the IPC wire contract — grouping
// them would change what the frontend sends.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn chat_stream(
    app: tauri::AppHandle,
    state: State<'_, ChatState>,
    channel: String,
    config: ProviderConfig,
    messages: Vec<ChatMessage>,
    rules: Option<ChatRulesRequest>,
    workspace_root: Option<String>,
    skill_names: Option<Vec<String>>,
    web_tools: Option<bool>,
) -> Result<(), String> {
    let inflight = state.inflight.clone();
    let cancels = state.cancels.clone();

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
    let instructions = config.instructions.clone();
    let handle = tokio::spawn(async move {
        // The guard releases the slot on every exit path, including abort:
        // a dropped future runs Drop, not the code after the await (blocker 1).
        let _slot = SlotGuard {
            inflight: inflight.clone(),
            provider_id: guard_provider,
        };
        let result = async {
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
            let tools_enabled = (file_tools_on || web_tools_on)
                && matches!(
                    config.kind,
                    providers::ProviderKind::OpenAiCompat | providers::ProviderKind::Anthropic
                );
            let emit = |event: ChatEvent| {
                let _ = app_for_task.emit(&emit_channel, &event);
            };
            let root = workspace_root
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let mut history = messages;
            // Assigned on every loop iteration before any exit reads it.
            let mut usage;
            let mut rounds = 0u32;
            loop {
                let mut specs = Vec::new();
                if file_tools_on {
                    specs.extend(file_tools::tool_specs());
                }
                if web_tools_on {
                    specs.extend(web::tool_specs());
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
                if !tools_enabled || outcome.tool_calls.is_empty() || rounds >= MAX_TOOL_ROUNDS {
                    break;
                }
                rounds += 1;
                history.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: String::new(),
                    tool_calls: Some(outcome.tool_calls.clone()),
                    tool_call_id: None,
                });
                for call in &outcome.tool_calls {
                    emit(ChatEvent::ToolCall {
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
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
                    } else if file_tools_on {
                        file_tools::execute(&call.name, &call.arguments, &root)
                    } else {
                        Err(format!("unknown tool: {}", call.name))
                    };
                    let (ok, detail) = match &result {
                        Ok(text) => (true, short_detail(text)),
                        Err(e) => (false, short_detail(e)),
                    };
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
                    });
                }
            }
            emit(ChatEvent::Done { usage });
            Ok(())
        }
        .await;

        if let Err(message) = result {
            let _ = app_for_task.emit(&emit_channel, &ChatEvent::Failed { message });
        }
        // Remove our own handle so the map does not grow one entry per turn;
        // chat_cancel removes it earlier when aborting.
        if let Ok(mut map) = cancels_for_task.lock() {
            map.remove(&channel_for_map);
        }
    });

    if let Ok(mut map) = cancels.lock() {
        map.insert(channel, handle);
    }
    Ok(())
}

/// Aborts a running stream; the frontend shows the partial text as final.
#[tauri::command]
pub fn chat_cancel(state: State<'_, ChatState>, channel: String) -> Result<(), String> {
    let handle = state
        .cancels
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(&channel);
    if let Some(handle) = handle {
        handle.abort();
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
