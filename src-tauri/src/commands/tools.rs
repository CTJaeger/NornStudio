//! Phase 1b — Local AI Tools Discovery.
//!
//! Scans the localhost default ports and the user-registered endpoints,
//! fingerprints the well-known local AI servers, and reports what runs and
//! which models it serves. Text servers (Ollama, llama.cpp, LM Studio and
//! any other OpenAI-compatible endpoint) can be turned into chat providers
//! by the frontend ("Use"); image/generation tools (ComfyUI, A1111/Forge,
//! Imagination Studio) are reported as capabilities for the skills/agent
//! layer.
//!
//! Security posture (ROADMAP Phase 1b review items):
//! - Only three endpoint sources are probed: localhost default ports,
//!   URLs the user registered explicitly,
//!   and the well-known tool ports of ONE host the user typed into the
//!   host-scan field (`scan_host` — tools on another machine are the normal
//!   case, not the exception). No subnet
//!   sweep, no external calls — LAN-local by construction.
//! - Every probe is a single short-timeout GET that carries no auth
//!   headers and follows no redirects (a registered URL is contacted
//!   exactly as typed); bodies are capped at 64 KiB via the shared
//!   `read_capped`. An identified server may get ONE follow-up models
//!   fetch, so the request count is bounded by the candidate count —
//!   closed ports fail on connection-refused without a timeout wait.
//! - API keys are never sent or stored here: discovery only. A registered
//!   tool's key travels through the normal provider keyring flow when the
//!   tool is used as a provider.
//!
//! Response shapes were verified against live servers:
//! ComfyUI `/system_stats` (0.46.3) and Imagination Studio's host-allow +
//! access-key gates (403 "host not allowed", 401 `"access":"key"`). The
//! Ollama / llama.cpp / LM Studio / A1111 shapes follow their documented
//! APIs; every parser is defensive — a missing field means "no detail",
//! never an error.

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Manager;

/// One discovered server. `tool` is a machine-readable id the frontend maps
/// to a display name; `capability` decides whether the row offers "Use"
/// (text → chat provider) or shows a generation-tool tag (image).
#[derive(Serialize, Clone)]
pub struct DiscoveredTool {
    /// Normalized server root — the dedupe key across scans.
    pub base_url: String,
    /// `ollama` | `llamacpp` | `lmstudio` | `openai` | `comfyui` | `a1111`
    /// | `imagination`.
    pub tool: String,
    /// `text` (chat models) or `image` (generation tool).
    pub capability: String,
    /// Served model ids (empty for generation tools), capped at
    /// [`MAX_MODELS`].
    pub models: Vec<String>,
    /// One-line server info (version, context window, device) or None.
    pub detail: Option<String>,
    /// True when the server answered but wants authentication (Imagination
    /// Studio's access key). Discovery never sends a key itself.
    pub auth_required: bool,
}

/// One scan run: everything found, when it finished, and how many candidate
/// endpoints were probed (the frontend shows this so a scan that found
/// nothing is distinguishable from a scan that never ran).
#[derive(Serialize)]
pub struct ScanReport {
    pub tools: Vec<DiscoveredTool>,
    /// Epoch milliseconds when the scan completed.
    pub scanned_at: u64,
    pub probed: usize,
}

/// (port hint, default port) for the localhost scan. The hint only labels
/// the generic OpenAI-compatible fallback on the well-known port (1234 is
/// LM Studio's default); identification itself is always by endpoint
/// fingerprint, never by port — a tool moved to another port is still found
/// when the user registers it.
const LOCAL_DEFAULTS: &[(&str, u16)] = &[
    ("ollama", 11434),
    ("lmstudio", 1234),
    ("llamacpp", 8080),
    ("comfyui", 8188),
    ("a1111", 7860),
    ("imagination", 7870),
];

