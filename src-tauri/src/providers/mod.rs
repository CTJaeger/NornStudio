//! Provider bus — the unified streaming interface over every model source.
//!
//! One `stream_chat` entry point dispatches to per-wire-protocol modules
//! (OpenAI-compatible, Anthropic, Gemini). The frontend never talks to model
//! APIs directly: API keys stay in the OS keyring, streaming is parsed and
//! re-emitted here, and the concurrency governor (Phase 1 slot rule) lives in
//! one place.
//!
//! Error handling: every provider returns `Result<String, String>`; callers
//! surface the message to the user. No panics, no unwrap on network paths.

pub mod anthropic;
pub mod gemini;
pub mod openai_compat;
pub mod sse;

use serde::{Deserialize, Serialize};

/// Wire protocol / backend family of a provider. The wire form must match the
/// frontend's `ProviderKind` strings exactly. serde's `snake_case` turns
/// `OpenAiCompat` into `open_ai_compat` and `lowercase` into `openaicompat`;
/// neither is what the frontend sends (`openai_compat`), so the variant is
/// renamed explicitly (user reports 2026-12-06 — two wrong guesses before).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI chat-completions API; also Ollama `/v1`, llama.cpp server,
    /// LM Studio and any other OpenAI-compatible endpoint.
    #[serde(rename = "openai_compat")]
    OpenAiCompat,
    /// Anthropic Messages API (streaming SSE).
    Anthropic,
    /// Google Gemini generateContent (streaming SSE).
    Gemini,
}

/// One chat turn exchanged with a model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// Everything needed to reach a model, minus the secret.
///
/// `base_url` overrides the protocol default (required for OpenAI-compatible
/// self-hosted endpoints; optional elsewhere for proxies).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Stable id used as the keyring service name.
    pub id: String,
    /// Human label shown in the UI.
    pub name: String,
    pub kind: ProviderKind,
    /// Model identifier passed to the backend (e.g. `claude-sonnet-5-5`).
    pub model: String,
    /// Optional base URL override.
    pub base_url: Option<String>,
    /// Parallel-slot capacity of the backend when known (llama.cpp `-np`,
    /// Ollama `num_parallel`). Feeds the 75% concurrency governor; None means
    /// unlimited (cloud APIs).
    #[serde(default)]
    pub slots_total: Option<u32>,
    /// Phase 1e provider scope: standing instructions for this provider
    /// ("answer in this model's house style"). Delivered as part of the
    /// assembled rules system section; never a secret.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Context-window size in tokens (user override, or a value cached from
    /// a local-server probe). None = fall back to the heuristic table for
    /// official endpoints (commands/context.rs); drives the auto-compaction
    /// trigger.
    #[serde(default)]
    pub context_window: Option<u32>,
    /// The model the cached `context_window` was probed for — set only by
    /// model-scoped probes (Ollama `/api/show` answers for ONE model, and
    /// conversations can override the model per conversation, so a window
    /// probed for `qwen3:32b` must not budget a `llama3.1:8b` history).
    /// `resolve_context_window` only honors the cached window when the stamp
    /// matches the effective model; a manual override carries no stamp and
    /// applies to every model. None = unscoped (llama.cpp `n_ctx` is
    /// server-wide, or a user-set value).
    #[serde(default)]
    pub context_window_model: Option<String>,
}

/// Token usage reported by a backend, when available.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// Streamed chat events, forwarded to the frontend over Tauri events.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    Delta { text: String },
    Done { usage: Option<Usage> },
    Failed { message: String },
}

/// Idle bound for streaming reads: a backend that sends nothing for this
/// long is treated as stalled (the task — and its governor slot — would
/// otherwise hang forever while the frontend already saw a final answer).
pub const STREAM_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Caps a backend error body before it reaches the UI: a hostile or broken
/// endpoint must not force large allocations or dump arbitrary content into
/// the error strip. Keys never appear here (they travel in headers only).
pub fn cap_error_body(text: String) -> String {
    const MAX_CHARS: usize = 2048;
    if text.chars().count() <= MAX_CHARS {
        return text;
    }
    let mut capped: String = text.chars().take(MAX_CHARS).collect();
    capped.push('…');
    capped
}

/// Automatic retry budget for 429 responses (backoff lives in the provider).
pub const MAX_429_RETRIES: u32 = 2;

/// User-facing backend error: raw status plus capped body, and — for the case
/// that bit the first subscription turn (2026-12-06) — a hint that Anthropic
/// is rate-limiting the subscription rather than the app misbehaving.
pub fn error_message(status: reqwest::StatusCode, text: &str) -> String {
    let mut msg = format!(
        "backend returned {status}: {}",
        cap_error_body(text.to_string())
    );
    if status.as_u16() == 429 && text.contains("rate_limit_error") {
        msg.push_str(
            " — Anthropic is rate-limiting this subscription (usage or burst limit); wait for the limit window and try again",
        );
    }
    msg
}

/// Default base URLs per protocol; overridable via `ProviderConfig.base_url`.
pub fn default_base_url(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::OpenAiCompat => "http://localhost:1234/v1",
        ProviderKind::Anthropic => "https://api.anthropic.com",
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com",
    }
}

/// Streams a chat completion, invoking `on_event` for every parsed event.
///
/// `system` carries the assembled rules text (Phase 1e) — the system-prompt
/// section injected identically for every wire protocol. None/empty means no
/// system content.
///
/// The callback is sync-friendly (used from async tasks to emit Tauri events).
/// Implementations must not leak the API key into error strings.
pub async fn stream_chat(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    system: Option<&str>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<(), String> {
    match config.kind {
        ProviderKind::OpenAiCompat => {
            openai_compat::stream(config, api_key, messages, system, on_event).await
        }
        ProviderKind::Anthropic => {
            anthropic::stream(config, api_key, messages, system, on_event).await
        }
        ProviderKind::Gemini => gemini::stream(config, api_key, messages, system, on_event).await,
    }
}

/// Lists model ids the backend offers (connection health check).
pub async fn list_models(
    config: &ProviderConfig,
    api_key: Option<&str>,
) -> Result<Vec<String>, String> {
    match config.kind {
        ProviderKind::OpenAiCompat => openai_compat::list_models(config, api_key).await,
        ProviderKind::Anthropic => anthropic::list_models(config, api_key).await,
        ProviderKind::Gemini => gemini::list_models(config, api_key).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The IPC wire strings are a contract with the frontend (`ipc.ts`
    /// `ProviderKind`): a rename regression here breaks every provider test
    /// with "unknown variant", so pin the exact strings on both directions.
    #[test]
    fn provider_kind_wire_strings_match_the_frontend() {
        for (kind, wire) in [
            (ProviderKind::OpenAiCompat, "openai_compat"),
            (ProviderKind::Anthropic, "anthropic"),
            (ProviderKind::Gemini, "gemini"),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{wire}\""));
            let back: ProviderKind = serde_json::from_str(&format!("\"{wire}\"")).unwrap();
            assert_eq!(back, kind);
        }
    }
}
