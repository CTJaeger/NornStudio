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
pub(crate) mod attachment_text;
pub mod draft;
pub mod gemini;
pub mod openai_compat;
pub mod sse;

use serde::{Deserialize, Serialize};

/// Wire protocol / backend family of a provider. The wire form must match the
/// frontend's `ProviderKind` strings exactly. serde's `snake_case` turns
/// `OpenAiCompat` into `open_ai_compat` and `lowercase` into `openaicompat`;
/// neither is what the frontend sends (`openai_compat`), so the variant is
/// renamed explicitly.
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
///
/// The tool fields are only ever populated INSIDE the Rust tool loop
/// (commands/chat.rs): the frontend sends plain role/content messages, and
/// each provider maps these to its own wire shape (OpenAI `tool_calls` /
/// `tool` role, Anthropic `tool_use` / `tool_result` blocks).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    /// Assistant turn requesting tool calls; `None` for plain turns.
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// For `role: "tool"` results: the id of the call being answered.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// Phase 1g: images / PDFs / text files riding with this turn. Validated
    /// at the `chat_stream` boundary (mime allowlist, caps, vision support);
    /// each provider maps them to its own wire shape.
    #[serde(default)]
    pub attachments: Option<Vec<Attachment>>,
}

/// One attachment riding with a chat turn (Phase 1g).
///
/// The payload travels as base64 end to end: every provider wire shape this
/// app speaks (Anthropic `source.data`, OpenAI `image_url` data URLs, Gemini
/// `inlineData.data`) accepts base64 directly, so no decode/encode round
/// trips happen inside the bus — only the Anthropic text-file mapping decodes
/// (to fence the content into a text block).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    /// `"image"` or `"file"`.
    pub kind: String,
    /// File name (clipboard screenshots arrive as `screenshot.jpg`).
    pub name: String,
    /// Mime type. Any file is accepted; a picture rides as an image only
    /// with one of the image types every provider takes (`chat_stream`
    /// checks), everything else as `attachment_text` renders it.
    pub mime: String,
    /// Base64 payload. `None` = placeholder chip (payload not stored this
    /// session): the frontend never puts those on the wire, and the boundary
    /// rejects them — a payload-less attachment must fail loudly, not vanish.
    #[serde(default)]
    pub data: Option<String>,
}

/// Whether a model accepts image attachments (Phase 1g capability gate).
///
/// Static table, no auto-probe (ROADMAP Phase 1g): Anthropic and Gemini ship
/// vision on every current model; OpenAI-compatible endpoints decide by model
/// id. The per-provider `vision_override` on `ProviderConfig` outranks this
/// table for local servers whose vision support the id does not reveal (the
/// user's llama.cpp + qwen vision builds). MIRRORED by the frontend's
/// `modelSupportsVision` in `src/lib/attachments.ts` for instant composer
/// gating — bound changes go in both, like MIN/MAX_CONTEXT_WINDOW.
pub fn model_supports_vision(kind: ProviderKind, model: &str) -> bool {
    match kind {
        // Every current Claude and Gemini model accepts images.
        ProviderKind::Anthropic | ProviderKind::Gemini => true,
        ProviderKind::OpenAiCompat => model_supports_vision_id(model),
    }
}

/// The OpenAI-compatible half of the vision table: known vision model ids.
/// Substring/segment matching stays deliberately conservative — an unknown
/// id reads as "no vision" (the safe direction: the composer disables the
/// image attach instead of promising a turn the backend will 400).
fn model_supports_vision_id(model: &str) -> bool {
    let id = model.trim().to_ascii_lowercase();
    // Explicit vision generations of the OpenAI family, plus the common
    // local vision models served through OpenAI-compatible endpoints.
    const PREFIXES: [&str; 11] = [
        "gpt-4o",
        "gpt-4.1",
        "gpt-4-vision",
        "gpt-4-turbo",
        "chatgpt-4o",
        "o3",
        "o4-mini",
        "llava",
        "gemma3",
        "moondream",
        "pixtral",
    ];
    if PREFIXES.iter().any(|p| id.starts_with(p)) {
        return true;
    }
    // Local/self-hosted vision models: name the modality in the id.
    const MARKERS: [&str; 4] = ["-vl", "vl-", "omni", "vision"];
    if MARKERS.iter().any(|m| id.contains(m)) {
        return true;
    }
    // The user's gx10 llama.cpp runs a qwen4 vision build (confirmed
    // 2026-12-08); a text-only qwen4 elsewhere is covered by the provider's
    // vision_override.
    id.starts_with("qwen4") || id.starts_with("qwen3-vl") || id.starts_with("qwen2.5-vl")
}