/// Ports probed on a user-supplied host (`scan_host`): the well-known tool
/// ports plus 8088, a common llama.cpp alternative seen in the wild (the
/// user's gx10 runs it there — 2026-12-07). Identification is always by
/// endpoint fingerprint, never by port; an explicit port in the typed host
/// (`gx10:9000`) is probed on top of this list.
const HOST_PORTS: &[(&str, u16)] = &[
    ("ollama", 11434),
    ("lmstudio", 1234),
    ("llamacpp", 8080),
    ("llamacpp", 8088),
    ("comfyui", 8188),
    ("a1111", 7860),
    ("imagination", 7870),
];

/// Upper bound on user-registered bases per scan (bounds the fan-out of a
/// long registration list; the frontend keeps the list short in practice).
const MAX_EXTRA_BASES: usize = 32;
/// Upper bound on model ids kept per tool (a server with a huge model list
/// must not bloat the IPC payload).
const MAX_MODELS: usize = 64;
/// Upper bound on a registered base URL's length.
const MAX_BASE_LEN: usize = 256;
/// Concurrent candidate probes: enough to keep a scan quick, bounded so a
/// long registered list cannot open hundreds of sockets at once.
const CONCURRENT_PROBES: usize = 6;
/// Overall per-candidate deadline: the fingerprint chain is up to six GETs,
/// and a firewall that accepts connections but never answers would
/// otherwise hold a candidate for six full probe timeouts.
const CANDIDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// The scan HTTP client: short timeouts covering the whole request INCLUDING
/// the body read (same posture as the provider probe), no redirects (a
/// target is contacted exactly as typed — a redirect could bounce the probe
/// to an address the user never confirmed).
fn scan_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(4))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

#[tauri::command]
pub async fn scan_tools(extra_bases: Vec<String>) -> Result<ScanReport, String> {
    let client = scan_client()?;

    // Candidates: localhost defaults first, then the validated, deduped
    // user-registered bases.
    let mut candidates: Vec<(String, String)> = LOCAL_DEFAULTS
        .iter()
        .map(|(hint, port)| (format!("http://127.0.0.1:{port}"), (*hint).to_string()))
        .collect();
    let mut seen: std::collections::HashSet<String> =
        candidates.iter().map(|(b, _)| b.clone()).collect();
    for raw in extra_bases.iter().take(MAX_EXTRA_BASES) {
        if let Some(base) = normalize_base(raw)
            && seen.insert(base.clone())
        {
            candidates.push((base, "auto".to_string()));
        }
    }
    let probed = candidates.len();

    let mut tools: Vec<DiscoveredTool> = futures_util::stream::iter(candidates)
        .map(|(base, hint)| {
            let client = client.clone();
            async move {
                // A silent-drop candidate costs at most the deadline, never
                // the sum of its probe timeouts.
                tokio::time::timeout(CANDIDATE_TIMEOUT, probe_candidate(&client, &base, &hint))
                    .await
                    .unwrap_or_default()
            }
        })
        .buffer_unordered(CONCURRENT_PROBES)
        .collect::<Vec<Option<DiscoveredTool>>>()
        .await
        .into_iter()
        .flatten()
        .collect();
    // Stable display order regardless of probe completion order.
    tools.sort_by(|a, b| a.base_url.cmp(&b.base_url));

    Ok(ScanReport {
        tools,
        scanned_at: now_millis(),
        probed,
    })
}

