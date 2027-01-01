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
//!   fetch (ComfyUI two: its checkpoint and diffusion-model lists), so the
//!   request count is bounded by the candidate count — closed ports fail
//!   on connection-refused without a timeout wait.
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
    /// Served model ids, capped at [`MAX_MODELS`]. ComfyUI: its diffusion
    /// models, then its checkpoints; other generation tools: empty.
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
/// Once identified, the same two loader lists `generate_image` reads name
/// what the server holds, so the tools page shows its models instead of a
/// bare "connected" (user ask 2026-12-19). A list that cannot be read only
/// leaves it out: the server is still reported.
async fn probe_comfyui(client: &reqwest::Client, base: &str) -> Option<DiscoveredTool> {
    let v = get_json(client, &format!("{base}/system_stats")).await?;
    if v.get("system").is_none() && v.get("devices").is_none() {
        return None;
    }
    let (unets, checkpoints) = tokio::join!(
        loader_names(client, base, "UNETLoader", "unet_name"),
        loader_names(client, base, "CheckpointLoaderSimple", "ckpt_name")
    );
    Some(DiscoveredTool {
        base_url: base.to_string(),
        tool: "comfyui".to_string(),
        capability: "image".to_string(),
        models: comfy_models(unets.unwrap_or_default(), checkpoints.unwrap_or_default()),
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

/// ComfyUI's model list for the tools page: diffusion models first, then
/// checkpoints, deduped and capped like every other list (the view keys
/// its chips by name).
fn comfy_models(unets: Vec<String>, checkpoints: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in unets.into_iter().chain(checkpoints) {
        if out.len() >= MAX_MODELS {
            break;
        }
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    }
    out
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
/// a sane default (steps follows the model family); the clamps in
/// `generate_image` keep a runaway model from queueing a 8k-by-8k sample.
#[derive(serde::Deserialize)]
struct GenerateImageArgs {
    prompt: String,
    #[serde(default)]
    negative_prompt: Option<String>,
    /// Model file name from the server's loader lists — a checkpoint or a
    /// diffusion model with a built-in graph (ming/qwen).
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
}

/// One loader's candidate list from /object_info/<node>. A fetch or shape
/// failure is an error, not an empty list: "nothing installed" and "could
/// not ask the server" must not look the same in the tool's error.
/// The model-name list of one loader node out of an /object_info/<node>
/// answer. `input.required` is a map of input-name to [[candidates]] — the
/// list lives at `required[<key>][0]`. Pure so a fixture pins the shape:
/// the old chain indexed `required` itself with `[0]`, an object lookup
/// that always yields None, so every list parsed empty and the tool
/// claimed the server had no models (root cause of the generate_image
/// failure from 0.30.5 on).
fn parse_loader_list(v: &Value, node: &str, key: &str) -> Option<Vec<String>> {
    v.get(node)?
        .get("input")?
        .get("required")?
        .get(key)?
        .get(0)?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect::<Vec<_>>()
        .into()
}

/// One loader's candidate list from /object_info/<node>. A fetch or shape
/// failure is an error, not an empty list: "nothing installed" and "could
/// not ask the server" must not look the same in the tool's error.
async fn loader_names(
    client: &reqwest::Client,
    base: &str,
    node: &str,
    key: &str,
) -> Result<Vec<String>, String> {
    let v = get_large_json(client, &format!("{base}/object_info/{node}"))
        .await
        .ok_or_else(|| {
            format!("{node}: no answer from {base} (unreachable, non-2xx, or non-JSON)")
        })?;
    parse_loader_list(&v, node, key)
        .ok_or_else(|| format!("{node}: unexpected response shape from {base}"))
}

/// `get_json` for the ComfyUI answers that outgrow its 64 KiB cap: a loader
/// list on a server with many model files, and the queue, which carries the
/// whole workflow of every waiting job.
async fn get_large_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    const CAP: usize = 16 * 1024 * 1024;
    let resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = super::web::read_capped_stream(resp, CAP, "answer")
        .await
        .ok()?;
    serde_json::from_slice(&body).ok()
}

/// The diffusion family a unet file name belongs to. Every family listed
/// here has a graph verified on the live gx10 server; anything else would
/// need its own loader/text-encoder/sampler wiring and stays refused.
fn family_of_unet(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    if lower.contains("ming") {
        Some("ming")
    } else if lower.contains("qwen") {
        Some("qwen")
    } else if lower.contains("z_image") || lower.contains("zimage") {
        Some("zimage")
    } else if lower.contains("flux3") {
        Some("flux3")
    } else if lower.contains("moss") {
        Some("moss")
    } else {
        None
    }
}

/// Resolve the model the call should use. A named model is matched against
/// the server's own lists (diffusion first, then checkpoints); an unnamed
/// call prefers a checkpoint, falling back to the only supported diffusion
/// model.
fn resolve_image_model(
    given: Option<&str>,
    checkpoints: &[String],
    unets: &[String],
) -> Result<(&'static str, String), String> {
    let known = |names: &[String]| names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
    // The diffusion models this server has that a built-in graph can render.
    let supported: Vec<String> = unets
        .iter()
        .filter(|u| family_of_unet(u).is_some())
        .cloned()
        .collect();
    let usable = || {
        let mut all = supported.clone();
        all.extend(checkpoints.iter().cloned());
        if all.is_empty() {
            "this server has no model with one".to_string()
        } else {
            format!("usable here: [{}]", known(&all))
        }
    };
    if let Some(name) = given {
        if unets.iter().any(|u| u == name) {
            let family = family_of_unet(name).ok_or_else(|| {
                format!(
                    "generate_image: \"{name}\" is a diffusion model without a built-in \
                     graph ({}); render it by hand-building a workflow via run_command \
                     instead",
                    usable()
                )
            })?;
            return Ok((family, name.to_string()));
        }
        if checkpoints.iter().any(|c| c == name) {
            return Ok(("checkpoint", name.to_string()));
        }
        return Err(format!(
            "generate_image: unknown model \"{name}\" — checkpoints: [{}], \
             diffusion models: [{}]",
            known(checkpoints),
            known(unets)
        ));
    }
    if let Some(ckpt) = checkpoints.first() {
        return Ok(("checkpoint", ckpt.clone()));
    }
    if unets.is_empty() {
        return Err("generate_image: nothing installed".to_string());
    }
    // The first one that can be rendered, not the first in the alphabet.
    let unet = supported.first().ok_or_else(|| {
        format!(
            "generate_image: none of the diffusion models ([{}]) has a built-in graph; \
             hand-build a workflow instead",
            known(unets)
        )
    })?;
    let family = family_of_unet(unet).unwrap_or("checkpoint");
    Ok((family, unet.clone()))
}

/// What a ComfyUI server's models did so far: the one that drew last, and
/// the ones that never drew and failed. A checkpoint list also holds models
/// that draw nothing (segmentation, sound), and the first of the list is
/// then the wrong default on every call — the model finds another by
/// trying, each time anew.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct ImageModelMemory {
    #[serde(default)]
    good: Option<String>,
    #[serde(default)]
    bad: Vec<String>,
}

impl ImageModelMemory {
    /// The most names kept as failed.
    const MAX_BAD: usize = 32;

    fn drew(&mut self, model: &str) {
        self.good = Some(model.to_string());
        self.bad.retain(|b| b != model);
    }

    /// A render error. A model that has drawn before keeps its place: it
    /// failed over this picture, not because it cannot draw.
    fn failed(&mut self, model: &str) {
        if self.good.as_deref() == Some(model) || self.bad.iter().any(|b| b == model) {
            return;
        }
        self.bad.push(model.to_string());
        let over = self.bad.len().saturating_sub(Self::MAX_BAD);
        self.bad.drain(..over);
    }
}

/// A checkpoint whose name says it draws no picture: segmentation (`sam3…`)
/// and sound models sit in the same folder on many servers.
fn names_no_image_model(name: &str) -> bool {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "audio" | "sfx" | "tts" | "music" | "speech" | "whisper"
            ) || word
                .strip_prefix("sam")
                .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
        })
}