/// Effective image support for one provider config: the record's override
/// when set, the static table otherwise. One entry point for the boundary
/// check AND the wire mappings, so the two can never disagree.
pub fn config_supports_vision(config: &ProviderConfig) -> bool {
    config
        .vision_override
        .unwrap_or_else(|| model_supports_vision(config.kind, &config.model))
}

/// Decodes a text attachment's base64 payload to lossy UTF-8. None when the
/// payload is not valid base64 — callers fence whatever they can decode, so
/// a corrupt payload degrades to an explicit note in the turn instead of
/// killing it (or vanishing silently).
/// What the model is told when a message carries several pictures: their
/// order and names. Without it a model calls them "top" and "bottom" — the
/// user sees tiles side by side and cannot tell which is meant.
pub(crate) fn picture_order_note(atts: &[Attachment]) -> Option<String> {
    let names: Vec<String> = atts
        .iter()
        .filter(|a| a.mime.starts_with("image/") && a.data.is_some())
        .enumerate()
        .map(|(i, a)| format!("{}. {}", i + 1, a.name))
        .collect();
    (names.len() > 1).then(|| {
        format!(
            "The user attached {} pictures; they follow in this order: {}. The user sees \
             them side by side as small tiles: refer to a picture by its number (picture 1, \
             picture 2), never by a position such as top, bottom, left or right.",
            names.len(),
            names.join(", ")
        )
    })
}

/// The text block of an attached file, shared by all three wire shapes so
/// a file attached in a Claude chat reads the same as in a llama.cpp chat.
pub(crate) fn fenced_file_text(a: &Attachment) -> String {
    attachment_text::attachment_text(a).as_str().to_string()
}

/// A tool call the model requested during a streamed turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON arguments, accumulated from the streamed fragments.
    pub arguments: String,
}

/// One tool the model may call; each provider serializes it into its own
/// wire shape (OpenAI `function`, Anthropic `input_schema`).
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema describing the arguments.
    pub input_schema: serde_json::Value,
}

/// What one streamed completion produced: usage plus any tool calls the
/// model requested (empty when it answered in plain text).
#[derive(Debug, Clone, Default)]
pub struct StreamOutcome {
    pub usage: Option<Usage>,
    pub tool_calls: Vec<ToolCall>,
    /// The model was cut off at its output limit; what arrived is not the
    /// whole answer.
    pub cut_off: bool,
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
    /// Phase 1g capability override for image attachments: `Some(true)`
    /// forces images allowed, `Some(false)` forces them refused, regardless
    /// of the static vision table — for local servers whose vision support
    /// the model id does not reveal (llama.cpp builds with/without mmproj
    /// share one id). None = follow `model_supports_vision`.
    #[serde(default)]
    pub vision_override: Option<bool>,
}

/// Token usage reported by a backend, when available.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// The kind of action an approval card gates (Phase 3a). Read and search are
/// auto-approved (they change nothing) and never emitted; write and command
/// ask the user before the turn proceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionClass {
    /// Overwrite/create a workspace file.
    Write,
    /// Run one argv command.
    Command,
    /// Let the model open another site in the preview.
    Browse,
    /// A tool of an MCP server.
    Tool,
}