/// Parses the host-scan input into (host, explicit port). Accepts a bare
/// host name or IP (`gx10`, `192.168.2.64`), one with a port (`gx10:8088`),
/// or a pasted URL (`http://gx10:8088/tools` — scheme and path dropped, the
/// host and any explicit port are what matter). Same input posture as
/// [`normalize_base`]: no whitespace/control characters, length-capped.
/// Returns None for anything unusable — the caller shows a clear message.
fn parse_host_input(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_BASE_LEN {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    // A bare "host" or "host:port" is not a valid URL on its own; give it
    // the http scheme so the url crate does the parsing (and IPv6 bracket
    // handling) for us. An https:// prefix is accepted but probed as http —
    // every tool we fingerprint serves plain http on the LAN.
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((host, url.port()))
}

/// Scans ONE user-supplied host for AI tools: the well-known tool ports
/// ([`HOST_PORTS`]) plus an explicit port from the input, each identified by
/// the same fingerprint chain as the localhost scan. Results are listed for
/// the user to register — nothing is persisted by a host scan itself.
#[tauri::command]
pub async fn scan_host(host: String) -> Result<ScanReport, String> {
    let (host, explicit_port) =
        parse_host_input(&host).ok_or("Invalid host — enter a name, IP, or http(s) URL.")?;
    let client = scan_client()?;

    let mut candidates: Vec<(String, String)> = HOST_PORTS
        .iter()
        .map(|(hint, port)| (format!("http://{host}:{port}"), (*hint).to_string()))
        .collect();
    let mut seen: std::collections::HashSet<u16> =
        HOST_PORTS.iter().map(|(_, port)| *port).collect();
    // A port the user typed explicitly is probed even when it is not a
    // known tool port (pasting `http://gx10:9000` must find what runs there).
    if let Some(port) = explicit_port
        && seen.insert(port)
    {
        candidates.push((format!("http://{host}:{port}"), "auto".to_string()));
    }
    let probed = candidates.len();

    let mut tools: Vec<DiscoveredTool> = futures_util::stream::iter(candidates)
        .map(|(base, hint)| {
            let client = client.clone();
            async move {
                tokio::time::timeout(CANDIDATE_TIMEOUT, probe_candidate(&client, &base, &hint))
                    .await
                    .unwrap_or_default()
            }
        })
        .buffer_unordered(CONCURRENT_PROBES)
        .collect::<Vec<Option<DiscoveredTool>>>()
        .await
        .into_iter()
        .flatten()
        .collect();
    tools.sort_by(|a, b| a.base_url.cmp(&b.base_url));

    Ok(ScanReport {
        tools,
        scanned_at: now_millis(),
        probed,
    })
}

/// Fingerprints one candidate: tries the known server endpoints in a fixed
/// order and returns on the first match. The order matters — Ollama answers
/// `/v1/models` too, so its distinctive `/api/tags` is checked before the
/// generic OpenAI-compatible fallback. Each step is a fast GET that fails on
/// 404/connection-refused, so the common case costs one or two requests per
/// candidate; only an identified server gets a follow-up models fetch.
async fn probe_candidate(
    client: &reqwest::Client,
    base: &str,
    hint: &str,
) -> Option<DiscoveredTool> {
    if let Some(tool) = probe_ollama(client, base).await {
        return Some(tool);
    }
    if let Some(tool) = probe_llamacpp(client, base).await {
        return Some(tool);
    }
    if let Some(tool) = probe_comfyui(client, base).await {
        return Some(tool);
    }
    if let Some(tool) = probe_a1111(client, base).await {
        return Some(tool);
    }
    if let Some(tool) = probe_imagination(client, base).await {
        return Some(tool);
    }
    probe_openai_compat(client, base, hint).await
}

/// GET a URL and parse a success response as JSON; anything else (transport
/// error, non-2xx, oversized body, non-JSON) is "no answer from this
/// endpoint" — a scan never aborts on one bad candidate.
async fn get_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = super::context::read_capped(resp).await.ok()?;
    serde_json::from_str(&text).ok()
}

/// Ollama: `GET /api/tags` → `{"models":[{"name":...}]}`.
async fn probe_ollama(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let v = get_json(client, &format!("{base}/api/tags")).await?;
    let models = string_array_field(&v, "models", "name");
    // A 200 JSON without a models array is not Ollama — fall through.
    if models.is_empty() && v.get("models").is_none() {
        return None;
    }
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "ollama".to_string(),
        capability: "text".to_string(),
        models,
        detail: None,
        auth_required: false,
    })
}

