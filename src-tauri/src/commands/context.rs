//! Context awareness (Phase 1 close-out): the model's context-window size and
//! a local-server probe, for ALL providers.
//!
//! The window drives the auto-compaction trigger (frontend): at ~70% of the
//! window the conversation is summarized automatically, *before* the context
//! is full and requests start failing — the local-LLM context point applies
//! to every provider, not just local ones.
//!
//! Window size resolution order ( [`resolve_context_window`] ):
//! 1. the provider record's `context_window` (user override, or a value a
//!    previous [`probe_server`] cached on it),
//! 2. a heuristic table for the *official* endpoints only — Anthropic, Gemini
//!    and `api.openai.com` itself. Self-hosted OpenAI-compatible servers get
//!    no guessed window: they are probed (or the user sets the override).
//!
//! [`probe_server`] asks the backend itself: llama.cpp's `GET /props`
//! (`default_generation_settings.n_ctx`, `total_slots` — the live response
//! shape) and Ollama's `POST /api/show` (context
//! length). [`probe_slot_usage`] additionally measures the live `GET /slots`
//! occupancy — how much of the server's shared KV pool is already taken by
//! busy or retained sequences (shape verified under load 2026-12-13). All
//! are unauthenticated local endpoints; probes are short-timeouted,
//! size-capped and sanity-bounded, and never carry the API key.

use serde::{Deserialize, Serialize};

use crate::providers::openai_compat::{is_o_series_model, is_official_openai};
use crate::providers::{ProviderConfig, ProviderKind, default_base_url};

/// What a local-server probe could learn (null = the endpoint did not say).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProbeInfo {
    pub context_window: Option<u32>,
    pub slots_total: Option<u32>,
    /// The model the window belongs to, when the probe was model-scoped
    /// (Ollama `/api/show`). The frontend caches it alongside the window so
    /// `resolve_context_window` can refuse it for a different model. None =
    /// unscoped (llama.cpp `n_ctx` is server-wide).
    #[serde(default)]
    pub context_window_model: Option<String>,
    /// True when `context_window` is the value the server actually serves
    /// (llama.cpp `n_ctx`; Ollama runtime `num_ctx`). False = a declared
    /// model maximum (Ollama `*.context_length` fallback): reportable, but
    /// the frontend must NOT cache it — Ollama's default runtime is much
    /// smaller, so caching it would place the compaction trigger past the
    /// real overflow point.
    pub context_window_runtime: bool,
    /// True when a probe endpoint answered with a parseable body the probe
    /// did not recognize (schema drift). Distinct from "endpoint does not
    /// exist": the UI must not tell the user the server exposed nothing
    pub unrecognized_response: bool,
    /// True when the probe did not run at all (cloud provider kind, or the
    /// official OpenAI host): the UI must not report "probe found nothing"
    /// for a probe it never made.
    pub skipped: bool,
}

/// Live slot-usage measurement from a llama.cpp server's `GET /slots`
/// (Phase 1c): how much of the server's shared KV pool is currently taken —
/// by actively generating sequences AND by idle RETAINED sequences, which
/// keep holding their tokens until the server evicts them (verified under
/// load 2026-12-13: a finished task's `n_prompt_tokens` persists across
/// polls, and another app's session was observed retaining 34,908 tokens
/// between turns).
///
/// The server runs with `--kv-unified` (launch flags confirmed live), so the
/// pool is shared dynamically — this measurement is what tells the frontend
/// how much room other apps have already taken, instead of assuming a static
/// `n_ctx / slots` split.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SlotUsage {
    /// Slots reported in the response (sanity-capped; 0 when unrecognized).
    pub slots_total: u32,
    /// Slots actively generating (`is_processing`).
    pub slots_busy: u32,
    /// Slots holding pool space: busy, OR `n_prompt_tokens > 0` (a retained
    /// idle sequence still occupies KV). This is the "effective concurrent
    /// sequences" the window formula divides by.
    pub slots_used: u32,
    /// Total tokens held across all slots (Σ `n_prompt_tokens`).
    pub tokens_held: u64,
    /// The per-slot `n_ctx` every slot agrees on (Phase 3e — pool-mode
    /// verification), sanity-bounded like every probed value. `None` =
    /// unverifiable: a slot omits the key, values disagree, or one falls
    /// outside the sane range. The frontend compares it against the resolved
    /// per-slot window: a value at or below it means the server runs a static
    /// `n_ctx / slots` split, the unified-pool premise of the window formula
    /// breaks, and the adjustment is refused.
    pub slot_ctx: Option<u64>,
    /// True when the response was a `/slots`-shaped array the parser
    /// understood. False = unreachable endpoint or schema drift: the caller
    /// must treat this as "no measurement" (never fold a guess into the
    /// window).
    pub recognized: bool,
}

/// Sanity bounds for probed values: a broken or hostile server must not be
/// able to install a window/slot count that breaks the governor or makes
/// auto-compaction fire on every turn (global rule §5C: never trust
/// backend-supplied data).
const MIN_CONTEXT_WINDOW: u32 = 1_024;
const MAX_CONTEXT_WINDOW: u32 = 100_000_000;
const MAX_SLOTS: u32 = 1_024;

/// Heuristic context windows for the official endpoints (tokens).
///
/// These are documented heuristics, not guarantees — the user override on the
/// provider record always wins, and compaction fires at 70%, so a slightly
/// wrong window errs toward compacting early (safe) rather than overflowing.
const ANTHROPIC_WINDOW: u32 = 200_000;
const GEMINI_WINDOW: u32 = 1_000_000;
const GEMINI_LEGACY_WINDOW: u32 = 32_768;
const OPENAI_GPT5_WINDOW: u32 = 400_000;
const OPENAI_O_SERIES_WINDOW: u32 = 200_000;
// The documented small-window exceptions in the o series (o1-mini,
// o1-preview, o3-mini): 128k, not 200k — overestimating would delay the
// trigger past the real overflow point.
const OPENAI_O_SMALL_WINDOW: u32 = 128_000;
const OPENAI_GPT41_WINDOW: u32 = 1_000_000;
const OPENAI_GPT4_WINDOW: u32 = 128_000;
const OPENAI_GPT35_WINDOW: u32 = 16_385;

/// Whether `base_url` points at the official host of `kind` — or is unset,
/// in which case the protocol default applies (Anthropic/Gemini default to
/// their official APIs; OpenAI-compatible defaults to a local server, which
/// is NOT official). A custom base means a proxy or self-hosted endpoint: it
/// must not inherit the official endpoint's table knowledge: such a proxy
/// typically serves a much smaller context, and the 70% trigger would fire
/// far past the real overflow point.
fn is_official_endpoint(kind: ProviderKind, base_url: Option<&str>) -> bool {
    let Some(base) = base_url else {
        return kind != ProviderKind::OpenAiCompat;
    };
    // The OpenAI case delegates to `is_official_openai`: ONE copy of the "is
    // this api.openai.com" rule — two copies could drift, leaving
    // `probe_skipped` and `known_context_window` disagreeing about a base
    // Same parse posture: userinfo, ports and paths are
    // ignored; an unparseable URL is "not official" (the safe default).
    if kind == ProviderKind::OpenAiCompat {
        return is_official_openai(base);
    }
    let host = reqwest::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let official = match kind {
        ProviderKind::Anthropic => "api.anthropic.com",
        ProviderKind::Gemini => "generativelanguage.googleapis.com",
        // Unreachable — delegated above; the arm keeps the match exhaustive.
        ProviderKind::OpenAiCompat => "api.openai.com",
    };
    host.is_some_and(|h| h == official)
}