/// One ask_user option on the wire: the card renders label + an optional
/// description line; the answer sent back is the label.
#[derive(Debug, Clone, Serialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One step of the list a model keeps for a longer task (update_plan).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    #[serde(default)]
    pub state: PlanState,
}

/// Where a step stands. The other words are what models send by habit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    #[default]
    Pending,
    #[serde(alias = "in_progress", alias = "active")]
    Running,
    #[serde(alias = "completed", alias = "finished")]
    Done,
}

/// Streamed chat events, forwarded to the frontend over Tauri events.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    Delta {
        text: String,
    },
    /// The next piece of a tool call's raw JSON arguments while the model is
    /// still writing them: a large file takes minutes, and without this the
    /// turn looks frozen. Display only — `ToolCall` stays authoritative.
    ToolDraft {
        index: usize,
        name: String,
        text: String,
    },
    /// The next piece of the model's reasoning text. Display only, never
    /// part of the answer or the history.
    Reasoning {
        text: String,
    },
    /// How full the model's context is right now, tool results included.
    /// `anchored`: the number is calibrated against the provider's real
    /// input tokens (the growth term rides a true-token basis). The first
    /// round's pre-usage estimate is NOT anchored — it is the raw chars/4
    /// wire guess, inflated on dense content — so the frontend only takes
    /// its growth reference from anchored events (user report 2026-12-13:
    /// the strip sawed up-and-down every turn while the guess rode ~2.6x
    /// too high and each turn-end re-anchor dropped it back).
    ContextSize {
        tokens: u64,
        anchored: bool,
    },
    /// The prose streamed so far this turn is VOID: the fabrication guard
    /// held the turn because the model ended with zero tool rounds while
    /// tools were available. The frontend drops the draft answer (it was
    /// a hallucinated narration of work that never happened) and keeps the
    /// process visible: the nudged round that follows streams as real
    /// work. The transcript never keeps the fabricated text.
    ProseVoid,
    /// Skills the user invoked that the turn does not carry, or not whole
    /// (unreadable, empty, or beyond the section's budget).
    SkillsShort {
        names: Vec<String>,
    },
    /// The model requested a workspace file tool (shown live in the bubble).
    ToolCall {
        name: String,
        arguments: String,
    },
    /// The tool finished; `detail` is a short human-readable outcome.
    ToolResult {
        name: String,
        ok: bool,
        detail: String,
        /// Set when the call wrote a file.
        #[serde(skip_serializing_if = "Option::is_none")]
        change: Option<crate::commands::changes::FileChange>,
    },
    /// The model requested the tool but it never ran: the tool loop ended
    /// (round limit, tools off). Kept apart from `ToolResult` so an unrun
    /// call never reads as a failed command in the bubble's log.
    ToolUnrun {
        name: String,
        arguments: String,
        reason: String,
    },
    /// The round limit was reached mid-work: the loop pauses briefly and
    /// then continues by itself, so a big task finishes without a manual
    /// "continue". The UI shows the pause while it lasts, so a Stop click
    /// can catch it.
    AutoContinue {
        after_secs: u64,
    },
    /// The turn paused itself before a model call because the estimated
    /// history crossed the auto-compaction trigger ratio: the frontend
    /// compacts and resumes the task. Without it a long turn grows past the
    /// window mid-work and nothing re-checks until the turn is already over
    /// the limit (user report 2026-12-11).
    ContextPaused {
        est_tokens: u64,
        window: u32,
    },
    /// The model wants to run a command or write a file (Phase 1f / 3a). The
    /// turn PAUSES here: Rust waits for the user's decision, delivered back
    /// through `chat_tool_decision`. `class`+`target` drive the card's label;
    /// `argv`/`cwd` stay for the command class (what the user approves for a
    /// command is literally the argv shown).
    ApprovalRequest {
        id: String,
        class: ActionClass,
        target: String,
        argv: Vec<String>,
        cwd: String,
        /// Whether the card may offer "always": writes to sensitive files
        /// and in broad folders ask every time.
        always: bool,
        /// "Always" covers the whole folder instead of this one command.
        for_folder: bool,
        /// "Always" covers more than this line, for the conversation:
        /// `read`/`send` (a computer of the own network), `ssh`, `desktop`
        /// (that computer) or `powershell` (the program).
        grant_kind: Option<String>,
        /// The computer it covers; empty for a program.
        grant_target: Option<String>,
        /// Writes: what would change in the file.
        diff: Option<crate::commands::changes::FileDiff>,
        /// Writes: the file can run code or steer the project, so it asks
        /// even in auto mode — the card says so.
        sensitive: bool,
        /// Commands: asks in every mode, so a switch to auto leaves the
        /// card open.
        held: bool,
    },
    /// The model called ask_user (decision question): the turn PAUSES until
    /// `chat_question_answer` delivers the chosen option or free text, which
    /// goes back to the model as the tool result.
    QuestionRequest {
        id: String,
        /// Short header topic for the card; None falls back to a generic one.
        title: Option<String>,
        question: String,
        options: Vec<QuestionOption>,
    },
    /// The model's step list for this turn, whole, each time it changes.
    Plan {
        steps: Vec<PlanStep>,
    },
    /// A mid-turn user message joined the running turn (typed while it ran):
    /// the loop drains the injection at a round boundary and the UI shows the
    /// line inline in the transcript, next to the following tool result.
    Injected {
        text: String,
    },
    Done {
        usage: Option<Usage>,
        /// Tool rounds the turn actually ran. A fabrication-guard nudge does
        /// NOT count: a held 0-tool turn must still report 0 so the
        /// frontend's no-tool-use flag stays truthful.
        tool_rounds: u32,
        /// Whether any tool surface was enabled for this turn (file/web/
        /// command/image/MCP tools) — the frontend flags 0-round turns only
        /// when the model COULD have acted.
        tools_enabled: bool,
        /// The fabrication guard held the turn: the answer reported work
        /// without a single tool call.
        held_without_tools: bool,
    },
    Failed {
        message: String,
    },
}