/// llama.cpp server: `GET /props` (the server-specific answer; the window
/// and slot fields mirror the provider probe's live-verified parsing). One
/// follow-up `/v1/models` fetch fills the model list — the server is
/// identified at this point, so this is not amplification.
async fn probe_llamacpp(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let v = get_json(client, &format!("{base}/props")).await?;
    // Require a llama.cpp-specific marker before claiming the identity:
    // `/props` is a plausible path for other services too (8080 is a common
    // dev-server port), and a generic JSON envelope must not be reported as
    // llama.cpp. Schema drift then falls through to the
    // generic /v1/models check instead of mislabeling.
    let has_marker = v.get("default_generation_settings").is_some()
        || v.get("n_ctx").is_some()
        || v.get("total_slots").is_some()
        || v.get("n_parallel").is_some();
    if !has_marker {
        return None;
    }
    let models = get_json(client, &format!("{base}/v1/models"))
        .await
        .map(|m| model_ids(&m))
        .unwrap_or_default();
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "llamacpp".to_string(),
        capability: "text".to_string(),
        models,
        detail: llama_detail(&v),
        auth_required: false,
    })
}

/// ComfyUI: `GET /system_stats` (shape verified live 2026-12-07:
/// `{"system":{"comfyui_version":...},"devices":[{"name","vram_total"}]}`).
async fn probe_comfyui(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let v = get_json(client, &format!("{base}/system_stats")).await?;
    if v.get("system").is_none() && v.get("devices").is_none() {
        return None;
    }
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "comfyui".to_string(),
        capability: "image".to_string(),
        models: vec![],
        detail: comfy_detail(&v),
        auth_required: false,
    })
}

/// A1111 / Forge: `GET /sdapi/v1/options` — a large options object whose
/// `sd_model_checkpoint` names the loaded checkpoint when one is set.
async fn probe_a1111(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let v = get_json(client, &format!("{base}/sdapi/v1/options")).await?;
    // Marker gate, same posture as llama.cpp: every real options answer
    // carries `sd_model_checkpoint` (null when no checkpoint is loaded) and
    // the generation settings; a generic envelope must not be reported as
    // A1111.
    let has_marker = v.get("sd_model_checkpoint").is_some() || v.get("samples_per_img").is_some();
    if !has_marker {
        return None;
    }
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "a1111".to_string(),
        capability: "image".to_string(),
        models: vec![],
        detail: v
            .get("sd_model_checkpoint")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        auth_required: false,
    })
}

/// Imagination Studio (gates verified live 2026-12-07): a 401 whose body
/// carries `"access":"key"` means the studio is reachable and wants its
/// access key once; a 403 is the studio's host allow-list refusing the
/// Host header — that host is NOT reportable (the studio itself declines to
/// be fingerprinted through it). Any other status is "not the studio".
async fn probe_imagination(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let resp = client.get(format!("{base}/api/state")).send().await.ok()?;
    let status = resp.status().as_u16();
    if status != 200 && status != 401 {
        return None;
    }
    let text = super::context::read_capped(resp).await.ok()?;
    let auth_required = if status == 200 {
        // An open studio still has to answer with a JSON OBJECT — a plain
        // 200 page or scalar/array body on this path is not the studio.
        let v: Value = serde_json::from_str(&text).ok()?;
        if !v.is_object() {
            return None;
        }
        false
    } else {
        studio_needs_key(&text)?
    };
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "imagination".to_string(),
        capability: "image".to_string(),
        models: vec![],
        detail: None,
        auth_required,
    })
}

/// Generic OpenAI-compatible server: `GET /v1/models` →
/// `{"data":[{"id":...}]}`. Reached only when no distinctive fingerprint
/// matched; the port hint labels LM Studio on its default port.
async fn probe_openai_compat(
    client: &reqwest::Client,
    base: &str,
    hint: &str,
) -> Option<DiscoveredTool> {
    // A registered URL may already carry the OpenAI mount
    // (`http://x:1234/v1`): probe the mount itself, never `/v1/v1/models`.
    let root = base.strip_suffix("/v1").unwrap_or(base);
    let v = get_json(client, &format!("{root}/v1/models")).await?;
    let models = model_ids(&v);
    if models.is_empty() {
        // A 200 without a data array is not a usable model list — not
        // reportable as a text tool.
        return None;
    }
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: if hint == "lmstudio" {
            "lmstudio"
        } else {
            "openai"
        }
        .to_string(),
        capability: "text".to_string(),
        models,
        detail: None,
        auth_required: false,
    })
}