/// Heuristic context window for a model, or None when the app has no
/// reliable knowledge of it (self-hosted endpoints, unknown models).
pub fn known_context_window(
    kind: ProviderKind,
    model: &str,
    base_url: Option<&str>,
) -> Option<u32> {
    // Table knowledge for the official endpoints only:
    // every kind is gated on its official host, not just OpenAI.
    if !is_official_endpoint(kind, base_url) {
        return None;
    }
    match kind {
        // Every current Claude model is 200k; the 1M tier is an opt-in beta
        // request parameter, not the default window.
        ProviderKind::Anthropic => Some(ANTHROPIC_WINDOW),
        ProviderKind::Gemini => {
            // The API's own model IDs carry a `models/` prefix; list_models
            // strips it, but a hand-entered ID keeps it — strip before the
            // family checks so both forms classify the same: `models/gemini-1.0-pro`
            // would otherwise get the 1M window instead of the legacy one.
            let m = model.trim().to_ascii_lowercase();
            let m = m.strip_prefix("models/").unwrap_or(&m);
            if m.starts_with("gemini-1.0") || m == "gemini-pro" || m.starts_with("gemini-pro-") {
                Some(GEMINI_LEGACY_WINDOW)
            } else if m.starts_with("gemini-") {
                Some(GEMINI_WINDOW)
            } else {
                // The API serves other families too (gemma, …) with far
                // smaller windows: unknown, not the Gemini million — a
                // window assumed too large compacts too late.
                None
            }
        }
        ProviderKind::OpenAiCompat => openai_family_window(model),
    }
}

/// Model-family window for api.openai.com models (prefix heuristics).
fn openai_family_window(model: &str) -> Option<u32> {
    let m = model.trim().to_ascii_lowercase();
    // Reasoning generations: the shared o-series grammar (is_o_series_model
    // in providers/openai_compat — ONE copy, so this table and the
    // developer-vs-system role decision cannot disagree about a generation;
    // with the documented small-window exceptions checked first — o3-mini is
    // 128k like o1-mini/o1-preview, NOT the o-series 200k.
    if m.starts_with("o1-mini") || m.starts_with("o1-preview") || m.starts_with("o3-mini") {
        return Some(OPENAI_O_SMALL_WINDOW);
    }
    if is_o_series_model(&m) {
        return Some(OPENAI_O_SERIES_WINDOW);
    }
    // gpt family: match the remainder after "gpt-" — gpt-4.1 vs gpt-4 is
    // only distinguishable by the dotted suffix, which a segment split loses.
    if let Some(rest) = m.strip_prefix("gpt-") {
        return if rest.starts_with('5') || rest.starts_with('6') {
            Some(OPENAI_GPT5_WINDOW)
        } else if rest.starts_with("4.1-mini") || rest.starts_with("4.1-nano") {
            // gpt-4.1-mini / gpt-4.1-nano are 128k models, NOT the 1M of the
            // full gpt-4.1 — checked before the family window, same exception
            // shape as o1-mini above.
            Some(OPENAI_GPT4_WINDOW)
        } else if rest.starts_with("4.1") {
            Some(OPENAI_GPT41_WINDOW)
        } else if rest.starts_with('4') {
            Some(OPENAI_GPT4_WINDOW)
        } else if rest.starts_with("3.5") {
            Some(OPENAI_GPT35_WINDOW)
        } else {
            None
        };
    }
    // ChatGPT-flavoured aliases follow their base family.
    if let Some(rest) = m.strip_prefix("chatgpt-")
        && rest.starts_with("4o")
    {
        return Some(OPENAI_GPT4_WINDOW);
    }
    None
}

/// Resolves the context window for a turn: user override (or a previously
/// probed value cached on the record) first, then the heuristic table.
///
/// Pure — no network — so the frontend can call it on every provider/model
/// change without latency. The probe ( [`probe_server`] ) is a separate,
/// explicit action.
#[tauri::command]
pub fn resolve_context_window(config: ProviderConfig, model: String) -> Option<u32> {
    // Overrides carry the same sanity bounds as probed values: a zero (or
    // absurd) override would make the compaction trigger fire on every turn
    // (or never), and a mistyped huge number would silently disable
    // auto-compaction forever. Out-of-range overrides fall
    // back to the table — the frontend form also validates the range.
    //
    // A model-stamped window is refused for a different model: Ollama's
    // /api/show answers for ONE model and conversations can override the
    // model per conversation — a window probed for `qwen3:32b` (40k) must
    // not budget a `llama3.1:8b` (8k) history, or the trigger fires past
    // the real overflow point. An unstamped value (manual override,
    // llama.cpp's server-wide n_ctx) applies to every model. A refused
    // window falls through to the table — None for local servers, i.e. the
    // explicit "window unknown" posture.
    let stamp_matches = match config.context_window_model.as_deref().map(str::trim) {
        None | Some("") => true,
        Some(stamped) => stamped.eq_ignore_ascii_case(model.trim()),
    };
    config
        .context_window
        .filter(|n| *n >= MIN_CONTEXT_WINDOW && *n <= MAX_CONTEXT_WINDOW)
        .filter(|_| stamp_matches)
        .or_else(|| known_context_window(config.kind, &model, config.base_url.as_deref()))
}

/// Probes a local OpenAI-compatible server for its context window and slot
/// capacity (llama.cpp `/props`, then Ollama `/api/show`).
///
/// Best-effort: an endpoint that does not expose either stays None (the user
/// override and the heuristic table still apply). Probes carry no API key,
/// are bounded by a short timeout and a response cap, and parsed values are
/// sanity-bounded before they can reach the governor or the compaction
/// trigger.
/// Whether the probe must be skipped entirely: cloud provider kinds have no
/// such endpoints, and the official OpenAI host does not serve /props or
/// /api/show either — probing it would waste two unauthenticated cloud
/// round-trips on every connection test.
fn probe_skipped(config: &ProviderConfig) -> bool {
    config.kind != ProviderKind::OpenAiCompat
        || crate::providers::openai_compat::is_official_openai(
            config
                .base_url
                .as_deref()
                .unwrap_or(default_base_url(config.kind)),
        )
}