/// Idle bound for streaming reads: a backend that sends nothing for this
/// long is treated as stalled (the task — and its governor slot — would
/// otherwise hang forever while the frontend already saw a final answer).
pub const STREAM_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// How long one model call may go without delivering anything useful. The
/// idle timeout bounds silence, but a server that keeps the connection open
/// with keep-alive payloads never goes idle — it can stream nothing useful
/// forever (user report 2026-12-11: a turn sat silent for an hour until the
/// user stopped it). Beyond the cap the call fails with a readable error
/// instead. Measured from the last useful piece, not from the start: a slow
/// local model that is still writing must not be cut off mid-answer.
pub const STREAM_WALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// When a stream last delivered something useful (text, reasoning, a piece
/// of a tool call). One copy of the stuck-server rule for all three
/// providers.
pub(crate) struct StreamProgress {
    last: std::time::Instant,
}

impl StreamProgress {
    pub(crate) fn new() -> Self {
        Self {
            last: std::time::Instant::now(),
        }
    }

    /// Something useful arrived.
    pub(crate) fn mark(&mut self) {
        self.last = std::time::Instant::now();
    }

    fn stuck_at(&self, now: std::time::Instant) -> bool {
        now.saturating_duration_since(self.last) > STREAM_WALL_TIMEOUT
    }

    /// The error for a server that has delivered nothing useful for too
    /// long; `Ok` while the call is still making progress.
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.stuck_at(std::time::Instant::now()) {
            return Err(format!(
                "the model call delivered nothing for {}s — the server is most likely stuck; stop and retry the turn",
                STREAM_WALL_TIMEOUT.as_secs()
            ));
        }
        Ok(())
    }
}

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

/// Automatic retry budget for a busy service (`retry_wait`; the backoff
/// lives in `send_patiently`).
pub const MAX_429_RETRIES: u32 = 2;