/// The model of a call that names none: the one that drew last on this
/// server; else the first that neither failed before nor names another
/// purpose. With nothing left it is the plain default, as before.
fn default_image_model(
    checkpoints: &[String],
    unets: &[String],
    memory: &ImageModelMemory,
) -> Result<(&'static str, String), String> {
    if let Some(good) = memory.good.as_deref()
        && let Ok(found) = resolve_image_model(Some(good), checkpoints, unets)
    {
        return Ok(found);
    }
    let failed = |name: &String| memory.bad.iter().any(|b| b == name);
    let fit_checkpoints: Vec<String> = checkpoints
        .iter()
        .filter(|c| !failed(c) && !names_no_image_model(c))
        .cloned()
        .collect();
    let fit_unets: Vec<String> = unets.iter().filter(|u| !failed(u)).cloned().collect();
    resolve_image_model(None, &fit_checkpoints, &fit_unets)
        .or_else(|_| resolve_image_model(None, checkpoints, unets))
}

fn image_memory_file(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    Some(app.path().app_config_dir().ok()?.join("image-models.json"))
}

/// The memory of every server, by its address. Unreadable counts as empty.
fn read_image_memory(
    app: &tauri::AppHandle,
) -> std::collections::HashMap<String, ImageModelMemory> {
    image_memory_file(app)
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Notes how a render of `model` ended. Best effort: the picture does not
/// depend on the note.
fn note_image_model(app: &tauri::AppHandle, base: &str, model: &str, drew: bool) {
    let Some(file) = image_memory_file(app) else {
        return;
    };
    let mut all = read_image_memory(app);
    let entry = all.entry(base.to_string()).or_default();
    let before = entry.clone();
    if drew {
        entry.drew(model);
    } else {
        entry.failed(model);
    }
    if *entry == before {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_vec_pretty(&all) {
        let _ = std::fs::write(file, text);
    }
}

/// One build request for `build_image_graph`; a struct keeps the call
/// sites readable and inside clippy's argument limit.
struct ImageGraphSpec<'a> {
    family: &'a str,
    model: &'a str,
    prompt: &'a str,
    negative: &'a str,
    width: u32,
    height: u32,
    steps: u32,
    seed: i64,
    clips: &'a [String],
    vaes: &'a [String],
}

/// The workflow for one model family. Checkpoints keep the classic
/// CLIP-text graph; the diffusion families load through UNETLoader with
/// their own text encoder, latent and sampler settings — every graph
/// verified with a live render on the gx10 server (2026-12-10): ming and
/// qwen carry the RGBA trigger so native transparency survives, the rest
/// render plain images. Node ids stay stable across families so the poll
/// finds the SaveImage output the same way. Pure — the tests pin the shapes.
fn build_image_graph(spec: ImageGraphSpec<'_>) -> Result<Value, String> {
    let ImageGraphSpec {
        family,
        model,
        prompt,
        negative,
        width,
        height,
        steps,
        seed,
        clips,
        vaes,
    } = spec;
    // Companion files are matched strictly per family: a loose "contains"
    // with a fallback would silently pair e.g. the qwen unet with the wrong
    // qwen text encoder and render garbage instead of failing.
    let pick = |list: &[String], key: &str| -> Result<String, String> {
        list.iter()
            .find(|n| n.contains(key))
            .cloned()
            .ok_or_else(|| {
                format!("generate_image: no companion file matching \"{key}\" installed")
            })
    };
    // By the file's own name: "ae." as a part of the name is in every
    // "…vae.safetensors", whatever family that VAE belongs to.
    let pick_named = |list: &[String], start: &str| -> Result<String, String> {
        list.iter()
            .find(|n| {
                n.rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|file| file.to_lowercase().starts_with(start))
            })
            .cloned()
            .ok_or_else(|| {
                format!("generate_image: no companion file named \"{start}…\" installed")
            })
    };
    match family {
        "checkpoint" => Ok(json!({
            "1": { "class_type": "CheckpointLoaderSimple", "inputs": { "ckpt_name": model } },
            "2": { "class_type": "CLIPTextEncode", "inputs": { "text": prompt, "clip": ["1", 1] } },
            "3": { "class_type": "CLIPTextEncode", "inputs": { "text": negative, "clip": ["1", 1] } },
            "4": { "class_type": "EmptyLatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
            "5": { "class_type": "KSampler", "inputs": {
                "model": ["1", 0],
                "seed": seed, "steps": steps, "cfg": 7.0,
                "sampler_name": "euler", "scheduler": "normal",
                "positive": ["2", 0], "negative": ["3", 0], "latent_image": ["4", 0],
                "denoise": 1.0
            } },
            "6": { "class_type": "VAEDecode", "inputs": { "samples": ["5", 0], "vae": ["1", 2] } },
            "7": { "class_type": "SaveImage", "inputs": { "images": ["6", 0], "filename_prefix": "norn" } },
        })),
        "ming" => {
            let (clip, vae) = (pick(clips, "ming")?, pick(vaes, "ming")?);
            // The README's trigger wording; skipped when the prompt already
            // asks for transparency itself.
            let text = if prompt.to_lowercase().contains("rgba") {
                prompt.to_string()
            } else {
                format!("RGBA, 4-channel, transparent background. {prompt}")
            };
            Ok(json!({
                "1": { "class_type": "UNETLoader", "inputs": { "unet_name": model, "weight_dtype": "default" } },
                // The ming text encoder type is detected from its weights.
                "2": { "class_type": "CLIPLoader", "inputs": { "clip_name": clip, "type": "stable_diffusion" } },
                "3": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
                // Ming latents are 5-D (16 ch, 1 frame), like the video-style empty latent.
                "4": { "class_type": "EmptyHunyuanLatentVideo", "inputs": { "width": width, "height": height, "length": 1, "batch_size": 1 } },
                // `images` is a required input of the node even when empty.
                "5": { "class_type": "TextEncodeMingImageEdit", "inputs": { "clip": ["2", 0], "prompt": text, "images": [] } },
                "5n": { "class_type": "ConditioningZeroOut", "inputs": { "conditioning": ["5", 0] } },
                "6": { "class_type": "KSampler", "inputs": {
                    "model": ["1", 0], "positive": ["5", 0], "negative": ["5n", 0],
                    "latent_image": ["4", 0], "seed": seed, "steps": steps, "cfg": 1.0,
                    "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
                } },
                "7": { "class_type": "VAEDecode", "inputs": { "samples": ["6", 0], "vae": ["3", 0] } },
                "8": { "class_type": "SaveImage", "inputs": { "images": ["7", 0], "filename_prefix": "norn" } },
            }))
        }
        "qwen" => {
            // The verified pair for Qwen-Image 2.1 is the 8B VL encoder;
            // other qwen-named encoders belong to other families.
            let (clip, vae) = (pick(clips, "qwen3vl_8b")?, pick(vaes, "qwen")?);
            let lower = prompt.to_lowercase();
            let text = if lower.contains("rgba") || lower.contains("transparent") {
                prompt.to_string()
            } else {
                format!("This is an RGBA image with transparency. {prompt}")
            };
            Ok(json!({
                "1": { "class_type": "UNETLoader", "inputs": { "unet_name": model, "weight_dtype": "default" } },
                "1c": { "class_type": "QwenImage21Cache", "inputs": { "model": ["1", 0], "device": "auto", "dtype": "default" } },
                "2": { "class_type": "CLIPLoader", "inputs": { "clip_name": clip, "type": "qwen_image" } },
                "3": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
                "4": { "class_type": "EmptyLatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
                "5": { "class_type": "TextEncodeQwenImage21", "inputs": {
                    "clip": ["2", 0], "prompt": text, "negative_prompt": negative,
                    "resolution": width, "images": []
                } },
                "6": { "class_type": "KSampler", "inputs": {
                    "model": ["1c", 0], "positive": ["5", 0], "negative": ["5", 1],
                    "latent_image": ["4", 0], "seed": seed, "steps": steps, "cfg": 1.0,
                    "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
                } },
                "7": { "class_type": "VAEDecode", "inputs": { "samples": ["6", 0], "vae": ["3", 0] } },
                "8": { "class_type": "SaveImage", "inputs": { "images": ["7", 0], "filename_prefix": "norn" } },
            }))
        }
        "zimage" => {
            // The official ComfyUI Z-Image-Turbo graph (example workflow,
            // verified live 2026-12-10): lumina2-typed qwen_3_4b encoder,
            // SD3-style latent, 9 steps at cfg 1.
            let (clip, vae) = (pick(clips, "qwen_3_4b")?, pick_named(vaes, "ae.")?);
            Ok(json!({
                "1": { "class_type": "UNETLoader", "inputs": { "unet_name": model, "weight_dtype": "default" } },
                "2": { "class_type": "CLIPLoader", "inputs": { "clip_name": clip, "type": "lumina2" } },
                "3": { "class_type": "CLIPTextEncode", "inputs": { "text": prompt, "clip": ["2", 0] } },
                "4": { "class_type": "CLIPTextEncode", "inputs": { "text": negative, "clip": ["2", 0] } },
                "5": { "class_type": "EmptySD3LatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
                "6": { "class_type": "KSampler", "inputs": {
                    "model": ["1", 0], "positive": ["3", 0], "negative": ["4", 0],
                    "latent_image": ["5", 0], "seed": seed, "steps": steps, "cfg": 1.0,
                    "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
                } },
                "7": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
                "8": { "class_type": "VAEDecode", "inputs": { "samples": ["6", 0], "vae": ["7", 0] } },
                "9": { "class_type": "SaveImage", "inputs": { "images": ["8", 0], "filename_prefix": "norn" } },
            }))
        }
        "flux3" => {
            // FLUX.3 Klein distilled (HF comfy repo + live render): the
            // Qwen3-VL-4B encoder typed flux3, flux2 latent, 16 steps at
            // cfg 1 (the card's "no guidance" for the distilled checkpoint).
            let (clip, vae) = (pick(clips, "qwen3vl_4b")?, pick(vaes, "flux2-vae")?);
            Ok(json!({
                "1": { "class_type": "UNETLoader", "inputs": { "unet_name": model, "weight_dtype": "default" } },
                "2": { "class_type": "CLIPLoader", "inputs": { "clip_name": clip, "type": "flux3" } },
                "3": { "class_type": "CLIPTextEncode", "inputs": { "text": prompt, "clip": ["2", 0] } },
                "4": { "class_type": "CLIPTextEncode", "inputs": { "text": negative, "clip": ["2", 0] } },
                "5": { "class_type": "EmptyFlux2LatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
                "6": { "class_type": "KSampler", "inputs": {
                    "model": ["1", 0], "positive": ["3", 0], "negative": ["4", 0],
                    "latent_image": ["5", 0], "seed": seed, "steps": steps, "cfg": 1.0,
                    "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
                } },
                "7": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
                "8": { "class_type": "VAEDecode", "inputs": { "samples": ["6", 0], "vae": ["7", 0] } },
                "9": { "class_type": "SaveImage", "inputs": { "images": ["8", 0], "filename_prefix": "norn" } },
            }))
        }
        "moss" => {
            // MOSS Cat Tower (model-card settings from the production
            // start-frame script): skip-layer guidance on the single DiT
            // layers, qwen3.5-9B encoder typed moss_image, flux2 small VAE,
            // 50 steps at cfg 3.
            let (clip, vae) = (
                pick(clips, "qwen3.5_9b_bf16")?,
                pick(vaes, "flux2-vae_small")?,
            );
            Ok(json!({
                "1": { "class_type": "UNETLoader", "inputs": { "unet_name": model, "weight_dtype": "default" } },
                "slg": { "class_type": "SkipLayerGuidanceDiTSimple", "inputs": {
                    "model": ["1", 0], "double_layers": "", "single_layers": "22,24,26",
                    "start_percent": 0.35, "end_percent": 0.7
                } },
                "2": { "class_type": "CLIPLoader", "inputs": { "clip_name": clip, "type": "moss_image" } },
                "3": { "class_type": "CLIPTextEncode", "inputs": { "text": prompt, "clip": ["2", 0] } },
                "4": { "class_type": "CLIPTextEncode", "inputs": { "text": negative, "clip": ["2", 0] } },
                "5": { "class_type": "EmptyFlux2LatentImage", "inputs": { "width": width, "height": height, "batch_size": 1 } },
                "6": { "class_type": "KSampler", "inputs": {
                    "model": ["slg", 0], "positive": ["3", 0], "negative": ["4", 0],
                    "latent_image": ["5", 0], "seed": seed, "steps": steps, "cfg": 3.0,
                    "sampler_name": "euler", "scheduler": "simple", "denoise": 1.0
                } },
                "7": { "class_type": "VAELoader", "inputs": { "vae_name": vae } },
                "8": { "class_type": "VAEDecode", "inputs": { "samples": ["6", 0], "vae": ["7", 0] } },
                "9": { "class_type": "SaveImage", "inputs": { "images": ["8", 0], "filename_prefix": "norn" } },
            }))
        }
        other => Err(format!("generate_image: no built-in graph for {other}")),
    }
}

/// How long one image may render before the call gives up (local GPU, small
/// workflow — five minutes is already generous; the model gets the error as
/// a tool result and can retry with a smaller request).
const GENERATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// Poll interval while the server renders.
const GENERATE_POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a job may wait behind others before its render starts; the
/// render limit counts from the start, not from the queueing.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// A job on the server's queue. Dropped before the render finished (Stop in
/// the chat, the time limit, an error) it takes the job off the queue again:
/// left there it renders for nobody, and a retry stacks a second one behind
/// it. A render that already runs is not interrupted — on older servers
/// that call stops whatever job is running, also another one.
struct QueuedJob {
    client: reqwest::Client,
    base: String,
    id: String,
    done: bool,
}

impl Drop for QueuedJob {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let request = self
            .client
            .post(format!("{}/queue", self.base))
            .json(&json!({ "delete": [self.id] }));
        runtime.spawn(async move {
            let _ = request.send().await;
        });
    }
}

/// Where a job stands in a /queue answer: `Some(n)` while it waits with n
/// jobs before it (the running ones included), `Some(0)` never; None once it
/// runs or is not listed.
fn jobs_ahead(queue: &Value, id: &str) -> Option<usize> {
    let list = |key: &str| {
        queue
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let pending = list("queue_pending");
    let ours = |job: &Value| job.get(1).and_then(Value::as_str) == Some(id);
    let number = |job: &Value| job.get(0).and_then(Value::as_i64).unwrap_or(i64::MAX);
    let mine = pending.iter().find(|j| ours(j))?;
    let before = pending.iter().filter(|j| number(j) < number(mine)).count();
    Some(before + list("queue_running").len().max(1))
}

/// Why a render failed, from its history entry: the node and the message of
/// the server's own error, cut to a readable length.
fn render_error(entry: &Value) -> Option<String> {
    let failure = entry
        .get("status")?
        .get("messages")?
        .as_array()?
        .iter()
        .find(|m| m.get(0).and_then(Value::as_str) == Some("execution_error"))?
        .get(1)?;
    let message = failure.get("exception_message").and_then(Value::as_str)?;
    let node = failure
        .get("node_type")
        .and_then(Value::as_str)
        .unwrap_or("node");
    let text = format!("{node}: {}", message.trim());
    Some(text.chars().take(500).collect())
}

/// Width and height of a PNG, from its header.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let number = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    Some((number(16)?, number(20)?))
}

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
    let negative = args.negative_prompt.unwrap_or_default();

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client init failed: {e}"))?;

    // Model resolution: the server's own loader lists are the only source —
    // a hand-typed name could point a loader outside its folder on the
    // server side. Diffusion models (diffusion_models/) load through
    // UNETLoader and get a family graph; checkpoints keep the classic graph.
    let mut list_notes: Vec<String> = Vec::new();
    let checkpoints = match loader_names(&client, base, "CheckpointLoaderSimple", "ckpt_name").await
    {
        Ok(v) => v,
        Err(e) => {
            list_notes.push(e);
            Vec::new()
        }
    };
    let unets = match loader_names(&client, base, "UNETLoader", "unet_name").await {
        Ok(v) => v,
        Err(e) => {
            list_notes.push(e);
            Vec::new()
        }
    };
    if checkpoints.is_empty() && unets.is_empty() {
        return Err(if list_notes.is_empty() {
            format!("generate_image: {base} lists no checkpoints and no diffusion models")
        } else {
            format!(
                "generate_image: could not read the model lists from {base}: {}",
                list_notes.join("; ")
            )
        });
    }
    let (family, model) = match args.model.as_deref() {
        Some(name) => resolve_image_model(Some(name), &checkpoints, &unets)?,
        None => {
            let memory = read_image_memory(app).remove(base).unwrap_or_default();
            default_image_model(&checkpoints, &unets, &memory)?
        }
    };
    let steps = args
        .steps
        .unwrap_or(match family {
            "ming" => 12,
            "qwen" => 40,
            "zimage" => 9,
            "flux3" => 16,
            "moss" => 50,
            _ => 20,
        })
        .clamp(1, 100);
    let graph = build_image_graph(ImageGraphSpec {
        family,
        model: &model,
        prompt: &args.prompt,
        negative: &negative,
        width,
        height,
        steps,
        seed: now_millis() as i64,
        // Companion lists may degrade to empty: the family's pick reports a
        // missing companion on its own.
        clips: &loader_names(&client, base, "CLIPLoader", "clip_name")
            .await
            .unwrap_or_default(),
        vaes: &loader_names(&client, base, "VAELoader", "vae_name")
            .await
            .unwrap_or_default(),
    })?;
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
    let mut job = QueuedJob {
        client: client.clone(),
        base: base.to_string(),
        id: prompt_id.clone(),
        done: false,
    };

    // Poll the history until the render reports outputs (or status fails).
    let queued_at = tokio::time::Instant::now();
    let mut deadline = queued_at + GENERATE_TIMEOUT;
    // Jobs before this one while it has not started; None once it runs.
    let mut waiting: Option<usize> = None;
    let mut started = false;
    let images: Vec<Value> = loop {
        let history = get_large_json(&client, &format!("{base}/history/{prompt_id}")).await;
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
                // Nothing left to take off the queue.
                job.done = true;
                note_image_model(app, base, &model, false);
                return Err(match render_error(&entry) {
                    Some(why) => format!("generate_image: the render failed — {why}"),
                    None => "generate_image: the server reported a render error".to_string(),
                });
            }
        }
        if !started && let Some(queue) = get_large_json(&client, &format!("{base}/queue")).await {
            waiting = jobs_ahead(&queue, &prompt_id);
            match waiting {
                // Still behind other jobs: the render limit has not begun.
                Some(_) if queued_at.elapsed() < QUEUE_WAIT => {
                    deadline = tokio::time::Instant::now() + GENERATE_TIMEOUT;
                }
                Some(_) => {}
                None => started = true,
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(match waiting {
                Some(n) => format!(
                    "generate_image: the server is busy — the job still waited behind {n} \
                     other job(s) and was taken off the queue; try again later"
                ),
                None => "generate_image: the render did not finish in time".to_string(),
            });
        }
        tokio::time::sleep(GENERATE_POLL).await;
    };
    job.done = true;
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
        "generate_image: saved {} ({}x{}, {family})",
        path.display(),
        width,
        height
    );
    note_image_model(app, base, &model, true);
    // The latent rounds the asked size down to its grid: say what came out.
    let (width, height) = png_size(&bytes).unwrap_or((width, height));
    Ok(format!(
        "image saved to {} ({}x{}, model {model})",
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

    fn unets() -> Vec<String> {
        [
            "ming_image_0.2_design_int8_convrot.safetensors",
            "qwen_image_2.1_int8_convrot.safetensors",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn resolves_models_across_lists() {
        let ckpts = vec!["animagine-xl-4.0-opt.safetensors".to_string()];
        // Named checkpoint and named diffusion model both resolve to their family.
        assert_eq!(
            resolve_image_model(Some("animagine-xl-4.0-opt.safetensors"), &ckpts, &unets()),
            Ok(("checkpoint", "animagine-xl-4.0-opt.safetensors".to_string()))
        );
        assert_eq!(
            resolve_image_model(
                Some("ming_image_0.2_design_int8_convrot.safetensors"),
                &ckpts,
                &unets()
            ),
            Ok((
                "ming",
                "ming_image_0.2_design_int8_convrot.safetensors".to_string()
            ))
        );
        // Unnamed: checkpoints win; with none installed the only supported unet falls back.
        assert_eq!(
            resolve_image_model(None, &ckpts, &[]),
            Ok(("checkpoint", ckpts[0].clone()))
        );
        assert_eq!(
            resolve_image_model(None, &[], &unets()),
            Ok(("ming", unets()[0].clone()))
        );
        // Unknown name and graph-less diffusion model are refused with the lists in hand.
        assert!(resolve_image_model(Some("nope.safetensors"), &ckpts, &unets()).is_err());
        assert!(
            resolve_image_model(
                Some("ltx-2.5-22b-distilled-transformer-bf16.safetensors"),
                &[],
                &["ltx-2.5-22b-distilled-transformer-bf16.safetensors".to_string()]
            )
            .is_err()
        );
        // The newly wired families resolve.
        let moss = vec!["moss-cat-tower_v2_int8-convrot.safetensors".to_string()];
        assert_eq!(
            resolve_image_model(Some(&moss[0]), &[], &moss),
            Ok(("moss", moss[0].clone()))
        );
        // Nothing installed anywhere.
        assert!(resolve_image_model(None, &[], &[]).is_err());
    }

    /// A call that names no model does not start with one that draws
    /// nothing, and goes back to the one that drew.
    #[test]
    fn the_default_model_is_one_that_draws() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let ckpts = names(&[
            "sam3.1_multiplex_fp16.safetensors",
            "stable_audio_3_small_sfx.safetensors",
        ]);
        let unets = names(&["other.safetensors", "flux3-image-klein-bf16.safetensors"]);
        let mut memory = ImageModelMemory::default();
        // Neither checkpoint draws: the diffusion model with a graph it is.
        let klein = Ok(("flux3", unets[1].clone()));
        assert_eq!(default_image_model(&ckpts, &unets, &memory), klein);
        for name in [
            "sam3.safetensors",
            "SAM2_hiera.pt",
            "x-audio-1.ckpt",
            "voice_tts.safetensors",
        ] {
            assert!(names_no_image_model(name), "{name}");
        }
        for name in [
            "samurai-xl.safetensors",
            "animagine-xl-4.0.safetensors",
            "sd_xl_base_1.0.safetensors",
        ] {
            assert!(!names_no_image_model(name), "{name}");
        }
        // A checkpoint that failed and never drew is passed over; one that
        // drew comes first and keeps its place over a later failure.
        let two = names(&["broken.safetensors", "works.safetensors"]);
        assert_eq!(
            default_image_model(&two, &[], &memory),
            Ok(("checkpoint", two[0].clone()))
        );
        memory.failed(&two[0]);
        assert_eq!(
            default_image_model(&two, &[], &memory),
            Ok(("checkpoint", two[1].clone()))
        );
        memory.drew(&two[1]);
        memory.failed(&two[1]);
        assert!(memory.bad == [two[0].clone()] && memory.good.as_deref() == Some(two[1].as_str()));
        assert_eq!(
            default_image_model(&two, &[], &memory),
            Ok(("checkpoint", two[1].clone()))
        );
        // The remembered one is gone from the server: the next that fits.
        assert_eq!(default_image_model(&two[..1], &unets, &memory), klein);
        // Nothing fits: the plain default, as before.
        assert_eq!(
            default_image_model(&ckpts[..1], &[], &memory),
            Ok(("checkpoint", ckpts[0].clone()))
        );
    }

    /// Without a name the first model that can be rendered is taken, not
    /// the first of the list; the refusals name what is usable.
    #[test]
    fn the_default_model_is_one_with_a_graph() {
        let unets: Vec<String> = [
            "flux1-dev.safetensors",
            "ltx-video.safetensors",
            "z_image_turbo_bf16.safetensors",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            resolve_image_model(None, &[], &unets),
            Ok(("zimage", "z_image_turbo_bf16.safetensors".to_string()))
        );
        let err = resolve_image_model(Some("flux1-dev.safetensors"), &[], &unets).unwrap_err();
        assert!(
            err.contains("usable here: [z_image_turbo_bf16.safetensors]"),
            "{err}"
        );
        assert!(!err.contains("ming/qwen"), "{err}");
        let err = resolve_image_model(None, &[], &unets[..2]).unwrap_err();
        assert!(err.contains("flux1-dev.safetensors"), "{err}");
    }

    /// Z-Image takes its own VAE or none: a foreign "…vae.safetensors" must
    /// not stand in for it.
    #[test]
    fn zimage_is_not_paired_with_a_foreign_vae() {
        let clips = vec!["qwen_3_4b.safetensors".to_string()];
        let graph = |vaes: &[String]| {
            build_image_graph(ImageGraphSpec {
                family: "zimage",
                model: "z_image_turbo_bf16.safetensors",
                prompt: "p",
                negative: "",
                width: 1024,
                height: 1024,
                steps: 9,
                seed: 1,
                clips: &clips,
                vaes,
            })
        };
        let foreign = vec![
            "flux2-vae.safetensors".to_string(),
            "sdxl_vae.safetensors".to_string(),
        ];
        assert!(graph(&foreign).is_err());
        let mut with_own = foreign.clone();
        with_own.push("zimage/ae.safetensors".to_string());
        let g = graph(&with_own).unwrap();
        assert_eq!(g["7"]["inputs"]["vae_name"], "zimage/ae.safetensors");
    }

    #[test]
    fn the_queue_tells_where_a_job_stands() {
        let queue = json!({
            "queue_running": [[4, "run", {}, {}, []]],
            "queue_pending": [[6, "ours", {}, {}, []], [5, "other", {}, {}, []], [7, "late", {}, {}, []]]
        });
        assert_eq!(jobs_ahead(&queue, "ours"), Some(2));
        assert_eq!(jobs_ahead(&queue, "other"), Some(1));
        assert_eq!(jobs_ahead(&queue, "run"), None);
        assert_eq!(jobs_ahead(&queue, "gone"), None);
        assert_eq!(jobs_ahead(&json!({}), "ours"), None);
    }

    #[test]
    fn a_render_error_carries_the_servers_reason() {
        let entry = json!({ "status": { "status_str": "error", "completed": false, "messages": [
            ["execution_start", { "prompt_id": "x" }],
            ["execution_error", { "node_type": "KSampler", "exception_message": " out of memory \n" }]
        ] } });
        assert_eq!(
            render_error(&entry).as_deref(),
            Some("KSampler: out of memory")
        );
        assert_eq!(
            render_error(&json!({ "status": { "status_str": "error" } })),
            None
        );
    }

    #[test]
    fn the_size_of_a_png_is_read_from_its_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&1016u32.to_be_bytes());
        png.extend_from_slice(&768u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1016, 768)));
        assert_eq!(png_size(b"GIF89a"), None);
        assert_eq!(png_size(&png[..18]), None);
    }

    #[test]
    fn graphs_carry_the_verified_family_shapes() {
        let ming_clips = vec!["ming_image_0.2_ling_mini_2.0_int8_convrot.safetensors".to_string()];
        let ming_vaes = vec!["ming_image_vae_bf16.safetensors".to_string()];
        fn spec<'a>(
            family: &'a str,
            model: &'a str,
            prompt: &'a str,
            clips: &'a [String],
            vaes: &'a [String],
        ) -> ImageGraphSpec<'a> {
            ImageGraphSpec {
                family,
                model,
                prompt,
                negative: "",
                width: 1024,
                height: 1024,
                steps: 12,
                seed: 42,
                clips,
                vaes,
            }
        }
        let ming = build_image_graph(spec(
            "ming",
            "ming_image_0.2_design_int8_convrot.safetensors",
            "a red fox",
            &ming_clips,
            &ming_vaes,
        ))
        .expect("ming graph");
        assert_eq!(ming["1"]["class_type"], "UNETLoader");
        assert_eq!(ming["4"]["class_type"], "EmptyHunyuanLatentVideo");
        assert_eq!(ming["5"]["class_type"], "TextEncodeMingImageEdit");
        // The RGBA trigger rides in front unless the prompt already asked.
        assert_eq!(
            ming["5"]["inputs"]["prompt"],
            "RGBA, 4-channel, transparent background. a red fox"
        );
        let ming2 = build_image_graph(spec(
            "ming",
            "m.safetensors",
            "RGBA fox",
            &ming_clips,
            &ming_vaes,
        ))
        .unwrap();
        assert_eq!(ming2["5"]["inputs"]["prompt"], "RGBA fox");

        let qwen_clips = vec!["qwen3vl_8b_int8_convrot.safetensors".to_string()];
        let qwen_vaes = vec!["qwen_image_2.1_vae_bf16.safetensors".to_string()];
        let qwen = build_image_graph(spec(
            "qwen",
            "qwen_image_2.1_int8_convrot.safetensors",
            "a bluebird",
            &qwen_clips,
            &qwen_vaes,
        ))
        .expect("qwen graph");
        assert_eq!(qwen["1c"]["class_type"], "QwenImage21Cache");
        assert_eq!(qwen["5"]["class_type"], "TextEncodeQwenImage21");
        assert_eq!(qwen["6"]["inputs"]["model"], json!(["1c", 0]));
        assert_eq!(
            qwen["5"]["inputs"]["prompt"],
            "This is an RGBA image with transparency. a bluebird"
        );

        let ckpt = build_image_graph(spec(
            "checkpoint",
            "animagine-xl-4.0-opt.safetensors",
            "x",
            &[],
            &[],
        ))
        .unwrap();
        assert_eq!(ckpt["1"]["class_type"], "CheckpointLoaderSimple");
        assert_eq!(ckpt["5"]["inputs"]["cfg"], 7.0);
        // Every family's SaveImage sits where the poll looks: node "7"/"8" output.
        assert!(ckpt["7"]["class_type"] == "SaveImage" || ckpt["8"]["class_type"] == "SaveImage");
        // Unknown families are refused, not guessed.
        assert!(build_image_graph(spec("ltx", "ltx.safetensors", "x", &[], &[])).is_err());
    }

    #[test]
    fn new_families_carry_their_verified_companions() {
        fn spec<'a>(
            family: &'a str,
            clips: &'a [String],
            vaes: &'a [String],
        ) -> ImageGraphSpec<'a> {
            ImageGraphSpec {
                family,
                model: "m.safetensors",
                prompt: "x",
                negative: "",
                width: 512,
                height: 512,
                steps: 9,
                seed: 1,
                clips,
                vaes,
            }
        }
        let z_clips = vec!["qwen_3_4b.safetensors".to_string()];
        let z_vaes = vec!["ae.safetensors".to_string()];
        let z = build_image_graph(spec("zimage", &z_clips, &z_vaes)).unwrap();
        assert_eq!(z["2"]["inputs"]["type"], "lumina2");
        assert_eq!(z["5"]["class_type"], "EmptySD3LatentImage");

        let f_clips = vec!["qwen3vl_4b_bf16.safetensors".to_string()];
        let f_vaes = vec!["flux2-vae.safetensors".to_string()];
        let f = build_image_graph(spec("flux3", &f_clips, &f_vaes)).unwrap();
        assert_eq!(f["2"]["inputs"]["type"], "flux3");
        assert_eq!(f["5"]["class_type"], "EmptyFlux2LatentImage");

        let m_clips = vec!["qwen3.5_9b_bf16.safetensors".to_string()];
        let m_vaes = vec!["flux2-vae_small.safetensors".to_string()];
        let m = build_image_graph(spec("moss", &m_clips, &m_vaes)).unwrap();
        assert_eq!(m["slg"]["class_type"], "SkipLayerGuidanceDiTSimple");
        assert_eq!(m["6"]["inputs"]["model"], json!(["slg", 0]));
        assert_eq!(m["6"]["inputs"]["cfg"], 3.0);
        assert_eq!(m["2"]["inputs"]["type"], "moss_image");

        // A missing companion is an error, never a silent first-list guess:
        // the qwen unet must not pair with the wrong qwen encoder.
        assert!(build_image_graph(spec("qwen", &z_clips, &z_vaes)).is_err());
        assert!(build_image_graph(spec("moss", &[], &m_vaes)).is_err());
    }

    #[test]
    fn every_graph_arm_provides_every_required_input() {
        // Required-input map pinned from the live /object_info on gx10
        // (ComfyUI 0.46.3, 2026-12-10). An arm missing one of these keys
        // fails server-side validation before anything renders; the
        // checkpoint arm shipped without KSampler's `model` from 0.30.5 to
        // 0.30.9 and the ming arm without the encoder's empty `images`.
        let required: &[(&str, &[&str])] = &[
            ("CheckpointLoaderSimple", &["ckpt_name"]),
            ("CLIPTextEncode", &["clip", "text"]),
            ("EmptyLatentImage", &["batch_size", "height", "width"]),
            (
                "KSampler",
                &[
                    "cfg",
                    "denoise",
                    "latent_image",
                    "model",
                    "negative",
                    "positive",
                    "sampler_name",
                    "scheduler",
                    "seed",
                    "steps",
                ],
            ),
            ("VAEDecode", &["samples", "vae"]),
            ("SaveImage", &["filename_prefix", "images"]),
            ("UNETLoader", &["unet_name", "weight_dtype"]),
            ("CLIPLoader", &["clip_name", "type"]),
            ("VAELoader", &["vae_name"]),
            (
                "EmptyHunyuanLatentVideo",
                &["batch_size", "height", "length", "width"],
            ),
            ("TextEncodeMingImageEdit", &["clip", "images", "prompt"]),
            ("ConditioningZeroOut", &["conditioning"]),
            ("QwenImage21Cache", &["device", "dtype", "model"]),
            (
                "TextEncodeQwenImage21",
                &["clip", "images", "negative_prompt", "prompt", "resolution"],
            ),
            ("EmptySD3LatentImage", &["batch_size", "height", "width"]),
            ("EmptyFlux2LatentImage", &["batch_size", "height", "width"]),
            (
                "SkipLayerGuidanceDiTSimple",
                &[
                    "double_layers",
                    "end_percent",
                    "model",
                    "single_layers",
                    "start_percent",
                ],
            ),
        ];
        fn spec<'a>(
            family: &'a str,
            clips: &'a [String],
            vaes: &'a [String],
        ) -> ImageGraphSpec<'a> {
            ImageGraphSpec {
                family,
                model: "m.safetensors",
                prompt: "x",
                negative: "",
                width: 512,
                height: 512,
                steps: 9,
                seed: 1,
                clips,
                vaes,
            }
        }
        let c = |s: &str| vec![s.to_string()];
        let graphs = [
            (
                "checkpoint",
                build_image_graph(spec("checkpoint", &[], &[])).unwrap(),
            ),
            (
                "ming",
                build_image_graph(spec(
                    "ming",
                    &c("ming_clip.safetensors"),
                    &c("ming_vae.safetensors"),
                ))
                .unwrap(),
            ),
            (
                "qwen",
                build_image_graph(spec(
                    "qwen",
                    &c("qwen3vl_8b.safetensors"),
                    &c("qwen_image_vae.safetensors"),
                ))
                .unwrap(),
            ),
            (
                "zimage",
                build_image_graph(spec(
                    "zimage",
                    &c("qwen_3_4b.safetensors"),
                    &c("ae.safetensors"),
                ))
                .unwrap(),
            ),
            (
                "flux3",
                build_image_graph(spec(
                    "flux3",
                    &c("qwen3vl_4b.safetensors"),
                    &c("flux2-vae.safetensors"),
                ))
                .unwrap(),
            ),
            (
                "moss",
                build_image_graph(spec(
                    "moss",
                    &c("qwen3.5_9b_bf16.safetensors"),
                    &c("flux2-vae_small.safetensors"),
                ))
                .unwrap(),
            ),
        ];
        for (family, graph) in graphs {
            for (node_id, node) in graph.as_object().expect("graph object") {
                let class = node["class_type"].as_str().expect("class_type");
                let Some((_, keys)) = required.iter().find(|(n, _)| *n == class) else {
                    continue;
                };
                let inputs = node["inputs"].as_object().expect("inputs object");
                for key in *keys {
                    assert!(
                        inputs.contains_key(*key),
                        "{family} graph node {node_id} ({class}) is missing required input {key}"
                    );
                }
            }
        }
    }

    #[test]
    fn comfy_models_list_diffusion_models_then_checkpoints() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            comfy_models(
                names(&["z_image_turbo_bf16.safetensors", "", "shared.safetensors"]),
                names(&["sdxl_base.safetensors", "shared.safetensors"])
            ),
            names(&[
                "z_image_turbo_bf16.safetensors",
                "shared.safetensors",
                "sdxl_base.safetensors"
            ])
        );
        let many: Vec<String> = (0..MAX_MODELS + 5).map(|i| format!("m{i}")).collect();
        assert_eq!(comfy_models(many, names(&["late"])).len(), MAX_MODELS);
    }

    #[test]
    fn loader_lists_parse_from_the_live_object_info_shape() {
        // The live /object_info/<node> shape (gx10, ComfyUI 0.46.3):
        // required is a map whose single name input wraps the candidates
        // in one extra array. Indexing `required` with [0] (the old bug)
        // would parse nothing.
        let v = json!({"UNETLoader": {"input": {"required": {
            "unet_name": [["qwen_image_2.1_int8_convrot.safetensors", "z_image_turbo_bf16.safetensors"]],
            "weight_dtype": [["default", "fp8", "fp16"]]
        }}}});
        assert_eq!(
            parse_loader_list(&v, "UNETLoader", "unet_name"),
            Some(vec![
                "qwen_image_2.1_int8_convrot.safetensors".to_string(),
                "z_image_turbo_bf16.safetensors".to_string()
            ])
        );
        // A wrong key or a missing node yields None, never a guess.
        assert_eq!(parse_loader_list(&v, "UNETLoader", "clip_name"), None);
        assert_eq!(parse_loader_list(&v, "VAELoader", "vae_name"), None);
        let array_required = json!({"X": {"input": {"required": [["a.safetensors"]]}}});
        assert_eq!(parse_loader_list(&array_required, "X", "unet_name"), None);
    }
}