#[tauri::command]
pub async fn probe_server(config: ProviderConfig) -> Result<ProbeInfo, String> {
    if probe_skipped(&config) {
        return Ok(ProbeInfo {
            skipped: true,
            ..Default::default()
        });
    }
    let root = server_root(&config);
    // Client-level timeouts cover the whole request *including* the body
    // read: a per-request timeout around send() alone only bounds the
    // response headers, so a slow-drip endpoint could hang the probe (and
    // the provider-test spinner) forever.
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))?;

    // 1. llama.cpp server: GET /props. The REAL response nests the context
    //    under `default_generation_settings.n_ctx` and reports the slot count
    //    as `total_slots`. Both forms are read;
    //    the per-request window is n_ctx / slots (see llama_ctx_window).
    //    Anything unexpected here — connection error, broken/oversized/
    //    non-UTF-8 body — means "no info from llama.cpp" and falls through
    //    to the Ollama branch instead of aborting the whole probe. A 200 with
    //    a parseable but UNRECOGNIZED shape is
    //    remembered (`props_responded`): schema drift must not be reported
    //    as "the server exposed nothing".
    let mut props_responded = false;
    let url = format!("{root}/props");
    if let Ok(resp) = client.get(&url).send().await
        && resp.status().is_success()
    {
        // The server ANSWERED: remember it before reading the body. An
        // oversized or unparseable body then still reports "responded,
        // unrecognized" instead of the false "found nothing" — the 64 KiB cap
        // rejects before parsing).
        props_responded = true;
        if let Ok(text) = read_capped(resp).await
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        {
            let (context_window, slots_total) = llama_props_window(&value);
            let info = ProbeInfo {
                // Per-request window, not the server total.
                context_window,
                slots_total,
                // The context is the server-wide total: the window is NOT
                // model-scoped, so no stamp (a stamp would wrongly refuse it
                // for a different model served by the same server). It IS the
                // value the server serves: runtime.
                context_window_model: None,
                context_window_runtime: true,
                unrecognized_response: false,
                skipped: false,
            };
            if info.context_window.is_some() || info.slots_total.is_some() {
                return Ok(info);
            }
        }
    }

    // 2. Ollama: POST /api/show → context length in model info. Ollama exposes
    //    no slot count over the API; that stays manual. The model goes out
    //    under BOTH `name` and `model`: the request field has differed across
    //    Ollama releases and neither could be live-verified from here, while an
    //    unknown JSON field is simply ignored — so whichever the server expects
    //    lands and the other is dropped.
    let url = format!("{root}/api/show");
    // Best-effort like every other branch: a transport-level failure means
    // "no info from Ollama either", not a failed probe. A hard Err here
    // surfaces as NO probe result line at all (the UI swallows the rejection),
    // which is worse than an honest "found nothing" — and it broke the
    // documented contract that only client-init failure is fatal. The
    // llama.cpp branch above already falls through the same way.
    let resp = match client
        .post(&url)
        .json(&serde_json::json!({ "name": config.model, "model": config.model }))
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(_) => {
            return Ok(ProbeInfo {
                unrecognized_response: props_responded,
                ..Default::default()
            });
        }
    };
    if !resp.status().is_success() {
        // Neither endpoint yielded info: either the server is not one of the
        // two, or it answered with a shape the probe does not recognize —
        // the flag tells those apart for the UI.
        return Ok(ProbeInfo {
            unrecognized_response: props_responded,
            ..Default::default()
        });
    }
    // Best-effort like the llama.cpp branch: a broken/oversized/non-UTF-8
    // body means "no info from Ollama either", not a failed probe —
    // consistent with the function's best-effort contract.
    let Ok(text) = read_capped(resp).await else {
        return Ok(ProbeInfo {
            unrecognized_response: props_responded,
            ..Default::default()
        });
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(ProbeInfo {
            unrecognized_response: props_responded,
            ..Default::default()
        });
    };
    let (window, runtime) = match ollama_context_window(&value) {
        Some((w, r)) => (Some(w), r),
        None => (None, false),
    };
    Ok(ProbeInfo {
        context_window: window,
        slots_total: None,
        // The answer is for the ONE model asked about: stamp it so
        // resolve_context_window refuses the cached window for a different
        // model (conversations can override the model per conversation).
        context_window_model: Some(config.model.trim().to_string()),
        // Declared-only answers (no runtime num_ctx) are reportable but the
        // frontend must not cache them.
        context_window_runtime: runtime,
        // A 200 response we parsed but extracted no window from carries a shape
        // the probe does not recognize (schema drift, or a non-Ollama server on
        // this port) — report it as such instead of the false "found nothing"
        // — the /props fall-through's "neither form" case is flagged
        // unrecognized too. A real window means the
        // shape WAS recognized.
        unrecognized_response: window.is_none(),
        skipped: false,
    })
}

/// Measures the live slot occupancy of a local llama.cpp server
/// (`GET /slots`) — Phase 1c's real-time "how much of the shared KV pool is
/// already taken" signal. Same posture as [`probe_server`]: no API key, short
/// timeout, 64 KiB body cap, sanity-bounded values. Best-effort: any failure
/// (offline server, non-success status, oversized body, unrecognized shape)
/// is a `recognized: false` zero — never an error the caller must handle, and
/// never a number the window formula may trust.
#[tauri::command]
pub async fn probe_slot_usage(config: ProviderConfig) -> Result<SlotUsage, String> {
    if probe_skipped(&config) {
        return Ok(SlotUsage::default());
    }
    let root = server_root(&config);
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client init failed: {e}"))?;
    let url = format!("{root}/slots");
    let Ok(resp) = client.get(&url).send().await else {
        return Ok(SlotUsage::default());
    };
    if !resp.status().is_success() {
        return Ok(SlotUsage::default());
    }
    let Ok(text) = read_capped(resp).await else {
        return Ok(SlotUsage::default());
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(SlotUsage::default());
    };
    Ok(llama_slots_usage(&value))
}

/// Server root for native-API probes: the OpenAI base with a trailing
/// `/v1` (and slashes) removed — llama.cpp serves `/props` at the root,
/// Ollama `/api/show` likewise. The unset-base default comes from
/// `default_base_url` so the probe can never drift to a different port than
/// the real requests use.
fn server_root(config: &ProviderConfig) -> String {
    let base = config
        .base_url
        .as_deref()
        .unwrap_or(default_base_url(config.kind))
        .trim_end_matches('/')
        .to_string();
    base.strip_suffix("/v1").unwrap_or(&base).to_string()
}

/// Reads a probe response capped at 64 KiB (a local server should answer
/// these in well under a kilobyte; the cap bounds a broken/hostile endpoint).
/// Shared with the tools scanner (Phase 1b) — same cap, same rationale.
pub(crate) async fn read_capped(resp: reqwest::Response) -> Result<String, String> {
    use futures_util::StreamExt;
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    const CAP: u64 = 64 * 1024;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("probe stream interrupted: {e}"))?;
        if buf.len() as u64 + chunk.len() as u64 > CAP {
            return Err("probe response too large (> 64 KiB)".to_string());
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| "probe response was not valid UTF-8".to_string())
}

