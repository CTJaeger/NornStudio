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
/// frontend's `ProviderKind` strings (`openai_compat`), hence snake_case —
/// `lowercase` produced `openaicompat` and every test failed with
/// "unknown variant" (user report 2026-12-06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// OpenAI chat-completions API; also Ollama `/v1`, llama.cpp server,
    /// LM Studio and any other OpenAI-compatible endpoint.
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
/// The callback is sync-friendly (used from async tasks to emit Tauri events).
/// Implementations must not leak the API key into error strings.
pub async fn stream_chat(
    config: &ProviderConfig,
    api_key: Option<&str>,
    messages: &[ChatMessage],
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<(), String> {
    match config.kind {
        ProviderKind::OpenAiCompat => {
            openai_compat::stream(config, api_key, messages, on_event).await
        }
        ProviderKind::Anthropic => anthropic::stream(config, api_key, messages, on_event).await,
        ProviderKind::Gemini => gemini::stream(config, api_key, messages, on_event).await,
    }
}

/// Lists model ids the backend offers (connection health check).
pub async fn list_models(config: &ProviderConfig, api_key: Option<&str>) -> Result<Vec<String>, String> {
    match config.kind {
        ProviderKind::OpenAiCompat => openai_compat::list_models(config, api_key).await,
        ProviderKind::Anthropic => anthropic::list_models(config, api_key).await,
        ProviderKind::Gemini => gemini::list_models(config, api_key).await,
    }
}