/// How long to wait before sending a refused request again, or None when
/// the answer is final. A rate limit (429), an overloaded service (529, 503)
/// and a gateway that lost its backend (502, 504) clear in seconds; ending a
/// long turn over one of them throws its work away.
fn retry_wait(status: u16, retry_after: Option<u64>, attempt: u32) -> Option<u64> {
    if attempt >= MAX_429_RETRIES || !matches!(status, 429 | 502 | 503 | 504 | 529) {
        return None;
    }
    Some(retry_after.unwrap_or(3 * 4u64.pow(attempt)).min(30))
}

/// How long to wait before trying again to reach a server that did not take
/// the connection, or None when it has been tried long enough. A model
/// server that restarts, a machine that wakes up and a network that comes
/// back are there again within a minute or two; a turn that ends over it
/// loses its work. About two minutes in all: 2, 4, 8, 15, 15 … seconds.
fn connect_wait(attempt: u32) -> Option<u64> {
    const MAX_CONNECT_RETRIES: u32 = 10;
    (attempt < MAX_CONNECT_RETRIES).then(|| (2u64 << attempt.min(3)).min(15))
}

/// Sends the request `build` makes, again after a pause while the service
/// is only busy (`retry_wait`) or could not be reached at all
/// (`connect_wait`: nothing was sent then, so sending again repeats
/// nothing). The last answer comes back as it is, for the caller's own
/// error handling.
pub(crate) async fn send_patiently(
    provider: &str,
    build: impl Fn() -> reqwest::RequestBuilder,
) -> Result<reqwest::Response, String> {
    let mut attempt = 0u32;
    let mut unreached = 0u32;
    loop {
        let sent = match build().send().await {
            Ok(sent) => sent,
            Err(e) => {
                let wait = e.is_connect().then(|| connect_wait(unreached)).flatten();
                let Some(wait) = wait else {
                    return Err(format!("request failed: {e}"));
                };
                log::warn!("{provider} not reached, attempt {unreached}: {e}");
                unreached += 1;
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
                continue;
            }
        };
        let retry_after = sent
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let status = sent.status().as_u16();
        let Some(wait) = retry_wait(status, retry_after, attempt) else {
            return Ok(sent);
        };
        let text = sent.text().await.unwrap_or_default();
        log::warn!(
            "{provider} busy ({status}), attempt {attempt}: {}",
            cap_error_body(text)
        );
        attempt += 1;
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
}

/// User-facing backend error: raw status plus capped body, and — for the case
/// that bit the first subscription turn — a hint that Anthropic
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
    tools: Option<&[ToolSpec]>,
    on_event: &(dyn Fn(ChatEvent) + Send + Sync),
) -> Result<StreamOutcome, String> {
    match config.kind {
        ProviderKind::OpenAiCompat => {
            openai_compat::stream(config, api_key, messages, system, tools, on_event).await
        }
        ProviderKind::Anthropic => {
            anthropic::stream(config, api_key, messages, system, tools, on_event).await
        }
        ProviderKind::Gemini => {
            gemini::stream(config, api_key, messages, system, tools, on_event).await
        }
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

    /// The cap counts from the last useful piece: a call that is still
    /// delivering is never stuck, however long it has been running.
    #[test]
    fn progress_is_measured_from_the_last_useful_piece() {
        let mut progress = StreamProgress::new();
        let start = progress.last;
        let later = start + STREAM_WALL_TIMEOUT + std::time::Duration::from_secs(1);
        assert!(!progress.stuck_at(start + STREAM_WALL_TIMEOUT));
        assert!(progress.stuck_at(later));
        progress.last = later;
        assert!(!progress.stuck_at(later + STREAM_WALL_TIMEOUT));
        progress.mark();
        assert!(progress.check().is_ok());
    }

    #[test]
    fn only_a_busy_service_is_asked_again() {
        for status in [429, 502, 503, 504, 529] {
            assert_eq!(retry_wait(status, None, 0), Some(3), "{status}");
        }
        for status in [200, 400, 401, 403, 404, 500] {
            assert_eq!(retry_wait(status, None, 0), None, "{status}");
        }
        // The pause grows, follows the service's own hint and stays short.
        assert_eq!(retry_wait(429, None, 1), Some(12));
        assert_eq!(retry_wait(429, Some(7), 0), Some(7));
        assert_eq!(retry_wait(429, Some(600), 0), Some(30));
        assert_eq!(retry_wait(429, None, MAX_429_RETRIES), None);
        // A server that is not there is tried for about two minutes.
        let waits: Vec<u64> = (0..).map_while(connect_wait).collect();
        assert_eq!(waits, [2, 4, 8, 15, 15, 15, 15, 15, 15, 15]);
        assert_eq!(waits.iter().sum::<u64>(), 119);
    }

    #[test]
    fn several_pictures_are_named_in_their_order() {
        let att = |name: &str, mime: &str, data: Option<&str>| Attachment {
            kind: "image".to_string(),
            name: name.to_string(),
            mime: mime.to_string(),
            data: data.map(str::to_string),
        };
        let note = picture_order_note(&[
            att("a.png", "image/png", Some("x")),
            att("notes.txt", "text/plain", Some("x")),
            att("gone.png", "image/png", None),
            att("b.jpg", "image/jpeg", Some("x")),
        ])
        .unwrap();
        assert!(
            note.contains("2 pictures") && note.contains("1. a.png, 2. b.jpg"),
            "{note}"
        );
        assert!(picture_order_note(&[att("a.png", "image/png", Some("x"))]).is_none());
    }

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

    /// The vision table (Phase 1g): cloud families allow, OpenAI-compatible
    /// ids decide by name, unknown reads as "no" (the composer then disables
    /// the image attach instead of promising a 400).
    #[test]
    fn vision_table_pins_the_known_families() {
        assert!(model_supports_vision(
            ProviderKind::Anthropic,
            "claude-haiku-5-5"
        ));
        assert!(model_supports_vision(
            ProviderKind::Gemini,
            "gemini-2.5-flash"
        ));
        assert!(model_supports_vision(
            ProviderKind::OpenAiCompat,
            "gpt-4o-mini"
        ));
        assert!(model_supports_vision(ProviderKind::OpenAiCompat, "o3-mini"));
        assert!(model_supports_vision(
            ProviderKind::OpenAiCompat,
            "qwen4-35b-a3b"
        ));
        assert!(model_supports_vision(
            ProviderKind::OpenAiCompat,
            "Qwen2.5-VL-7B"
        ));
        assert!(model_supports_vision(
            ProviderKind::OpenAiCompat,
            "llava-v1.6"
        ));
        assert!(!model_supports_vision(
            ProviderKind::OpenAiCompat,
            "llama3.1"
        ));
        assert!(!model_supports_vision(
            ProviderKind::OpenAiCompat,
            "gpt-3.5-turbo"
        ));
        assert!(!model_supports_vision(ProviderKind::OpenAiCompat, ""));
    }

    /// The override outranks the table in BOTH directions: a local vision
    /// build on an unknown id, and a user who knows their server cannot do
    /// images despite the table saying yes.
    #[test]
    fn vision_override_beats_the_table() {
        let base = ProviderConfig {
            id: "p".into(),
            name: "p".into(),
            kind: ProviderKind::OpenAiCompat,
            model: "mystery-model".into(),
            base_url: None,
            slots_total: None,
            instructions: None,
            context_window: None,
            context_window_model: None,
            vision_override: None,
        };
        assert!(!config_supports_vision(&base));
        let mut forced = base.clone();
        forced.vision_override = Some(true);
        assert!(config_supports_vision(&forced));
        let mut refused = base;
        refused.kind = ProviderKind::Anthropic;
        refused.vision_override = Some(false);
        assert!(!config_supports_vision(&refused));
    }
}