/// Sanity-bounds a probed context window.
fn sane_window(v: Option<u64>) -> Option<u32> {
    // Compare as u64 BEFORE the cast: `n as u32` wraps values above
    // u32::MAX back into the valid range (2^32 + 2048 would pass as 2048),
    // which would defeat the bounds the guard exists for.
    v.filter(|n| *n >= MIN_CONTEXT_WINDOW as u64 && *n <= MAX_CONTEXT_WINDOW as u64)
        .map(|n| n as u32)
}

/// Sanity-bounds a probed slot count.
fn sane_slots(v: Option<u64>) -> Option<u32> {
    v.filter(|n| *n >= 1 && *n <= MAX_SLOTS as u64)
        .map(|n| n as u32)
}

/// Per-request context window from llama.cpp `/props`: the server shares its
/// TOTAL `-c` context across the `n_parallel` decode slots, so each sequence
/// gets `n_ctx / n_parallel` tokens. Caching the total as the per-request
/// window would let auto-compaction fire many turns past the real per-slot
/// overflow point (a `-c 262144 -np 4` server reported as 262144 triggers at
/// 210k — four slots' worth of overflow). Both inputs are
/// sanity-bounded first and the quotient is bounded again, so a hostile
/// server still cannot install a window outside MIN..MAX.
fn llama_ctx_window(n_ctx: Option<u64>, n_parallel: Option<u32>) -> Option<u32> {
    let total = sane_window(n_ctx)?;
    let per_slot = match n_parallel {
        Some(np) if np >= 1 => total / np,
        _ => total,
    };
    // The quotient can fall below the sanity floor (many slots on a small
    // -c): reject to "unknown" like any out-of-range value — the user
    // override stays the reliable window there.
    if per_slot < MIN_CONTEXT_WINDOW {
        return None;
    }
    Some(per_slot)
}

/// Extracts the per-request context window and slot count from a llama.cpp
/// `/props` response. The live response nests the
/// context under `default_generation_settings.n_ctx` and reports slots as
/// `total_slots`; the flat `n_ctx`/`n_parallel` keys are kept as a fallback
/// for other builds. Returns (window, slots) — both None when the response
/// carries neither form (the caller then flags it as unrecognized).
fn llama_props_window(value: &serde_json::Value) -> (Option<u32>, Option<u32>) {
    let n_ctx = value
        .get("default_generation_settings")
        .and_then(|s| s.get("n_ctx"))
        .or_else(|| value.get("n_ctx"))
        .and_then(serde_json::Value::as_u64);
    let n_parallel = value
        .get("total_slots")
        .or_else(|| value.get("n_parallel"))
        .and_then(serde_json::Value::as_u64);
    let slots_total = sane_slots(n_parallel);
    (llama_ctx_window(n_ctx, slots_total), slots_total)
}

/// Extracts the live pool occupancy from a `GET /slots` response body. The
/// live shape (verified under load 2026-12-13) is an array of slot objects
/// carrying `is_processing` plus the prompt-token counters; `n_prompt_tokens`
/// is the slot's FULL held sequence (prompt + decoded tokens, and it persists
/// after the task ends — a retained idle sequence still occupies the unified
/// KV pool). This build has NO `size` field; an earlier probe note claiming
/// one was wrong for it, so the marker gate keys on the fields that are
/// actually there. A non-array body, or one where no object carries the slot
/// marker, is "unrecognized" — a foreign endpoint on this port must not be
/// read as slot data. Per-slot token counts are clamped to the sanity ceiling
/// (a broken/hostile server cannot install an absurd held total) and the
/// counts are capped at MAX_SLOTS.
fn llama_slots_usage(value: &serde_json::Value) -> SlotUsage {
    let Some(slots) = value.as_array() else {
        return SlotUsage::default();
    };
    // The marker requires BOTH fields the parser actually reads, AND that
    // they PARSE: a build reporting only `n_prompt_tokens_processed`, or one
    // carrying the keys with null values (a drifted build, a proxy, a foreign
    // service), would pass an existence-only gate but yield every count as
    // zero — a silent "recognized" measurement with no signal, which would
    // lift the window as if the pool were empty. Such shapes stay
    // unrecognized (the caller falls back), which is the safe direction.
    let marked = slots.iter().any(|s| {
        s.get("is_processing")
            .and_then(serde_json::Value::as_bool)
            .is_some()
            && s.get("n_prompt_tokens")
                .and_then(serde_json::Value::as_u64)
                .is_some()
    });
    if !marked {
        return SlotUsage::default();
    }
    // EVERY slot carrying a marker key must parse it: one drifted or proxied
    // slot reporting a float/string/null token count would pass the
    // one-slot gate above while its counters silently read 0 — under-counting
    // the held pool, lifting the window and re-opening the overflow the
    // measurement exists to prevent. An unparseable counter anywhere
    // invalidates the whole response (the caller falls back to the static
    // posture). A key missing entirely stays tolerated (older builds may omit
    // a counter; the loop below reads it as 0).
    let all_parse = slots.iter().all(|s| {
        s.get("is_processing").is_none_or(|v| v.as_bool().is_some())
            && s.get("n_prompt_tokens")
                .is_none_or(|v| v.as_u64().is_some())
    });
    if !all_parse {
        return SlotUsage::default();
    }
    let mut busy = 0u32;
    let mut used = 0u32;
    let mut held = 0u64;
    // Phase 3e pool-mode signal: the per-slot `n_ctx`. EVERY slot must report
    // a parseable, sane value and they must all agree — an omitted key (older
    // build), a disagreeing or out-of-range value (drift, proxy, hostile
    // server) makes the mode unverifiable (`None`), and the frontend keeps
    // the static posture for multi-slot records.
    let mut slot_ctx: Option<u64> = None;
    let mut ctx_unverifiable = false;
    for s in slots {
        let is_busy = s
            .get("is_processing")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        // Missing counters read as 0 (an older build may omit them); a busy
        // slot still counts as used even with no token field.
        let tokens = s
            .get("n_prompt_tokens")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            .min(MAX_CONTEXT_WINDOW as u64);
        if is_busy {
            busy += 1;
        }
        if is_busy || tokens > 0 {
            used += 1;
        }
        held = held.saturating_add(tokens);
        match s.get("n_ctx").and_then(serde_json::Value::as_u64) {
            Some(n) => match sane_window(Some(n)) {
                Some(bounded) => match slot_ctx {
                    None => slot_ctx = Some(u64::from(bounded)),
                    Some(prev) if prev != u64::from(bounded) => ctx_unverifiable = true,
                    _ => {}
                },
                None => ctx_unverifiable = true,
            },
            None => ctx_unverifiable = true,
        }
    }
    let total = (slots.len() as u32).min(MAX_SLOTS);
    SlotUsage {
        slots_total: total,
        slots_busy: busy.min(total),
        slots_used: used.min(total),
        tokens_held: held,
        slot_ctx: if ctx_unverifiable { None } else { slot_ctx },
        recognized: true,
    }
}