/// Validates and normalizes a user-registered base URL: http(s) only, no
/// whitespace/control characters anywhere (an embedded separator could
/// smuggle a second request target past validation), a non-empty host, and
/// a length cap. Returns the URL with any trailing slash removed, so
/// `http://x:1/` and `http://x:1` dedupe to one entry.
fn normalize_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_BASE_LEN {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    if url.host_str().is_none_or(|h| h.is_empty()) {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

/// Model ids from an OpenAI-shaped `{"data":[{"id":...}]}` response.
fn model_ids(v: &Value) -> Vec<String> {
    string_array_field(v, "data", "id")
}

/// Reads `v[outer][][inner]` as a list of non-empty strings, deduped and
/// capped at [`MAX_MODELS`]; malformed entries are skipped, never fatal.
/// The dedupe matters downstream: the view renders the list as a keyed
/// `{#each}`, and duplicate ids would break its reconciliation.
fn string_array_field(v: &Value, outer: &str, inner: &str) -> Vec<String> {
    v.get(outer)
        .and_then(Value::as_array)
        .map(|arr| {
            let mut seen = std::collections::HashSet::new();
            arr.iter()
                .filter_map(|item| item.get(inner).and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .filter(|s| seen.insert(*s))
                .take(MAX_MODELS)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Detail line for a llama.cpp `/props` answer: the server-total context and
/// the parallel-slot count (live-verified field names — see the provider
/// probe's comment on `default_generation_settings.n_ctx` / `total_slots`).
fn llama_detail(v: &Value) -> Option<String> {
    let n_ctx = v
        .get("default_generation_settings")
        .and_then(|s| s.get("n_ctx"))
        .or_else(|| v.get("n_ctx"))
        .and_then(Value::as_u64);
    let slots = v
        .get("total_slots")
        .or_else(|| v.get("n_parallel"))
        .and_then(Value::as_u64);
    match (n_ctx, slots) {
        (Some(c), Some(s)) => Some(format!("n_ctx {c} · {s} slots")),
        (Some(c), None) => Some(format!("n_ctx {c}")),
        (None, Some(s)) => Some(format!("{s} slots")),
        (None, None) => None,
    }
}

/// Detail line for a ComfyUI `/system_stats` answer: version plus the first
/// device's name and VRAM when present.
fn comfy_detail(v: &Value) -> Option<String> {
    // No version → nothing meaningful to show.
    let version = v
        .get("system")
        .and_then(|s| s.get("comfyui_version"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let mut detail = format!("ComfyUI {version}");
    let device = v
        .get("devices")
        .and_then(Value::as_array)
        .and_then(|d| d.first());
    let name = device
        .and_then(|d| d.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let vram_gib = device
        .and_then(|d| d.get("vram_total"))
        .and_then(Value::as_u64)
        .filter(|b| *b > 0)
        .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0));
    if let Some(n) = name {
        detail.push_str(&format!(" · {n}"));
    }
    if let Some(g) = vram_gib {
        detail.push_str(&format!(" · {g:.0} GiB VRAM"));
    }
    Some(detail)
}

/// The Imagination Studio 401 gate: its error body carries
/// `{"access":"key"}` exactly when the device needs the studio access key.
fn studio_needs_key(body: &str) -> Option<bool> {
    let v: Value = serde_json::from_str(body).ok()?;
    (v.get("access").and_then(Value::as_str) == Some("key")).then_some(true)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Arguments of one generate_image call. Every field except the prompt has
/// a sane default; the clamps in `generate_image` keep a runaway model from
/// queueing a 8k-by-8k sample.
#[derive(serde::Deserialize)]
struct GenerateImageArgs {
    prompt: String,
    #[serde(default)]
    negative_prompt: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
}

/// How long one image may render before the call gives up (local GPU, small
/// workflow — five minutes is already generous; the model gets the error as
/// a tool result and can retry with a smaller request).
const GENERATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// Poll interval while the server renders.
const GENERATE_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// One generate_image call against a ComfyUI endpoint the Tools page
/// discovered or registered: queue the fixed text-to-image workflow, poll
/// the history until the render finishes, download the saved PNG from the
/// server's output dir and store it under the app config dir. Returns the
/// local path for the model.
///
/// The endpoint base arrives on the turn's wire from the frontend store —
/// the same trust domain as the provider base URLs; it is only ever used as
/// an http(s) origin here, and the workflow the server runs is built by us,
/// never by the model (the model only fills prompt/size/steps).
pub async fn generate_image(
    base: &str,
    arguments: &str,
    app: &tauri::AppHandle,
) -> Result<String, String> {
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err(format!("generate_image: unsupported endpoint {base}"));
    }
    let args: GenerateImageArgs = serde_json::from_str(arguments).map_err(|e| {
        format!(
            "invalid generate_image arguments: {e} — expected a JSON object with \
             \"prompt\" (string) and optional negative_prompt, model, width, height, steps"
        )
    })?;
    let width = args.width.unwrap_or(1024).clamp(256, 2048);
    let height = args.height.unwrap_or(1024).clamp(256, 2048);
    let steps = args.steps.unwrap_or(20).clamp(1, 100);
    let negative = args.negative_prompt.unwrap_or_default();

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client init failed: {e}"))?;

    // Checkpoint: the model may name one, but only from the server's own
    // list — a hand-typed name could point the loader outside the checkpoints
    // folder on the server side.
    let object_info = get_json(
        &client,
        &format!("{base}/object_info/CheckpointLoaderSimple"),
    )
    .await
    .ok_or_else(|| {
        format!(
            "generate_image: {base} did not answer /object_info/CheckpointLoaderSimple — \
             is it a running ComfyUI server?"
        )
    })?;
    let checkpoints: Vec<String> = object_info
        .get("CheckpointLoaderSimple")
        .and_then(|n| n.get("input"))
        .and_then(|i| i.get("required"))
        .and_then(|r| r.get(0))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if checkpoints.is_empty() {
        return Err("generate_image: the server has no checkpoints installed".to_string());
    }
    let ckpt = match args.model.as_deref() {
        Some(name) if checkpoints.iter().any(|c| c == name) => name.to_string(),
        Some(name) => {
            let known = checkpoints
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "generate_image: unknown checkpoint \"{name}\" — installed: {known}"
            ));
        }
        None => checkpoints[0].clone(),
    };

    // The fixed text-to-image graph: loader → two prompts → empty latent →
    // sampler → decode → save. Node ids are stable so the poll can find the
    // SaveImage output without guessing.
    let graph = json!({
        "1": { "class_type": "CheckpointLoaderSimple", "inputs": { "ckpt_name": ckpt } },
        "2": { "class_type": "CLIPTextEncode", "inputs": { "text": args.prompt, "clip": ["1", 1] } },
        "3": { "class_type": "CLIPTextEncode", "inputs": { "text": negative, "clip": ["1", 1] } },
        "4": { "class_type": "EmptyLatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
        "5": { "class_type": "KSampler", "inputs": {
            "seed": now_millis() as i64, "steps": steps, "cfg": 7.0,
            "sampler_name": "euler", "scheduler": "normal",
            "positive": ["2", 0], "negative": ["3", 0], "latent_image": ["4", 0],
            "denoise": 1.0
        } },
        "6": { "class_type": "VAEDecode", "inputs": { "samples": ["5", 0], "vae": ["1", 2] } },
        "7": { "class_type": "SaveImage", "inputs": { "images": ["6", 0], "filename_prefix": "norn" } },
    });
    let queued: Value = client
        .post(format!("{base}/prompt"))
        .json(&json!({ "prompt": graph, "client_id": format!("norn-{}", now_millis()) }))
        .send()
        .await
        .map_err(|e| format!("generate_image: queueing failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("generate_image: bad queue response: {e}"))?;
    if let Some(err) = queued.get("error") {
        return Err(format!(
            "generate_image: server refused the workflow: {err}"
        ));
    }
    let prompt_id = queued
        .get("prompt_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "generate_image: queue response carried no prompt_id".to_string())?
        .to_string();

    // Poll the history until the render reports outputs (or status fails).
    let deadline = tokio::time::Instant::now() + GENERATE_TIMEOUT;
    let images: Vec<Value> = loop {
        let history = get_json(&client, &format!("{base}/history/{prompt_id}")).await;
        let entry = history.and_then(|h| h.get(&prompt_id).cloned());
        if let Some(entry) = entry {
            let completed = entry
                .get("status")
                .and_then(|s| s.get("completed"))
                .and_then(Value::as_bool)
                == Some(true);
            if completed {
                break entry
                    .get("outputs")
                    .and_then(Value::as_object)
                    .map(|outs| {
                        outs.values()
                            .flat_map(|o| {
                                o.get("images")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<Value>>()
                    })
                    .unwrap_or_default();
            }
            if entry
                .get("status")
                .and_then(|s| s.get("status_str"))
                .and_then(Value::as_str)
                == Some("error")
            {
                return Err("generate_image: the server reported a render error".to_string());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("generate_image: the render did not finish in time".to_string());
        }
        tokio::time::sleep(GENERATE_POLL).await;
    };
    let first = images
        .first()
        .ok_or_else(|| "generate_image: the finished render carried no image".to_string())?;
    let filename = first
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("image.png");
    let subfolder = first.get("subfolder").and_then(Value::as_str).unwrap_or("");
    let kind = first
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("output");

    // Download from the server's output dir; the file name is reduced to its
    // last component so a crafted server response cannot steer the write
    // outside the config dir.
    let download = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client init failed: {e}"))?;
    let bytes = download
        .get(format!("{base}/view"))
        .query(&[
            ("filename", filename),
            ("subfolder", subfolder),
            ("type", kind),
        ])
        .send()
        .await
        .map_err(|e| format!("generate_image: download failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("generate_image: download failed: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("generate_image: download failed: {e}"))?;
    let safe_name = std::path::Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("image.png");
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("config dir unavailable: {e}"))?
        .join("generated");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create output dir: {e}"))?;
    let path = dir.join(format!("{}-{}", now_millis(), safe_name));
    std::fs::write(&path, &bytes).map_err(|e| format!("cannot write image: {e}"))?;
    log::info!(
        "generate_image: saved {} ({}x{}, {ckpt})",
        path.display(),
        width,
        height
    );
    Ok(format!(
        "image saved to {} ({}x{}, checkpoint {ckpt})",
        path.display(),
        width,
        height
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_valid_bases() {
        assert_eq!(
            normalize_base("http://gx10:7870/").as_deref(),
            Some("http://gx10:7870")
        );
        assert_eq!(
            normalize_base("  HTTPS://Example.COM:8443/base/ ").as_deref(),
            Some("https://example.com:8443/base")
        );
        // Default ports are kept as typed by the URL parser's canonical form.
        assert_eq!(
            normalize_base("http://127.0.0.1:11434").as_deref(),
            Some("http://127.0.0.1:11434")
        );
    }

    #[test]
    fn rejects_unsafe_bases() {
        assert_eq!(normalize_base(""), None);
        assert_eq!(normalize_base("ftp://x:21"), None);
        assert_eq!(normalize_base("gx10:7870"), None);
        // Whitespace / control characters EMBEDDED anywhere are refused;
        // trailing paste whitespace is trimmed and accepted.
        assert_eq!(normalize_base("http://x:1 a"), None);
        assert_eq!(normalize_base("http://x:1\n/y"), None);
        assert_eq!(
            normalize_base("http://x:1\n").as_deref(),
            Some("http://x:1")
        );
        // Over-length bases are refused before parsing.
        assert_eq!(normalize_base(&"http://x/".repeat(200)), None);
    }

    #[test]
    fn parses_ollama_tags() {
        let v = json!({"models": [
            {"name": "llama3:8b", "size": 123},
            {"name": "qwen3:32b"},
            {"size": 1},          // no name → skipped
            {"name": ""},         // empty → skipped
            "junk"                // wrong shape → skipped
        ]});
        assert_eq!(
            string_array_field(&v, "models", "name"),
            ["llama3:8b", "qwen3:32b"]
        );
    }

    #[test]
    fn parses_openai_model_ids() {
        let v = json!({"object": "list", "data": [{"id": "a"}, {"id": "b"}, {"nope": 1}]});
        assert_eq!(model_ids(&v), ["a", "b"]);
        assert!(model_ids(&json!({})).is_empty());
    }

    #[test]
    fn caps_model_lists() {
        let v =
            json!({"data": (0..100).map(|i| json!({"id": format!("m{i}")})).collect::<Vec<_>>()});
        assert_eq!(model_ids(&v).len(), MAX_MODELS);
    }

    #[test]
    fn dedupes_model_ids() {
        // The view renders the list as a keyed {#each} — duplicate ids
        // would break its reconciliation.
        let v = json!({"data": [{"id": "m"}, {"id": "m"}, {"id": "n"}, {"id": ""}]});
        assert_eq!(model_ids(&v), ["m", "n"]);
    }

    #[test]
    fn parses_llama_detail_live_shape() {
        // The live-verified shape: the context nests under
        // `default_generation_settings`, the slot count is `total_slots`.
        let v = json!({"default_generation_settings": {"n_ctx": 16384}, "total_slots": 4});
        assert_eq!(llama_detail(&v).as_deref(), Some("n_ctx 16384 · 4 slots"));
        // Flat fallback keys still work.
        let v = json!({"n_ctx": 4096, "n_parallel": 2});
        assert_eq!(llama_detail(&v).as_deref(), Some("n_ctx 4096 · 2 slots"));
        assert_eq!(llama_detail(&json!({})), None);
    }

    #[test]
    fn parses_comfyui_detail_live_shape() {
        // Trimmed live response shape (gx10, ComfyUI 0.46.3, 2026-12-07).
        let vram_total: u64 = 25_769_803_776;
        let v = json!({"system": {"os": "linux", "comfyui_version": "0.46.3"},
                       "devices": [{"name": "cuda:0", "vram_total": vram_total}]});
        let d = comfy_detail(&v).expect("detail");
        assert!(d.contains("ComfyUI 0.46.3"), "{d}");
        assert!(d.contains("cuda:0"), "{d}");
        assert!(d.contains("24 GiB VRAM"), "{d}");
        // A version-less answer yields no detail (not reportable noise).
        assert_eq!(comfy_detail(&json!({"devices": []})), None);
    }

    #[test]
    fn parses_host_scan_input() {
        // Bare host name and IP.
        assert_eq!(parse_host_input("gx10"), Some(("gx10".into(), None)));
        assert_eq!(
            parse_host_input("  192.168.2.64 "),
            Some(("192.168.2.64".into(), None))
        );
        // Explicit port and a pasted URL (scheme/path dropped).
        assert_eq!(
            parse_host_input("gx10:8088"),
            Some(("gx10".into(), Some(8088)))
        );
        assert_eq!(
            parse_host_input("http://GX10:8088/tools/"),
            Some(("gx10".into(), Some(8088)))
        );
        // Unusable input: empty, embedded whitespace, foreign scheme,
        // out-of-range port.
        assert_eq!(parse_host_input("  "), None);
        assert_eq!(parse_host_input("gx 10"), None);
        assert_eq!(parse_host_input("ftp://gx10"), None);
        assert_eq!(parse_host_input("gx10:99999"), None);
    }

    #[test]
    fn studio_access_key_gate() {
        // Live 401 body (gx10, 2026-12-07).
        let body = r#"{"error":"This device needs the studio's access key once: on the computer running the studio, Settings → Access key has a QR code for it.","access":"key"}"#;
        assert_eq!(studio_needs_key(body), Some(true));
        // Any other body is "not the studio's gate".
        assert_eq!(studio_needs_key(r#"{"error":"nope"}"#), None);
        assert_eq!(studio_needs_key("not json"), None);
    }
}
