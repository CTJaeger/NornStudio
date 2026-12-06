//! Chat streaming commands: dispatch into the provider bus, emit events to
//! the frontend, and enforce the local-slot concurrency governor.
//!
//! Governor rule (user request 2026-12-05): when a backend reports (or the
//! user configures) its parallel-slot capacity, Norn Studio uses at most 75% of
//! it for our own streams, leaving headroom for other processes on the same
//! machine (typical for local LLM servers like the gx10 box).
//!
//! Secrets are fetched here from the key store (commands/keys.rs) inside Rust;
//! the frontend never handles raw API keys in chat payloads.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tauri::{Emitter, State};

use crate::commands::keys;
use crate::commands::rules::{self, ChatRulesRequest};
use crate::providers::{self, ChatEvent, ChatMessage, ProviderConfig};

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
/// point and any code after the stream would never run (review blocker 1:
/// that leaked a slot per cancel until restart).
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

/// Streams a chat turn. Emits `chat://<channel>` events:
/// `{type:"delta",text}` per token, `{type:"done",usage}`, `{type:"failed",message}`.
///
/// `rules` (Phase 1e) selects the rule scopes to assemble into the system
/// section for this turn; loading happens here — inside Rust — so rule files
/// are only ever read from the configured scopes (global config dir, the
/// opened workspace root), never from arbitrary frontend-supplied paths.
#[tauri::command]
pub async fn chat_stream(
    app: tauri::AppHandle,
    state: State<'_, ChatState>,
    channel: String,
    config: ProviderConfig,
    messages: Vec<ChatMessage>,
    rules: Option<ChatRulesRequest>,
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
            // Key read first (review finding): a turn about to fail for a
            // missing key must not pay the rules' file I/O (reads plus
            // canonicalisation) before failing. Both steps are inside the
            // cancellable task, so their order is free.
            let api_key = keys::read_secret(&app_for_task, &provider_id).await?;
            // Rules assembly runs INSIDE the task (review finding): before
            // the cancellable handle was registered, a Stop click during the
            // file I/O could not abort the turn at all — the stream would run
            // to completion behind a finalized UI. With the assembly here, an
            // abort drops the turn's future promptly: no events, slot released
            // via the guard. Note the blocking read itself is NOT cancellable
            // (spawn_blocking runs to completion); it only ties up a pool
            // thread, never the turn. A failure becomes a `failed` event like
            // any other stream error.
            let system = match rules {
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
            providers::stream_chat(
                &config,
                api_key.as_deref(),
                &messages,
                system.as_deref(),
                &|event| {
                    let _ = app_for_task.emit(&emit_channel, &event);
                },
            )
            .await
        }
        .await;

        if let Err(message) = result {
            let _ = app_for_task.emit(&emit_channel, &ChatEvent::Failed { message });
        }
        // Remove our own handle so the map does not grow one entry per turn
        // (finding 6). chat_cancel removes it earlier when aborting.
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