/// Extracts the context length from an Ollama `/api/show` response, in
/// trust order — every RUNTIME source before every DECLARED one, so a
/// configured context is never shadowed by the model's maximum:
/// 1. top-level `num_ctx` — the runtime context the server serves,
/// 2. `num_ctx` inside the Modelfile `parameters` string — the context the
///    model was actually configured with (also runtime),
/// 3. a declared `context_length` — top-level, or `*.context_length` under
///    `model_info`/`modelinfo`: the model's maximum.
///
/// Returns the context window AND whether it is the value the server
/// actually SERVES (runtime). A `num_ctx` value (top-level or Modelfile
/// parameter) is runtime; a `context_length` value is ALWAYS declared — the
/// field NAME, not its position, decides the trust.
///
/// Known limitation, surfaced instead of silently cached: a declared
/// `context_length` is the model's *maximum*, not necessarily the server's
/// runtime context — Ollama's default runtime is much smaller, so a large
/// declared window can overestimate what the server actually serves.
/// Declared-only values are reported to the user (with an explicit hint) but
/// the frontend never caches them as the window; users who raise the runtime
/// without a Modelfile should set the provider override.
fn ollama_context_window(value: &serde_json::Value) -> Option<(u32, bool)> {
    // Top-level `num_ctx`: the context the server was configured to SERVE —
    // runtime, cacheable.
    if let Some(n) = sane_window(value.get("num_ctx").and_then(serde_json::Value::as_u64)) {
        return Some((n, true));
    }
    // Modelfile parameters: "… num_ctx 8192 …" (the PARAMETER keyword, when
    // present, is just another token before it). A RUNTIME value — checked
    // before any declared `context_length` so a configured context is never
    // shadowed by the model's maximum.
    if let Some(params) = value.get("parameters").and_then(serde_json::Value::as_str) {
        let tokens: Vec<&str> = params.split_whitespace().collect();
        for (i, tok) in tokens.iter().enumerate() {
            if *tok == "num_ctx"
                && let Some(n) = tokens.get(i + 1).and_then(|v| v.parse::<u64>().ok())
                && let Some(w) = sane_window(Some(n))
            {
                return Some((w, true));
            }
        }
    }
    // Declared `context_length` (top-level): the model's maximum, the same
    // trust as the `model_info` variant below — NOT runtime, so reported but
    // never cached — trusting a declared maximum as runtime could fire the
    // compaction trigger past the real overflow point. Field
    // NAME decides trust, not position: `num_ctx` is runtime everywhere,
    // `context_length` is declared everywhere.
    if let Some(n) = sane_window(
        value
            .get("context_length")
            .and_then(serde_json::Value::as_u64),
    ) {
        return Some((n, false));
    }
    for map_key in ["model_info", "modelinfo"] {
        let Some(map) = value.get(map_key).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (k, v) in map {
            if (k.ends_with(".context_length") || k == "context_length")
                && let Some(n) = sane_window(v.as_u64())
            {
                return Some((n, false));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The /props key extraction reads the LIVE response shape (context nested
    /// under `default_generation_settings`, slots as `total_slots`) with the
    /// flat keys as fallback for other builds.
    #[test]
    fn llama_props_reads_the_real_response_shape() {
        let nested: serde_json::Value = serde_json::json!({
            "build_info": {},
            "default_generation_settings": { "n_ctx": 262144 },
            "total_slots": 4
        });
        assert_eq!(llama_props_window(&nested), (Some(65_536), Some(4)));
        // Flat form (other builds): still understood.
        let flat: serde_json::Value = serde_json::json!({ "n_ctx": 8192, "n_parallel": 2 });
        assert_eq!(llama_props_window(&flat), (Some(4096), Some(2)));
        // Nested window, flat slots — mixed forms combine.
        let mixed: serde_json::Value = serde_json::json!({
            "default_generation_settings": { "n_ctx": 16384 },
            "n_parallel": 2
        });
        assert_eq!(llama_props_window(&mixed), (Some(8192), Some(2)));
        // Neither form: no info — the caller flags the response as
        // unrecognized instead of reporting "found nothing".
        let unknown: serde_json::Value = serde_json::json!({ "ui_config": {} });
        assert_eq!(llama_props_window(&unknown), (None, None));
    }

    /// Per-slot window from llama.cpp /props: the server
    /// shares the total `-c` context across its parallel decode slots.
    #[test]
    fn llama_ctx_window_is_per_parallel_slot() {
        // -c 262144 -np 4: each slot gets 65536, not 262144.
        assert_eq!(llama_ctx_window(Some(262_144), Some(4)), Some(65_536));
        // One slot: the total is the per-request window.
        assert_eq!(llama_ctx_window(Some(8_192), Some(1)), Some(8_192));
        // No slot report: the total stands (no split is known).
        assert_eq!(llama_ctx_window(Some(8_192), None), Some(8_192));
        // Out-of-range totals are rejected before the split.
        assert_eq!(llama_ctx_window(Some(10), None), None);
        // A quotient below the sanity floor stays "unknown".
        assert_eq!(llama_ctx_window(Some(2_048), Some(4)), None);
    }

    /// The shared o-series grammar: the window table and
    /// the developer-vs-system role decision use ONE predicate, so a future
    /// generation (o10) cannot be classified differently by the two.
    #[test]
    fn o_series_window_matches_the_shared_grammar() {
        assert_eq!(openai_family_window("o3"), Some(OPENAI_O_SERIES_WINDOW));
        // o3-mini is a documented 128k exception like o1-mini/o1-preview —
        // NOT the o-series 200k; the 160k trigger would fire past the real 128k
        // overflow point.
        assert_eq!(openai_family_window("o3-mini"), Some(OPENAI_O_SMALL_WINDOW));
        // The documented exception keeps its own window.
        assert_eq!(openai_family_window("o1-mini"), Some(OPENAI_O_SMALL_WINDOW));
        assert_eq!(
            openai_family_window("o1-preview"),
            Some(OPENAI_O_SMALL_WINDOW)
        );
        // Two-digit future generation: o-series, not a gpt match.
        assert_eq!(openai_family_window("o10"), Some(OPENAI_O_SERIES_WINDOW));
        assert_eq!(openai_family_window("gpt-4o"), Some(OPENAI_GPT4_WINDOW));
        assert_eq!(openai_family_window("llama3.1"), None);
        // Leading-zero ids are not o-series — unknown window.
        assert_eq!(openai_family_window("o00"), None);
    }

    /// gpt-4.1-mini/nano are 128k, not the 1M of the full gpt-4.1 — the same
    /// exception shape as o1-mini.
    #[test]
    fn gpt_41_small_variants_keep_the_128k_window() {
        assert_eq!(openai_family_window("gpt-4.1"), Some(OPENAI_GPT41_WINDOW));
        assert_eq!(
            openai_family_window("gpt-4.1-mini"),
            Some(OPENAI_GPT4_WINDOW)
        );
        assert_eq!(
            openai_family_window("gpt-4.1-nano"),
            Some(OPENAI_GPT4_WINDOW)
        );
        assert_eq!(openai_family_window("gpt-4o"), Some(OPENAI_GPT4_WINDOW));
    }

    /// Hand-entered Gemini IDs keep the API's `models/` prefix — they must
    /// classify like the stripped form.
    #[test]
    fn gemini_models_prefix_is_stripped_before_the_family_checks() {
        assert_eq!(
            known_context_window(ProviderKind::Gemini, "models/gemini-1.0-pro", None),
            Some(GEMINI_LEGACY_WINDOW)
        );
        assert_eq!(
            known_context_window(ProviderKind::Gemini, "models/gemini-2.5-pro", None),
            Some(GEMINI_WINDOW)
        );
        // Another family behind the same API has no known window.
        assert_eq!(
            known_context_window(ProviderKind::Gemini, "gemma-3-27b-it", None),
            None
        );
    }

    /// The table only applies to the official endpoints: a self-hosted
    /// OpenAI-compatible base gets no guessed window (probe/override only).
    #[test]
    fn openai_table_needs_the_official_host() {
        assert!(
            known_context_window(
                ProviderKind::OpenAiCompat,
                "gpt-4o",
                Some("https://api.openai.com/v1")
            )
            .is_some()
        );
        assert!(
            known_context_window(
                ProviderKind::OpenAiCompat,
                "gpt-4o",
                Some("http://gx10:8088/v1")
            )
            .is_none()
        );
        // Lookalike host (role-heuristic regression): no table knowledge.
        assert!(
            known_context_window(
                ProviderKind::OpenAiCompat,
                "gpt-4o",
                Some("https://gw.corp.example/api.openai.com/v1")
            )
            .is_none()
        );
    }

    #[test]
    fn family_windows_match_the_documented_heuristics() {
        let w = |m: &str| {
            known_context_window(
                ProviderKind::OpenAiCompat,
                m,
                Some("https://api.openai.com/v1"),
            )
        };
        assert_eq!(w("gpt-5"), Some(OPENAI_GPT5_WINDOW));
        assert_eq!(w("gpt-5.1-codex"), Some(OPENAI_GPT5_WINDOW));
        assert_eq!(w("o3"), Some(OPENAI_O_SERIES_WINDOW));
        assert_eq!(w("o4-mini"), Some(OPENAI_O_SERIES_WINDOW));
        // Documented o-series exceptions: 128k, not 200k.
        assert_eq!(w("o1-mini"), Some(OPENAI_O_SMALL_WINDOW));
        assert_eq!(w("o1-preview"), Some(OPENAI_O_SMALL_WINDOW));
        assert_eq!(w("o3-mini"), Some(OPENAI_O_SMALL_WINDOW));
        assert_eq!(w("gpt-4.1"), Some(OPENAI_GPT41_WINDOW));
        assert_eq!(w("gpt-4o"), Some(OPENAI_GPT4_WINDOW));
        assert_eq!(w("gpt-3.5-turbo"), Some(OPENAI_GPT35_WINDOW));
        // Unknown families get no guess.
        assert_eq!(w("llama3.1"), None);
        assert_eq!(w("gpt-oss-120b"), None);
    }

    #[test]
    fn anthropic_and_gemini_have_fixed_windows() {
        assert_eq!(
            known_context_window(ProviderKind::Anthropic, "claude-opus-5-5", None),
            Some(ANTHROPIC_WINDOW)
        );
        assert_eq!(
            known_context_window(ProviderKind::Gemini, "gemini-2.5-pro", None),
            Some(GEMINI_WINDOW)
        );
        assert_eq!(
            known_context_window(ProviderKind::Gemini, "gemini-1.0-pro", None),
            Some(GEMINI_LEGACY_WINDOW)
        );
    }

    /// A custom base_url means proxy/self-hosted: no table knowledge for
    /// ANY kind — the official windows would fire the compaction trigger far
    /// past a proxy's real overflow point.
    #[test]
    fn proxies_get_no_table_knowledge() {
        assert_eq!(
            known_context_window(
                ProviderKind::Anthropic,
                "claude-opus-5-5",
                Some("https://proxy.corp.example/anthropic")
            ),
            None
        );
        assert_eq!(
            known_context_window(
                ProviderKind::Gemini,
                "gemini-2.5-pro",
                Some("http://localhost:8080/gemini")
            ),
            None
        );
        // The official host spelled explicitly still gets the table.
        assert_eq!(
            known_context_window(
                ProviderKind::Anthropic,
                "claude-opus-5-5",
                Some("https://api.anthropic.com/v1")
            ),
            Some(ANTHROPIC_WINDOW)
        );
    }

    /// The user override (or a cached probe value) always wins over the table.
    #[test]
    fn override_wins_over_the_table() {
        let mut config = ProviderConfig {
            id: "p".into(),
            name: "n".into(),
            kind: ProviderKind::Anthropic,
            model: "claude-opus-5-5".into(),
            base_url: None,
            slots_total: None,
            instructions: None,
            context_window: Some(64_000),
            context_window_model: None,
            vision_override: None,
        };
        assert_eq!(
            resolve_context_window(config.clone(), "claude-opus-5-5".into()),
            Some(64_000)
        );
        config.context_window = None;
        assert_eq!(
            resolve_context_window(config, "claude-opus-5-5".into()),
            Some(ANTHROPIC_WINDOW)
        );
        // A zero override counts as "not set" — it must not install a
        // zero window that fires compaction on every turn.
        let mut zero = ProviderConfig {
            id: "p".into(),
            name: "n".into(),
            kind: ProviderKind::Anthropic,
            model: "claude-opus-5-5".into(),
            base_url: None,
            slots_total: None,
            instructions: None,
            context_window: Some(0),
            context_window_model: None,
            vision_override: None,
        };
        assert_eq!(
            resolve_context_window(zero.clone(), "claude-opus-5-5".into()),
            Some(ANTHROPIC_WINDOW)
        );
        zero.context_window = Some(64_000);
        assert_eq!(
            resolve_context_window(zero, "claude-opus-5-5".into()),
            Some(64_000)
        );
    }

    /// A model-stamped cached window (Ollama probe) is refused for a
    /// different model: conversations override the model
    /// per conversation, and a window probed for one model must not budget
    /// another's history. An unstamped value (manual override, llama.cpp's
    /// server-wide n_ctx) applies to every model.
    #[test]
    fn model_stamped_window_is_refused_for_other_models() {
        let mut config = ProviderConfig {
            id: "p".into(),
            name: "n".into(),
            kind: ProviderKind::OpenAiCompat,
            model: "qwen3:32b".into(),
            base_url: Some("http://gx10:11434/v1".into()),
            slots_total: None,
            instructions: None,
            context_window: Some(40_960),
            context_window_model: Some("qwen3:32b".into()),
            vision_override: None,
        };
        // Same model (any case/whitespace): honored.
        assert_eq!(
            resolve_context_window(config.clone(), " QWEN3:32B ".into()),
            Some(40_960)
        );
        // Different model: refused — and no table for a self-hosted server,
        // so the window stays unknown (the explicit "window unknown"
        // posture) instead of budgeting against the wrong size.
        assert_eq!(
            resolve_context_window(config.clone(), "llama3.1:8b".into()),
            None
        );
        // Unstamped (manual override / server-wide n_ctx): every model.
        config.context_window_model = None;
        assert_eq!(
            resolve_context_window(config, "llama3.1:8b".into()),
            Some(40_960)
        );
    }

    #[test]
    fn probe_root_strips_the_v1_suffix() {
        let mut config = ProviderConfig {
            id: "p".into(),
            name: "n".into(),
            kind: ProviderKind::OpenAiCompat,
            model: "m".into(),
            base_url: Some("http://gx10:8088/v1/".into()),
            slots_total: None,
            instructions: None,
            context_window: None,
            context_window_model: None,
            vision_override: None,
        };
        assert_eq!(server_root(&config), "http://gx10:8088");
        config.base_url = Some("http://gx10:8088".into());
        assert_eq!(server_root(&config), "http://gx10:8088");
    }

    #[test]
    fn probed_values_are_sanity_bounded() {
        assert_eq!(sane_window(Some(262_144)), Some(262_144));
        assert_eq!(sane_window(Some(10)), None); // absurdly small
        assert_eq!(sane_window(Some(u64::from(MAX_CONTEXT_WINDOW) + 1)), None);
        // u32 wrap-around regression: 2^32 + 2048 truncates to 2048 via
        // `as u32`, which would sneak past the bounds if compared post-cast.
        assert_eq!(sane_window(Some((1u64 << 32) | 2048)), None);
        assert_eq!(sane_slots(Some(4)), Some(4));
        assert_eq!(sane_slots(Some(0)), None);
        assert_eq!(sane_slots(Some(99_999)), None);
    }

    #[test]
    fn ollama_show_shapes_are_understood() {
        // The second element is "runtime" (the value the server actually
        // serves) vs "declared" (the model maximum — reportable, never
        // cached as the window).
        let top: serde_json::Value = serde_json::json!({ "num_ctx": 8192 });
        assert_eq!(ollama_context_window(&top), Some((8192, true)));
        // A top-level context_length is DECLARED (the model maximum), the same
        // trust as the model_info variant — NOT runtime.
        let top_declared: serde_json::Value = serde_json::json!({ "context_length": 200000 });
        assert_eq!(ollama_context_window(&top_declared), Some((200000, false)));
        // A configured runtime num_ctx wins over a declared context_length even
        // though the declared one would sort first — runtime sources are
        // checked before declared ones.
        let runtime_wins: serde_json::Value = serde_json::json!({
            "context_length": 200000,
            "parameters": "PARAMETER num_ctx 8192"
        });
        assert_eq!(ollama_context_window(&runtime_wins), Some((8192, true)));
        let old: serde_json::Value = serde_json::json!({
            "model_info": { "general.architecture": "qwen", "qwen.context_length": 32768 }
        });
        assert_eq!(ollama_context_window(&old), Some((32768, false)));
        let new: serde_json::Value = serde_json::json!({
            "modelinfo": { "qwen3.context_length": 40960 }
        });
        assert_eq!(ollama_context_window(&new), Some((40960, false)));
        // Unbounded values from a broken server are rejected, not trusted.
        let absurd: serde_json::Value = serde_json::json!({ "num_ctx": 1 });
        assert_eq!(ollama_context_window(&absurd), None);
        assert_eq!(ollama_context_window(&serde_json::json!({})), None);
        // Modelfile parameters carry the runtime context (with or without
        // the PARAMETER keyword); they win over the declared model metadata.
        let modelfile: serde_json::Value = serde_json::json!({
            "parameters": "temperature 0.7\nPARAMETER num_ctx 16384\nstop <|end|>",
            "modelinfo": { "qwen3.context_length": 40960 }
        });
        assert_eq!(ollama_context_window(&modelfile), Some((16384, true)));
        // A garbage num_ctx value in the parameters falls through, not poison
        // — to the DECLARED value, which stays uncached.
        let garbage: serde_json::Value = serde_json::json!({
            "parameters": "num_ctx lots",
            "modelinfo": { "qwen3.context_length": 40960 }
        });
        assert_eq!(ollama_context_window(&garbage), Some((40960, false)));
    }

    /// The probe only runs for self-hosted OpenAI-compatible servers: cloud
    /// kinds and the official OpenAI host are skipped (no /props, no
    /// /api/show there — probing would waste cloud round-trips).
    #[test]
    fn probe_skips_cloud_and_official_hosts() {
        let base = |kind: ProviderKind, url: Option<&str>| ProviderConfig {
            id: "p".into(),
            name: "n".into(),
            kind,
            model: "m".into(),
            base_url: url.map(str::to_string),
            slots_total: None,
            instructions: None,
            context_window: None,
            context_window_model: None,
            vision_override: None,
        };
        assert!(probe_skipped(&base(ProviderKind::Anthropic, None)));
        assert!(probe_skipped(&base(ProviderKind::Gemini, None)));
        assert!(probe_skipped(&base(
            ProviderKind::OpenAiCompat,
            Some("https://api.openai.com/v1")
        )));
        assert!(!probe_skipped(&base(
            ProviderKind::OpenAiCompat,
            Some("http://gx10:8088/v1")
        )));
        // No base_url = the localhost default: a local server, probe it.
        assert!(!probe_skipped(&base(ProviderKind::OpenAiCompat, None)));
    }

    /// Fixture from the live idle capture (2026-12-13): four slots, one
    /// holding 34,908 tokens from a previous task (another app's session
    /// between turns) — idle-retained sequences occupy the pool and MUST
    /// count as used.
    #[test]
    fn slots_usage_counts_idle_retained_sequences() {
        let live: serde_json::Value = serde_json::json!([
            { "id": 0, "n_ctx": 262144, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 },
            { "id": 1, "n_ctx": 262144, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 },
            { "id": 2, "n_ctx": 262144, "is_processing": false, "n_prompt_tokens": 34908, "n_prompt_tokens_processed": 0 },
            { "id": 3, "n_ctx": 262144, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 }
        ]);
        let u = llama_slots_usage(&live);
        assert!(u.recognized);
        assert_eq!(u.slots_total, 4);
        assert_eq!(u.slots_busy, 0);
        assert_eq!(u.slots_used, 1);
        assert_eq!(u.tokens_held, 34_908);
    }

    /// Fixture from the live mid-generation capture: a 1024-token prompt is
    /// being decoded on slot 2 — `n_prompt_tokens` tracks prompt+decoded
    /// (1068 at 45 decoded) and `is_processing` marks the busy slot.
    #[test]
    fn slots_usage_counts_busy_slot_under_load() {
        let live: serde_json::Value = serde_json::json!([
            { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 },
            { "id": 1, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 },
            { "id": 2, "is_processing": true, "n_prompt_tokens": 1068, "n_prompt_tokens_processed": 1024 },
            { "id": 3, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 }
        ]);
        let u = llama_slots_usage(&live);
        assert!(u.recognized);
        assert_eq!(u.slots_busy, 1);
        assert_eq!(u.slots_used, 1);
        assert_eq!(u.tokens_held, 1_068);
    }

    /// Semantics verified under load: after the task completes the sequence
    /// is RETAINED (`is_processing` false, `n_prompt_tokens` stays at
    /// prompt+completion = 1151) — retained KV still occupies the pool, so
    /// the slot keeps counting as used.
    #[test]
    fn retained_sequence_after_completion_still_counts_as_used() {
        let live: serde_json::Value = serde_json::json!([
            { "id": 2, "is_processing": false, "n_prompt_tokens": 1151, "n_prompt_tokens_processed": 0 }
        ]);
        let u = llama_slots_usage(&live);
        assert!(u.recognized);
        assert_eq!(u.slots_busy, 0);
        assert_eq!(u.slots_used, 1);
        assert_eq!(u.tokens_held, 1_151);
    }

    /// Busy and retained slots combine: `slots_used` counts both,
    /// `slots_busy` only the generating one.
    #[test]
    fn slots_usage_mixes_busy_and_retained_slots() {
        let live: serde_json::Value = serde_json::json!([
            { "id": 0, "is_processing": true, "n_prompt_tokens": 2048, "n_prompt_tokens_processed": 2048 },
            { "id": 1, "is_processing": false, "n_prompt_tokens": 5000, "n_prompt_tokens_processed": 0 },
            { "id": 2, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 },
            { "id": 3, "is_processing": false, "n_prompt_tokens": 0, "n_prompt_tokens_processed": 0 }
        ]);
        let u = llama_slots_usage(&live);
        assert_eq!(u.slots_busy, 1);
        assert_eq!(u.slots_used, 2);
        assert_eq!(u.tokens_held, 7_048);
    }

    /// A foreign body on the /slots path (non-array, empty array, or an
    /// array whose objects lack the slot marker) is "unrecognized" — a
    /// different service on this port must not be read as slot data.
    #[test]
    fn foreign_or_markerless_shapes_are_unrecognized() {
        for body in [
            serde_json::json!({ "models": [] }),
            serde_json::json!("slots"),
            serde_json::json!([]),
            serde_json::json!([ { "id": 0, "name": "web" } ]),
            // Marker keys present but null: an existence-only gate would read
            // this as a recognized, fully-free pool.
            serde_json::json!([ { "id": 0, "is_processing": null, "n_prompt_tokens": null } ]),
            serde_json::json!([ { "id": 0, "is_processing": true, "n_prompt_tokens": "10" } ]),
        ] {
            let u = llama_slots_usage(&body);
            assert!(!u.recognized);
            assert_eq!(u.tokens_held, 0);
        }
    }

    /// One unparseable counter invalidates the WHOLE response: a drifted or
    /// proxied shape reporting a float/string/null token count on SOME slots
    /// must not pass the one-slot marker gate while the bad slots silently
    /// read 0 (under-counted pool → lifted window → overflow).
    #[test]
    fn unparseable_counters_on_any_slot_invalidate_the_measurement() {
        let good = serde_json::json!({ "id": 0, "is_processing": false, "n_prompt_tokens": 100 });
        for bad in [
            serde_json::json!({ "id": 1, "is_processing": true, "n_prompt_tokens": 34908.5 }),
            serde_json::json!({ "id": 1, "is_processing": true, "n_prompt_tokens": "42" }),
            serde_json::json!({ "id": 1, "is_processing": true, "n_prompt_tokens": null }),
            serde_json::json!({ "id": 1, "is_processing": "yes", "n_prompt_tokens": 42 }),
        ] {
            let u = llama_slots_usage(&serde_json::json!([good.clone(), bad]));
            assert!(!u.recognized, "bad slot accepted: {bad}");
            assert_eq!(u.tokens_held, 0);
        }
    }

    /// Hostile values are clamped, not trusted: an absurd per-slot token
    /// count is capped at the window ceiling, and a slot list longer than
    /// MAX_SLOTS is capped too (global rule §5C).
    #[test]
    fn absurd_slot_values_are_clamped() {
        let huge: serde_json::Value = serde_json::json!([
            { "id": 0, "is_processing": false, "n_prompt_tokens": u64::MAX },
            { "id": 1, "is_processing": true, "n_prompt_tokens": 10 }
        ]);
        let u = llama_slots_usage(&huge);
        assert_eq!(u.tokens_held, MAX_CONTEXT_WINDOW as u64 + 10);
        assert_eq!(u.slots_used, 2);
        // Slot counts beyond the cap: counted, but the totals stay sane.
        let many: Vec<serde_json::Value> = (0..(MAX_SLOTS + 5))
            .map(|i| serde_json::json!({ "id": i, "is_processing": false, "n_prompt_tokens": 1 }))
            .collect();
        let u = llama_slots_usage(&serde_json::Value::Array(many));
        assert_eq!(u.slots_total, MAX_SLOTS);
        assert_eq!(u.slots_used, MAX_SLOTS);
    }

    /// Phase 3e: the per-slot `n_ctx` is the pool-mode signal. Reported only
    /// when EVERY slot carries a parseable, sane value and they all agree —
    /// a static-split server reports the per-slot value (Some(65536) for a
    /// `-c 262144 -np 4` split), a unified one the server-wide total; an
    /// omitted key, a disagreement, or an out-of-range value is unverifiable
    /// (None) and the frontend keeps the static posture.
    #[test]
    fn slots_usage_reports_the_agreed_per_slot_ctx() {
        let unified: serde_json::Value = serde_json::json!([
            { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": 262144 },
            { "id": 1, "is_processing": true, "n_prompt_tokens": 10, "n_ctx": 262144 }
        ]);
        assert_eq!(llama_slots_usage(&unified).slot_ctx, Some(262_144));

        // A static split: the parser still REPORTS the agreed value — the
        // mode judgment (compare against the resolved window) is the
        // frontend's, where the resolved window lives.
        let split: serde_json::Value = serde_json::json!([
            { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": 65536 },
            { "id": 1, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": 65536 }
        ]);
        assert_eq!(llama_slots_usage(&split).slot_ctx, Some(65_536));

        for (name, body) in [
            (
                "missing key",
                serde_json::json!([
                    { "id": 0, "is_processing": false, "n_prompt_tokens": 0 }
                ]),
            ),
            (
                "disagreeing values",
                serde_json::json!([
                    { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": 262144 },
                    { "id": 1, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": 65536 }
                ]),
            ),
            (
                "unparseable value",
                serde_json::json!([
                    { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": "262144" }
                ]),
            ),
            (
                "out-of-range value",
                serde_json::json!([
                    { "id": 0, "is_processing": false, "n_prompt_tokens": 0, "n_ctx": u64::MAX }
                ]),
            ),
        ] {
            let u = llama_slots_usage(&body);
            assert!(u.recognized, "{name}: response still recognized");
            assert_eq!(u.slot_ctx, None, "{name}");
        }
    }
}
