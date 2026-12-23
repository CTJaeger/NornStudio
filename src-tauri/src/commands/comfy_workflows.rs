//! ComfyUI's own workflow templates as tools for the model.
//!
//! Every ComfyUI install ships the official template package: an index
//! (`/templates/index.json`) and one workflow per template
//! (`/templates/<name>.json`). Each workflow names the model files its
//! loaders need (`properties.models`, with the folder they belong in), and
//! the server lists the files it holds per folder (`/api/models/<folder>`).
//! A scan matches the two and keeps the templates that run on THIS server
//! as they are: open-source only (no paid online nodes), every named model
//! file present under its exact name, every node known to the server, and a
//! workflow this module can turn into the server's run format. Nothing is
//! tied to one machine or one model family — another server simply yields
//! other workflows.
//!
//! The templates are stored in the editor's format (subgraphs, promoted
//! widgets, bypassed nodes); the server runs the flat API format. ComfyUI's
//! browser editor does that conversion; [`convert`] does the same here and
//! refuses whatever it does not understand instead of guessing (verified
//! against the editor's own output for all 229 open-source templates of
//! ComfyUI 0.49 / templates 0.11.135: identical for 209, refused for 16,
//! node numbering only for 2). Display-only nodes (previews, compare views)
//! are left out: nothing reads them here.
//!
//! The model sees one tool, `run_comfy_workflow`, listing the workflows the
//! user left switched on with the inputs each one takes: the text and number
//! fields the template exposes on its subgraph, and its image/video/audio
//! files, uploaded from the project or Norn's own generated folder. Results
//! are downloaded into the same generated folder as `generate_image` uses.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Manager;

use crate::providers::ToolSpec;

const INDEX_CAP: usize = 16 << 20;
const TEMPLATE_CAP: usize = 8 << 20;
const OBJECT_INFO_CAP: usize = 64 << 20;
const LIST_CAP: usize = 4 << 20;
const HISTORY_CAP: usize = 8 << 20;
const UPLOAD_CAP: u64 = 512 << 20;
const DOWNLOAD_CAP: u64 = 2 << 30;
const TEXT_CAP: usize = 20_000;
/// A video can take many minutes on a home GPU.
const RUN_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const POLL: Duration = Duration::from_secs(3);
const SCAN_CONCURRENCY: usize = 6;
/// Workflows named in the tool description at most.
const MAX_LISTED: usize = 40;
const STORE_FILE: &str = "comfy-workflows.json";
pub const TOOL_NAME: &str = "run_comfy_workflow";

const MODEL_EXT: &[&str] = &[
    ".safetensors",
    ".ckpt",
    ".pt",
    ".pth",
    ".bin",
    ".gguf",
    ".onnx",
    ".sft",
];
/// Editor-only nodes: never sent to the server.
const VIRTUAL: &[&str] = &["Note", "MarkdownNote", "Reroute", "PrimitiveNode"];
const WIDGET_TYPES: &[&str] = &["INT", "FLOAT", "STRING", "BOOLEAN", "COMBO"];
const DYNAMIC: &str = "COMFY_DYNAMICCOMBO_V3";
const AUTOGROW: &str = "COMFY_AUTOGROW_V3";
/// Loader nodes whose file the model hands in: class, kind, extensions.
const FILE_NODES: &[(&str, &str)] = &[
    ("LoadImage", "image"),
    ("LoadVideo", "video"),
    ("LoadAudio", "audio"),
];

// -- catalog ------------------------------------------------------------------

/// One input field the model may set.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Param {
    /// The name the model uses.
    pub key: String,
    pub label: String,
    /// `text` | `int` | `float` | `bool` | `choice`.
    pub kind: String,
    pub default: Value,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub choices: Vec<String>,
    /// Where it goes: the top-level node id, and the subgraph input (on a
    /// subgraph node) or widget (on a plain node).
    pub node: String,
    pub input: String,
    /// True on a subgraph node: the value is that node's promoted widget.
    pub promoted: bool,
}

/// One image, video or audio file the workflow loads.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileInput {
    pub key: String,
    pub label: String,
    pub kind: String,
    pub node: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub name: String,
    pub title: String,
    pub description: String,
    /// The template's category: image, video, audio, 3d, llm.
    pub media: String,
    pub params: Vec<Param>,
    pub files: Vec<FileInput>,
}

/// An open-source template that does not run here, and why.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Skipped {
    pub name: String,
    pub title: String,
    pub media: String,
    /// models | unsupported | fixed | unreadable
    pub reason: String,
    /// The missing model files, or what the conversion did not understand.
    pub detail: String,
}

const SKIP_DETAIL_CHARS: usize = 200;

/// Why a template is no tool on this server; None when it runs.
fn skip_reason(
    ui: &Value,
    oi: &Value,
    have: &HashMap<String, HashSet<String>>,
) -> Option<(&'static str, String)> {
    let missing = missing_models(&required_models(ui), have);
    if !missing.is_empty() {
        return Some(("models", missing.join(", ")));
    }
    if let Err(e) = convert(ui, oi) {
        return Some(("unsupported", e));
    }
    let (params, files) = inputs_of(ui, oi);
    // A workflow the model could not steer is no tool.
    let steerable = params.iter().any(|p| p.kind == "text") || !files.is_empty();
    (!steerable).then(|| ("fixed", String::new()))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub base: String,
    pub comfy_version: String,
    pub templates_version: String,
    pub scanned_at: u64,
    /// Open-source templates looked at.
    pub checked: usize,
    pub workflows: Vec<Workflow>,
    /// The checked templates that do not run here.
    #[serde(default)]
    pub skipped: Vec<Skipped>,
    /// Names the user switched off; kept across scans.
    #[serde(default)]
    pub off: Vec<String>,
}

fn store_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|e| format!("config dir unavailable: {e}"))?
        .join(STORE_FILE))
}

fn load_store(app: &tauri::AppHandle) -> BTreeMap<String, Catalog> {
    store_path(app)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store(app: &tauri::AppHandle, store: &BTreeMap<String, Catalog>) -> Result<(), String> {
    let path = store_path(app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create config dir: {e}"))?;
    }
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("cannot write {STORE_FILE}: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("cannot write {STORE_FILE}: {e}"))
}

fn check_base(base: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://"))
        || base.len() > 256
        || base.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("unsupported ComfyUI address {base}"));
    }
    Ok(base.to_string())
}

#[tauri::command]
pub fn comfy_workflows_get(app: tauri::AppHandle, base: String) -> Option<Catalog> {
    let base = check_base(&base).ok()?;
    load_store(&app).remove(&base)
}

#[tauri::command]
pub fn comfy_workflow_switch(
    app: tauri::AppHandle,
    base: String,
    name: String,
    on: bool,
) -> Result<Catalog, String> {
    let base = check_base(&base)?;
    let mut store = load_store(&app);
    let catalog = store
        .get_mut(&base)
        .ok_or_else(|| "no workflows checked for this server yet".to_string())?;
    catalog.off.retain(|n| n != &name);
    if !on && catalog.workflows.iter().any(|w| w.name == name) {
        catalog.off.push(name);
    }
    let out = catalog.clone();
    save_store(&app, &store)?;
    Ok(out)
}

#[tauri::command]
pub async fn comfy_workflows_scan(app: tauri::AppHandle, base: String) -> Result<Catalog, String> {
    let base = check_base(&base)?;
    let mut catalog = scan(&base).await?;
    let mut store = load_store(&app);
    if let Some(old) = store.get(&base) {
        catalog.off = old
            .off
            .iter()
            .filter(|n| catalog.workflows.iter().any(|w| &&w.name == n))
            .cloned()
            .collect();
    }
    store.insert(base, catalog.clone());
    save_store(&app, &store)?;
    Ok(catalog)
}

/// How long a turn waits for the first check of a server.
const FIRST_CHECK_WAIT: Duration = Duration::from_secs(25);

/// A server that was never checked is checked now, once per run of the app:
/// without the check the model has no workflow tool and works the server by
/// hand, one command after the other. The turn waits a moment for it; a
/// check that takes longer goes on behind it and serves the next turn.
pub async fn check_unseen(app: &tauri::AppHandle, base: &str) {
    static TRIED: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let Ok(base) = check_base(base) else {
        return;
    };
    if load_store(app).contains_key(&base) {
        return;
    }
    let first = TRIED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(base.clone());
    if !first {
        return;
    }
    let app = app.clone();
    let check = tauri::async_runtime::spawn(async move {
        if let Err(e) = comfy_workflows_scan(app, base.clone()).await {
            log::warn!("comfy workflows: first check of {base} failed: {e}");
        }
    });
    let _ = tokio::time::timeout(FIRST_CHECK_WAIT, check).await;
}

// -- http ---------------------------------------------------------------------

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client init failed: {e}"))
}

async fn get_json(client: &reqwest::Client, url: &str, cap: usize) -> Result<Value, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("{url}: HTTP {}", resp.status().as_u16()));
    }
    let bytes = super::web::read_capped_stream(resp, cap, url).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{url}: not JSON ({e})"))
}

/// A path segment the server gets from us: plain names only.
fn safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ' | '(' | ')'))
}

fn url_segment(s: &str) -> String {
    s.replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

/// `0.11.0` <= `0.49.0`; an unreadable version never excludes.
fn version_at_least(have: &str, need: &str) -> bool {
    let parse = |v: &str| -> Option<Vec<u64>> {
        v.trim()
            .trim_start_matches('v')
            .split('.')
            .map(|p| p.parse().ok())
            .collect()
    };
    match (parse(have), parse(need)) {
        (Some(h), Some(n)) => h >= n,
        _ => true,
    }
}

/// A JSON value plus, for an object, its keys in document order.
struct Ordered(Value, Vec<String>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{MapAccess, SeqAccess, Visitor};
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Ordered, E> {
                Ok(Ordered(Value::Bool(v), Vec::new()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Ordered, E> {
                Ok(Ordered(json!(v), Vec::new()))
            }
            fn visit_string<E>(self, v: String) -> Result<Ordered, E> {
                Ok(Ordered(Value::String(v), Vec::new()))
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered(Value::Null, Vec::new()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(Ordered(v, _)) = seq.next_element()? {
                    out.push(v);
                }
                Ok(Ordered(Value::Array(out), Vec::new()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut out = Map::new();
                let mut keys = Vec::new();
                let mut order = Map::new();
                while let Some((k, Ordered(v, inner))) = map.next_entry::<String, Ordered>()? {
                    if matches!(k.as_str(), "required" | "optional") && v.is_object() {
                        order.insert(k.clone(), json!(inner));
                    }
                    keys.push(k.clone());
                    out.insert(k, v);
                }
                if !order.is_empty() && !out.contains_key("input_order") {
                    out.insert("input_order".into(), Value::Object(order));
                }
                Ok(Ordered(Value::Object(out), keys))
            }
        }
        d.deserialize_any(V)
    }
}

/// The server's node descriptions. A dynamic combo's fields come without
/// an `input_order`, and their order decides which stored value belongs to
/// which field, while a plain map sorts them: every `required`/`optional`
/// pair gets the order of the text, the way the server orders its nodes.
fn parse_object_info(bytes: &[u8]) -> Result<Value, String> {
    serde_json::from_slice::<Ordered>(bytes)
        .map(|o| o.0)
        .map_err(|e| format!("object_info: not JSON ({e})"))
}

async fn get_object_info(client: &reqwest::Client, base: &str) -> Result<Value, String> {
    let url = format!("{base}/object_info");
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("{url}: HTTP {}", resp.status().as_u16()));
    }
    parse_object_info(&super::web::read_capped_stream(resp, OBJECT_INFO_CAP, &url).await?)
}

// -- scan ---------------------------------------------------------------------

/// The model files a workflow names, as (folder, file).
fn required_models(ui: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut walk = |nodes: &Value| {
        for node in nodes.as_array().into_iter().flatten() {
            let models = node.pointer("/properties/models").and_then(Value::as_array);
            for m in models.into_iter().flatten() {
                if let (Some(dir), Some(name)) = (
                    m.get("directory").and_then(Value::as_str),
                    m.get("name").and_then(Value::as_str),
                ) {
                    out.push((dir.to_string(), name.to_string()));
                }
            }
        }
    };
    walk(&ui["nodes"]);
    for sg in subgraphs(ui) {
        walk(&sg["nodes"]);
    }
    out.sort();
    out.dedup();
    out
}

fn missing_models(
    need: &[(String, String)],
    have: &HashMap<String, HashSet<String>>,
) -> Vec<String> {
    need.iter()
        .filter(|(dir, name)| !have.get(dir).is_some_and(|files| files.contains(name)))
        .map(|(dir, name)| format!("{dir}/{name}"))
        .collect()
}

async fn scan(base: &str) -> Result<Catalog, String> {
    let http = client(Duration::from_secs(60))?;
    let stats = get_json(&http, &format!("{base}/system_stats"), LIST_CAP).await?;
    let comfy_version = stats
        .pointer("/system/comfyui_version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let templates_version = stats
        .pointer("/system/installed_templates_version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let index = get_json(&http, &format!("{base}/templates/index.json"), INDEX_CAP)
        .await
        .map_err(|e| format!("this ComfyUI offers no template list ({e})"))?;
    let oi = get_object_info(&http, base).await?;
    let folders = get_json(&http, &format!("{base}/api/models"), LIST_CAP).await?;
    let mut have: HashMap<String, HashSet<String>> = HashMap::new();
    for folder in folders
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !safe_segment(folder) {
            continue;
        }
        let url = format!("{base}/api/models/{}", url_segment(folder));
        let files = get_json(&http, &url, LIST_CAP).await.unwrap_or(Value::Null);
        have.insert(
            folder.to_string(),
            files
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        );
    }

    // (name, title, description, category type)
    let mut candidates = Vec::new();
    for category in index.as_array().into_iter().flatten() {
        let media = category["type"].as_str().unwrap_or("image").to_string();
        for t in category["templates"].as_array().into_iter().flatten() {
            let Some(name) = t["name"].as_str() else {
                continue;
            };
            let min = t["minComfyUIVersion"].as_str().unwrap_or("0");
            if t["openSource"] != Value::Bool(true)
                || !safe_segment(name)
                || !version_at_least(&comfy_version, min)
            {
                continue;
            }
            candidates.push((
                name.to_string(),
                t["title"].as_str().unwrap_or(name).to_string(),
                t["description"].as_str().unwrap_or_default().to_string(),
                media.clone(),
            ));
        }
    }
    let checked = candidates.len();
    let have = &have;
    let oi = &oi;
    let http = &http;
    let results = futures_util::stream::iter(candidates)
        .map(|(name, title, description, media)| async move {
            let url = format!("{base}/templates/{}.json", url_segment(&name));
            let skip = |reason: &str, detail: String| Skipped {
                name: name.clone(),
                title: title.clone(),
                media: media.clone(),
                reason: reason.to_string(),
                detail: detail.chars().take(SKIP_DETAIL_CHARS).collect(),
            };
            let ui = match get_json(http, &url, TEMPLATE_CAP).await {
                Ok(ui) => ui,
                Err(e) => return Err(skip("unreadable", e)),
            };
            if let Some((reason, detail)) = skip_reason(&ui, oi, have) {
                return Err(skip(reason, detail));
            }
            let (params, files) = inputs_of(&ui, oi);
            Ok(Workflow {
                name,
                title,
                description,
                media,
                params,
                files,
            })
        })
        .buffer_unordered(SCAN_CONCURRENCY)
        .collect::<Vec<Result<Workflow, Skipped>>>()
        .await;
    let mut workflows = Vec::new();
    let mut skipped = Vec::new();
    for result in results {
        match result {
            Ok(w) => workflows.push(w),
            Err(s) => skipped.push(s),
        }
    }
    workflows.sort_by(|a, b| a.media.cmp(&b.media).then(a.title.cmp(&b.title)));
    skipped.sort_by(|a, b| a.media.cmp(&b.media).then(a.title.cmp(&b.title)));
    Ok(Catalog {
        base: base.to_string(),
        comfy_version,
        templates_version,
        scanned_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
        checked,
        workflows,
        skipped,
        off: Vec::new(),
    })
}

// -- conversion -----------------------------------------------------------------

fn subgraphs(ui: &Value) -> impl Iterator<Item = &Value> {
    ui.pointer("/definitions/subgraphs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn id_of(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

/// A node's inputs as the server describes them, in widget order:
/// required, then optional, each in the server's `input_order`.
fn spec_inputs(spec: &Value) -> Vec<(String, Value, Value)> {
    let mut out = Vec::new();
    for sect in ["required", "optional"] {
        let defs = &spec["input"][sect];
        let Some(map) = defs.as_object() else {
            continue;
        };
        let order: Vec<String> = spec["input_order"][sect]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| map.keys().cloned().collect());
        for name in order {
            if let Some(def) = map.get(&name) {
                out.push((
                    name,
                    def.get(0).cloned().unwrap_or(Value::Null),
                    def.get(1).cloned().unwrap_or_else(|| json!({})),
                ));
            }
        }
    }
    out
}

fn dynamic_inputs(opts: &Value, key: &Value) -> Vec<(String, Value, Value)> {
    let option = opts["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| &o["key"] == key);
    match option {
        Some(option) => spec_inputs(&json!({
            "input": option["inputs"],
            "input_order": option["inputs"]["input_order"],
        })),
        None => Vec::new(),
    }
}

fn is_widget(t: &Value, o: &Value) -> bool {
    match t {
        Value::Array(_) => true,
        Value::String(s) if WIDGET_TYPES.contains(&s.as_str()) => {
            o["forceInput"] != Value::Bool(true)
        }
        Value::String(s) if s == DYNAMIC => true,
        _ => o["socketless"] == Value::Bool(true) || o.get("default").is_some(),
    }
}

fn default_of(t: &Value, o: &Value) -> Value {
    if let Some(d) = o.get("default") {
        return d.clone();
    }
    if let Some(first) = t.as_array().and_then(|a| a.first()) {
        return first.clone();
    }
    if let Some(first) = o["options"].as_array().and_then(|a| a.first()) {
        return first.get("key").cloned().unwrap_or_else(|| first.clone());
    }
    match t.as_str() {
        Some("INT") => json!(0),
        Some("FLOAT") => json!(0.0),
        Some("STRING") => json!(""),
        Some("BOOLEAN") => json!(false),
        _ => Value::Null,
    }
}

/// The editor sends a list value wrapped, so the server does not read it as
/// a link.
fn wrap(v: Value) -> Value {
    if v.is_array() {
        json!({ "__value__": v })
    } else {
        v
    }
}

fn takes_control(t: &Value, o: &Value) -> bool {
    matches!(t.as_str(), Some("INT" | "FLOAT"))
        && matches!(
            &o["control_after_generate"],
            Value::Bool(true) | Value::String(_)
        )
}

/// Positional widget values, the editor's way: one per widget, a seed's
/// "control after generate" right behind it, a dynamic combo's own fields
/// behind its choice, defaults for widgets a template predates.
fn take_widgets(
    list: &[(String, Value, Value)],
    values: &[Value],
    prefix: &str,
    out: &mut Map<String, Value>,
) -> usize {
    let mut i = 0;
    for (name, t, o) in list {
        if !is_widget(t, o) {
            continue;
        }
        let stored = values.get(i).cloned();
        let from_values = stored.is_some();
        let v = stored.unwrap_or_else(|| default_of(t, o));
        if from_values {
            i += 1;
        }
        out.insert(format!("{prefix}{name}"), wrap(v.clone()));
        if takes_control(t, o) && from_values {
            i += 1;
        }
        if t.as_str() == Some(DYNAMIC) {
            let sub = dynamic_inputs(o, &v);
            i += take_widgets(
                &sub,
                values.get(i..).unwrap_or(&[]),
                &format!("{prefix}{name}."),
                out,
            );
        }
    }
    i
}

fn walk_named(
    list: &[(String, Value, Value)],
    named: &Map<String, Value>,
    prefix: &str,
    out: &mut Map<String, Value>,
) {
    for (name, t, o) in list {
        if !is_widget(t, o) {
            continue;
        }
        let key = format!("{prefix}{name}");
        let v = named.get(&key).cloned().unwrap_or_else(|| default_of(t, o));
        out.insert(key.clone(), wrap(v.clone()));
        if t.as_str() == Some(DYNAMIC) {
            walk_named(&dynamic_inputs(o, &v), named, &format!("{key}."), out);
        }
    }
}

/// A node's widget values by name. Newer templates carry them named, which
/// survives inputs the server added later; older ones only by position.
fn node_widgets(node: &Value, spec: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(map) = node["widgets_values"].as_object() {
        for (k, v) in map {
            out.insert(k.clone(), wrap(v.clone()));
        }
        return out;
    }
    let list = spec_inputs(spec);
    if let Some(named) = node["widgets_values_named"].as_object() {
        walk_named(&list, named, "", &mut out);
        return out;
    }
    let values = node["widgets_values"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    take_widgets(&list, &values, "", &mut out);
    out
}

/// An output node that saves nothing (previews, compare views).
fn display_only(spec: &Value) -> bool {
    spec["output_node"] == Value::Bool(true)
        && !spec_inputs(spec)
            .iter()
            .any(|(n, _, _)| n == "filename_prefix")
}

/// A subgraph input is a promoted widget when one of its links ends on an
/// inner widget.
fn feeds_widget(sg: &Value, sg_in: &Value) -> bool {
    let links: HashMap<i64, &Value> = sg["links"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| Some((id_of(&l["id"])?, l)))
        .collect();
    sg_in["linkIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(id_of)
        .filter_map(|lid| links.get(&lid))
        .any(|l| {
            let target = id_of(&l["target_id"]);
            let slot = l["target_slot"].as_u64().unwrap_or(u64::MAX) as usize;
            sg["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|n| id_of(&n["id"]) == target)
                .and_then(|n| n["inputs"].get(slot))
                .is_some_and(|i| i.get("widget").is_some_and(|w| !w.is_null()))
        })
}

/// The promoted widget names of a subgraph, in the order the instance's
/// `widgets_values` holds them.
fn promoted_names(sg: &Value) -> Vec<String> {
    sg["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| feeds_widget(sg, i))
        .filter_map(|i| i["name"].as_str().map(str::to_string))
        .collect()
}

struct Index<'a> {
    nodes: HashMap<i64, &'a Value>,
    order: Vec<&'a Value>,
    links: HashMap<i64, (i64, usize)>,
    targets: HashMap<i64, (i64, usize)>,
}

impl<'a> Index<'a> {
    fn new(nodes: &'a Value, links: &'a Value) -> Self {
        let mut index = Index {
            nodes: HashMap::new(),
            order: Vec::new(),
            links: HashMap::new(),
            targets: HashMap::new(),
        };
        for n in nodes.as_array().into_iter().flatten() {
            if let Some(id) = id_of(&n["id"]) {
                index.nodes.insert(id, n);
                index.order.push(n);
            }
        }
        for l in links.as_array().into_iter().flatten() {
            let slot = |v: &Value| v.as_u64().unwrap_or(u64::MAX) as usize;
            let parsed = if let Some(a) = l.as_array() {
                (|| {
                    Some((
                        id_of(a.first()?)?,
                        (id_of(a.get(1)?)?, slot(a.get(2)?)),
                        (id_of(a.get(3)?)?, slot(a.get(4)?)),
                    ))
                })()
            } else {
                (|| {
                    Some((
                        id_of(&l["id"])?,
                        (id_of(&l["origin_id"])?, slot(&l["origin_slot"])),
                        (id_of(&l["target_id"])?, slot(&l["target_slot"])),
                    ))
                })()
            };
            if let Some((id, origin, target)) = parsed {
                index.links.insert(id, origin);
                index.targets.insert(id, target);
            }
        }
        index
    }
}

#[derive(Clone)]
struct Frame<'s, 'a> {
    index: &'s Index<'a>,
    prefix: String,
    /// The subgraph node this frame is the inside of.
    instance: Option<&'a Value>,
}

struct Converter<'a> {
    oi: &'a Value,
    defs: HashMap<&'a str, &'a Value>,
    inner: HashMap<&'a str, Index<'a>>,
}

impl<'a> Converter<'a> {
    fn spec(&self, class: &str) -> Result<&'a Value, String> {
        let spec = self
            .oi
            .get(class)
            .ok_or_else(|| format!("the server has no node {class}"))?;
        if spec["api_node"] == Value::Bool(true) {
            return Err(format!("{class} is a paid online node"));
        }
        Ok(spec)
    }

    fn child<'s>(
        &'s self,
        frame: &Frame<'s, 'a>,
        node: &'a Value,
        class: &str,
    ) -> Result<Frame<'s, 'a>, String> {
        let index = self
            .inner
            .get(class)
            .ok_or_else(|| format!("subgraph {class} is not defined"))?;
        let id = id_of(&node["id"]).ok_or("a node without an id")?;
        Ok(Frame {
            index,
            prefix: format!("{}{id}:", frame.prefix),
            instance: Some(node),
        })
    }

    /// Where a link's value comes from: a `[node, slot]` reference, a fixed
    /// value, or nothing (a muted source).
    fn resolve<'s>(
        &'s self,
        frames: &[Frame<'s, 'a>],
        link: i64,
        depth: usize,
    ) -> Result<Option<Value>, String> {
        if depth > 64 {
            return Err("link chain too deep".into());
        }
        let frame = frames.last().ok_or("no graph")?;
        let Some(&(origin, slot)) = frame.index.links.get(&link) else {
            return Ok(None);
        };
        if origin == -10 {
            // The subgraph's own input: the outer node's link, or its
            // promoted widget value.
            let inst = frame
                .instance
                .ok_or("a subgraph input outside a subgraph")?;
            let class = inst["type"].as_str().unwrap_or_default();
            let sg = self.defs.get(class).ok_or("unknown subgraph")?;
            let sg_in = sg["inputs"]
                .get(slot)
                .ok_or("subgraph input out of range")?;
            let name = sg_in["name"].as_str().unwrap_or_default();
            let parent = &frames[..frames.len() - 1];
            let outer = inst["inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|i| i["name"].as_str() == Some(name));
            if let Some(l) = outer.and_then(|i| id_of(&i["link"]))
                && let Some(v) = self.resolve(parent, l, depth + 1)?
            {
                return Ok(Some(v));
            }
            let promoted = outer.is_some_and(|i| i.get("widget").is_some_and(|w| !w.is_null()))
                || sg_in["type"]
                    .as_str()
                    .is_some_and(|t| WIDGET_TYPES.contains(&t));
            return Ok(if promoted {
                self.instance_widget(inst, name).ok()
            } else {
                None
            });
        }
        let Some(node) = frame.index.nodes.get(&origin) else {
            return Ok(None);
        };
        let mode = node["mode"].as_i64().unwrap_or(0);
        let class = node["type"].as_str().unwrap_or_default();
        if mode == 2 {
            return Ok(None);
        }
        if class == "Reroute" {
            return match node["inputs"].get(0).and_then(|i| id_of(&i["link"])) {
                Some(l) => self.resolve(frames, l, depth + 1),
                None => Ok(None),
            };
        }
        if class == "PrimitiveNode" {
            return Ok(Some(wrap(
                node["widgets_values"]
                    .get(0)
                    .cloned()
                    .unwrap_or(Value::Null),
            )));
        }
        if mode == 4 {
            // Bypassed: the first input of a matching type passes through.
            let out_type = node["outputs"].get(slot).map(|o| o["type"].clone());
            let types = |v: &Value| -> HashSet<String> {
                v.as_str()
                    .unwrap_or("*")
                    .split(',')
                    .map(str::to_string)
                    .collect()
            };
            let want = out_type.as_ref().map(types).unwrap_or_default();
            for input in node["inputs"].as_array().into_iter().flatten() {
                let Some(l) = id_of(&input["link"]) else {
                    continue;
                };
                let have = types(&input["type"]);
                if have.contains("*") || want.contains("*") || !have.is_disjoint(&want) {
                    return self.resolve(frames, l, depth + 1);
                }
            }
            return Ok(None);
        }
        if self.defs.contains_key(class) {
            let sg = self.defs[class];
            let child = self.child(frame, node, class)?;
            let lid = sg["outputs"]
                .get(slot)
                .and_then(|o| o["linkIds"].get(0))
                .and_then(id_of);
            let Some(lid) = lid else {
                return Ok(None);
            };
            let mut inner = frames.to_vec();
            inner.push(child);
            return self.resolve(&inner, lid, depth + 1);
        }
        let id = id_of(&node["id"]).ok_or("a node without an id")?;
        Ok(Some(json!([format!("{}{id}", frame.prefix), slot])))
    }

    /// The value of a subgraph node's promoted widget.
    fn instance_widget(&self, inst: &Value, name: &str) -> Result<Value, String> {
        let class = inst["type"].as_str().unwrap_or_default();
        let sg = self.defs.get(class).ok_or("unknown subgraph")?;
        let names = promoted_names(sg);
        if let (Some(i), Some(values)) = (
            names.iter().position(|n| n == name),
            inst["widgets_values"].as_array(),
        ) && let Some(v) = values.get(i)
        {
            return Ok(wrap(v.clone()));
        }
        // Not stored on the node: the inner widget it feeds.
        let sg_in = sg["inputs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["name"].as_str() == Some(name))
            .ok_or("no such subgraph input")?;
        for lid in sg_in["linkIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(id_of)
        {
            for node in sg["nodes"].as_array().into_iter().flatten() {
                for input in node["inputs"].as_array().into_iter().flatten() {
                    if id_of(&input["link"]) == Some(lid)
                        && let Some(widget) = input["widget"]["name"].as_str()
                    {
                        let spec = self.spec(node["type"].as_str().unwrap_or_default())?;
                        if let Some(v) = node_widgets(node, spec).get(widget) {
                            return Ok(v.clone());
                        }
                    }
                }
            }
        }
        Err(format!("no value for {name}"))
    }

    fn emit<'s>(
        &'s self,
        frames: &[Frame<'s, 'a>],
        out: &mut Map<String, Value>,
    ) -> Result<(), String> {
        let frame = frames.last().ok_or("no graph")?;
        for node in &frame.index.order {
            let node: &'a Value = node;
            let mode = node["mode"].as_i64().unwrap_or(0);
            let class = node["type"].as_str().ok_or("a node without a type")?;
            if matches!(mode, 2 | 4) || VIRTUAL.contains(&class) {
                continue;
            }
            if self.defs.contains_key(class) {
                let mut inner = frames.to_vec();
                inner.push(self.child(frame, node, class)?);
                self.emit(&inner, out)?;
                continue;
            }
            let spec = self.spec(class)?;
            if display_only(spec) {
                continue;
            }
            let id = id_of(&node["id"]).ok_or("a node without an id")?;
            let mut inputs = node_widgets(node, spec);
            for (slot, input) in node["inputs"].as_array().into_iter().flatten().enumerate() {
                let Some(link) = id_of(&input["link"]) else {
                    continue;
                };
                if frame
                    .index
                    .targets
                    .get(&link)
                    .is_some_and(|&t| t != (id, slot))
                {
                    return Err(format!("link {link} of {class} disagrees with its slot"));
                }
                let name = input["name"].as_str().ok_or("an input without a name")?;
                if let Some(v) = self.resolve(frames, link, 0)? {
                    inputs.insert(name.to_string(), v);
                }
            }
            let mut growing = HashSet::new();
            for (name, t, o) in spec_inputs(spec) {
                if t.as_str() == Some(AUTOGROW) {
                    let tpl = &o["template"]["input"];
                    for sect in ["required", "optional"] {
                        for def in tpl[sect].as_object().into_iter().flatten().map(|(_, d)| d) {
                            let (t2, o2) =
                                (&def[0], def.get(1).cloned().unwrap_or_else(|| json!({})));
                            if is_widget(t2, &o2) {
                                return Err(format!("{class} has a growing list of fields"));
                            }
                        }
                    }
                    growing.insert(name);
                }
            }
            for name in spec["input"]["required"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k)
            {
                let grown = growing.contains(name)
                    && inputs.keys().any(|k| k.starts_with(&format!("{name}.")));
                if !grown && !inputs.contains_key(name) {
                    return Err(format!("{class}.{name} has no value"));
                }
            }
            out.insert(
                format!("{}{id}", frame.prefix),
                json!({ "inputs": inputs, "class_type": class }),
            );
        }
        Ok(())
    }
}

/// The editor's workflow as the server's run format, or why not.
pub fn convert(ui: &Value, oi: &Value) -> Result<Map<String, Value>, String> {
    let defs: HashMap<&str, &Value> = subgraphs(ui)
        .filter_map(|sg| Some((sg["id"].as_str()?, sg)))
        .collect();
    let inner = defs
        .iter()
        .map(|(id, sg)| (*id, Index::new(&sg["nodes"], &sg["links"])))
        .collect();
    let converter = Converter { oi, defs, inner };
    let top = Index::new(&ui["nodes"], &ui["links"]);
    let frames = [Frame {
        index: &top,
        prefix: String::new(),
        instance: None,
    }];
    let mut out = Map::new();
    converter.emit(&frames, &mut out)?;
    if out.is_empty() {
        return Err("the workflow has no node to run".into());
    }
    Ok(out)
}

// -- inputs ---------------------------------------------------------------------

fn is_model_file(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let s = s.to_ascii_lowercase();
        MODEL_EXT.iter().any(|e| s.ends_with(e))
    })
}

/// The spec of the inner widget a subgraph input feeds.
fn inner_widget_spec<'v>(sg: &'v Value, name: &str, oi: &'v Value) -> Option<(Value, Value)> {
    let sg_in = sg["inputs"]
        .as_array()?
        .iter()
        .find(|i| i["name"].as_str() == Some(name))?;
    for lid in sg_in["linkIds"].as_array()?.iter().filter_map(id_of) {
        for node in sg["nodes"].as_array()? {
            for input in node["inputs"].as_array().into_iter().flatten() {
                if id_of(&input["link"]) != Some(lid) {
                    continue;
                }
                let widget = input["widget"]["name"].as_str()?;
                let spec = oi.get(node["type"].as_str()?)?;
                let (head, rest) = widget.split_once('.').unwrap_or((widget, ""));
                let (_, t, o) = spec_inputs(spec).into_iter().find(|(n, _, _)| n == head)?;
                if rest.is_empty() {
                    return Some((t, o));
                }
                // A field of a dynamic combo: look it up in any option.
                for option in o["options"].as_array().into_iter().flatten() {
                    for sect in ["required", "optional"] {
                        if let Some(def) = option["inputs"][sect].get(rest) {
                            return Some((
                                def.get(0).cloned().unwrap_or(Value::Null),
                                def.get(1).cloned().unwrap_or_else(|| json!({})),
                            ));
                        }
                    }
                }
                return None;
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn param_from(
    key: String,
    label: String,
    t: &Value,
    o: &Value,
    value: &Value,
    node: String,
    input: String,
    promoted: bool,
) -> Option<Param> {
    let mut choices: Vec<String> = Vec::new();
    let kind = match t {
        Value::Array(list) => {
            choices = list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            "choice"
        }
        Value::String(s) => match s.as_str() {
            "STRING" => "text",
            "INT" => "int",
            "FLOAT" => "float",
            "BOOLEAN" => "bool",
            "COMBO" | DYNAMIC => {
                for option in o["options"].as_array().into_iter().flatten() {
                    if let Some(k) = option.get("key").unwrap_or(option).as_str() {
                        choices.push(k.to_string());
                    }
                }
                "choice"
            }
            _ => return None,
        },
        _ => return None,
    };
    if kind == "choice" && (choices.is_empty() || choices.iter().any(|c| is_model_file(&json!(c))))
    {
        return None;
    }
    Some(Param {
        key,
        label,
        kind: kind.to_string(),
        default: value.clone(),
        min: o["min"].as_f64(),
        max: o["max"].as_f64(),
        choices,
        node,
        input,
        promoted,
    })
}

/// What the model may hand a workflow: the fields its top-level subgraphs
/// expose (minus model files and seeds), the multi-line text fields of its
/// top-level nodes, and its image/video/audio loaders.
pub fn inputs_of(ui: &Value, oi: &Value) -> (Vec<Param>, Vec<FileInput>) {
    let defs: HashMap<&str, &Value> = subgraphs(ui)
        .filter_map(|sg| Some((sg["id"].as_str()?, sg)))
        .collect();
    let mut params: Vec<Param> = Vec::new();
    let mut files: Vec<FileInput> = Vec::new();
    for node in ui["nodes"].as_array().into_iter().flatten() {
        if node["mode"].as_i64().unwrap_or(0) != 0 {
            continue;
        }
        let Some(id) = id_of(&node["id"]).map(|i| i.to_string()) else {
            continue;
        };
        let class = node["type"].as_str().unwrap_or_default();
        let title = node["title"].as_str().filter(|t| !t.trim().is_empty());
        if let Some((_, kind)) = FILE_NODES.iter().find(|(c, _)| *c == class) {
            files.push(FileInput {
                key: String::new(),
                label: title.unwrap_or(kind).to_string(),
                kind: kind.to_string(),
                node: id,
            });
            continue;
        }
        if let Some(sg) = defs.get(class) {
            let values = node["widgets_values"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for (i, name) in promoted_names(sg).iter().enumerate() {
                let Some(value) = values.get(i) else {
                    continue;
                };
                let outer = node["inputs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|x| x["name"].as_str() == Some(name));
                if outer.is_some_and(|x| !x["link"].is_null()) || is_model_file(value) {
                    continue;
                }
                let label = outer
                    .and_then(|x| x["label"].as_str())
                    .unwrap_or(name)
                    .to_string();
                if name.contains("seed") || label.contains("seed") {
                    continue;
                }
                let (t, o) = inner_widget_spec(sg, name, oi).unwrap_or_else(|| {
                    let ty = sg["inputs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|x| x["name"].as_str() == Some(name))
                        .map(|x| x["type"].clone())
                        .unwrap_or(Value::Null);
                    (ty, json!({}))
                });
                if let Some(p) = param_from(
                    label.clone(),
                    label,
                    &t,
                    &o,
                    value,
                    id.clone(),
                    name.clone(),
                    true,
                ) {
                    params.push(p);
                }
            }
            continue;
        }
        if VIRTUAL.contains(&class) {
            continue;
        }
        let Some(spec) = oi.get(class) else {
            continue;
        };
        let values = node_widgets(node, spec);
        for (name, t, o) in spec_inputs(spec) {
            if t.as_str() != Some("STRING") || o["multiline"] != Value::Bool(true) {
                continue;
            }
            let linked = node["inputs"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| x["name"].as_str() == Some(&name) && !x["link"].is_null());
            let Some(value) = values.get(&name) else {
                continue;
            };
            if linked {
                continue;
            }
            let label = title.unwrap_or(&name).to_string();
            if let Some(p) =
                param_from(label.clone(), label, &t, &o, value, id.clone(), name, false)
            {
                params.push(p);
            }
        }
    }
    // Keys the model can type: lower case, underscores, unique.
    let mut seen: HashSet<String> = HashSet::new();
    let mut unique = |label: &str| -> String {
        let mut base: String = label
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
            .split('_')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("_");
        if base.is_empty() {
            base = "input".into();
        }
        let mut key = base.clone();
        let mut n = 2;
        while !seen.insert(key.clone()) {
            key = format!("{base}_{n}");
            n += 1;
        }
        key
    };
    for p in &mut params {
        p.key = unique(&p.label);
    }
    for f in &mut files {
        f.key = unique(&f.label);
    }
    (params, files)
}

/// A value the model gave for a field, checked against what the field takes.
fn checked_value(p: &Param, v: &Value) -> Result<Value, String> {
    let bad = |what: &str| Err(format!("\"{}\" {what}", p.key));
    let in_range = |x: f64| p.min.is_none_or(|m| x >= m) && p.max.is_none_or(|m| x <= m);
    match p.kind.as_str() {
        "text" => match v.as_str() {
            Some(s) if s.chars().count() <= TEXT_CAP => Ok(json!(s)),
            Some(_) => bad("is too long"),
            None => bad("takes text"),
        },
        "int" => match v
            .as_i64()
            .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
        {
            Some(i) if in_range(i as f64) => Ok(json!(i)),
            Some(_) => bad(&format!("must lie between {:?} and {:?}", p.min, p.max)),
            None => bad("takes a whole number"),
        },
        "float" => match v.as_f64() {
            Some(f) if f.is_finite() && in_range(f) => Ok(json!(f)),
            Some(_) => bad(&format!("must lie between {:?} and {:?}", p.min, p.max)),
            None => bad("takes a number"),
        },
        "bool" => match v.as_bool() {
            Some(b) => Ok(json!(b)),
            None => bad("takes true or false"),
        },
        "choice" => match v.as_str() {
            Some(s) if p.choices.iter().any(|c| c == s) => Ok(json!(s)),
            _ => bad(&format!("takes one of: {}", p.choices.join(", "))),
        },
        _ => bad("cannot be set"),
    }
}

// -- tool -----------------------------------------------------------------------

/// The tool for the workflows switched on for this server, if any.
pub fn tool_spec(app: &tauri::AppHandle, base: &str) -> Option<ToolSpec> {
    let base = check_base(base).ok()?;
    let catalog = load_store(app).remove(&base)?;
    let on: Vec<&Workflow> = catalog
        .workflows
        .iter()
        .filter(|w| !catalog.off.contains(&w.name))
        .take(MAX_LISTED)
        .collect();
    if on.is_empty() {
        return None;
    }
    let mut lines = Vec::new();
    for w in &on {
        let mut parts: Vec<String> = w
            .params
            .iter()
            .map(|p| match p.kind.as_str() {
                "choice" => format!("{} (one of {})", p.key, p.choices.join("|")),
                "int" | "float" => match (p.min, p.max) {
                    (Some(a), Some(b)) if b - a < 1e6 => {
                        format!("{} ({} {a}-{b}, now {})", p.key, p.kind, p.default)
                    }
                    _ => format!("{} ({}, now {})", p.key, p.kind, p.default),
                },
                kind => format!("{} ({kind})", p.key),
            })
            .collect();
        parts.extend(
            w.files
                .iter()
                .map(|f| format!("file {} ({})", f.key, f.kind)),
        );
        lines.push(format!(
            "- {} [{}]: {} — {}",
            w.name,
            w.media,
            w.title,
            parts.join(", ")
        ));
    }
    Some(ToolSpec {
        name: TOOL_NAME.to_string(),
        description: format!(
            "Run one of ComfyUI's official workflows on the ComfyUI server the user \
             connected (local network). Each makes images, video, audio or 3D files and \
             returns the local paths of the results; video can take minutes. Give the \
             workflow name, the fields you want to change in \"params\" (others keep \
             the template's values; a field marked \"now\" shows its current value), \
             and every file it loads in \"files\" as a path inside the project or a \
             path an earlier result returned. Workflows:\n{}",
            lines.join("\n")
        ),
        input_schema: json!({
            "type": "object",
            "properties": {
                "workflow": { "type": "string", "enum": on.iter().map(|w| w.name.clone()).collect::<Vec<_>>() },
                "params": { "type": "object", "description": "Field name to value" },
                "files": { "type": "object", "description": "File field name to a local file path" }
            },
            "required": ["workflow"]
        }),
    })
}

#[derive(Deserialize)]
struct RunArgs {
    workflow: String,
    #[serde(default)]
    params: Map<String, Value>,
    #[serde(default)]
    files: Map<String, Value>,
}

const EXTENSIONS: &[(&str, &[&str])] = &[
    ("image", &["png", "jpg", "jpeg", "webp", "bmp", "gif"]),
    ("video", &["mp4", "webm", "mov", "mkv", "avi", "gif"]),
    (
        "audio",
        &["wav", "mp3", "flac", "ogg", "m4a", "aac", "opus"],
    ),
];

/// A file the model hands in: inside the project or Norn's generated
/// folder, a regular file of the right kind and size.
fn allowed_file(raw: &str, kind: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let given = Path::new(raw);
    let candidates: Vec<PathBuf> = if given.is_absolute() {
        vec![given.to_path_buf()]
    } else {
        roots.iter().map(|r| r.join(given)).collect()
    };
    let path = candidates
        .iter()
        .find_map(|c| c.canonicalize().ok())
        .ok_or_else(|| format!("{raw}: no such file"))?;
    let inside = roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .any(|r| path.starts_with(&r));
    if !inside {
        return Err(format!(
            "{raw}: only files in the project or earlier results can be sent"
        ));
    }
    let meta = std::fs::metadata(&path).map_err(|e| format!("{raw}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{raw}: not a file"));
    }
    if meta.len() > UPLOAD_CAP {
        return Err(format!("{raw}: larger than {} MB", UPLOAD_CAP >> 20));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let ok = EXTENSIONS
        .iter()
        .find(|(k, _)| *k == kind)
        .is_some_and(|(_, list)| list.contains(&ext.as_str()));
    if !ok {
        return Err(format!("{raw}: not a {kind} file"));
    }
    Ok(path)
}

fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches('.').to_string();
    if clean.is_empty() {
        "result".into()
    } else {
        clean
    }
}

fn multipart_body(boundary: &str, file_name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 512);
    for (name, value) in [
        ("subfolder", "norn"),
        ("type", "input"),
        ("overwrite", "true"),
    ] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

/// Seeds the editor would draw anew on every run get a fresh value.
fn fresh_seeds(prompt: &mut Map<String, Value>, oi: &Value) {
    for node in prompt.values_mut() {
        let Some(spec) = node["class_type"].as_str().and_then(|c| oi.get(c)) else {
            continue;
        };
        for (name, t, o) in spec_inputs(spec) {
            if !name.contains("seed")
                || !takes_control(&t, &o)
                || o["control_after_generate"] == json!("fixed")
            {
                continue;
            }
            if node["inputs"][&name].is_number() {
                let max = o["max"].as_f64().unwrap_or(1e15).clamp(1.0, 1e15) as u64;
                node["inputs"][&name] = json!(random_u64() % max);
            }
        }
    }
}

/// The files a finished run saved, as (filename, subfolder, type).
fn saved_files(entry: &Value) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<(String, String, String)>) {
        match v {
            Value::Object(m) => {
                if let (Some(f), Some(kind)) = (
                    m.get("filename").and_then(Value::as_str),
                    m.get("type").and_then(Value::as_str),
                ) {
                    if kind == "output" {
                        let sub = m
                            .get("subfolder")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        out.push((f.to_string(), sub.to_string(), kind.to_string()));
                    }
                    return;
                }
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(&entry["outputs"], &mut out);
    out.dedup();
    out
}

/// Takes a queued run off the server when the turn ends early: removed
/// from the queue, or stopped when it is the one running — never another.
struct Queued {
    base: String,
    id: String,
    done: bool,
}

impl Drop for Queued {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let (base, id) = (self.base.clone(), self.id.clone());
        tauri::async_runtime::spawn(async move {
            let Ok(http) = client(Duration::from_secs(10)) else {
                return;
            };
            let _ = http
                .post(format!("{base}/queue"))
                .json(&json!({ "delete": [id] }))
                .send()
                .await;
            let running = get_json(&http, &format!("{base}/queue"), HISTORY_CAP)
                .await
                .ok()
                .and_then(|q| q["queue_running"].as_array().cloned())
                .unwrap_or_default();
            let ours = running
                .iter()
                .any(|r| r.get(1).and_then(Value::as_str) == Some(id.as_str()));
            if ours {
                let _ = http
                    .post(format!("{base}/interrupt"))
                    .json(&json!({ "prompt_id": id }))
                    .send()
                    .await;
            }
        });
    }
}

pub async fn run(
    app: &tauri::AppHandle,
    base: &str,
    arguments: &str,
    workspace_root: Option<&str>,
) -> Result<String, String> {
    let base = check_base(base)?;
    let args: RunArgs = serde_json::from_str(arguments).map_err(|e| {
        format!(
            "invalid {TOOL_NAME} arguments: {e} — expected {{\"workflow\", \"params\", \"files\"}}"
        )
    })?;
    let catalog = load_store(app)
        .remove(&base)
        .ok_or("no workflows checked for this ComfyUI yet (Tools page)")?;
    let workflow = catalog
        .workflows
        .iter()
        .find(|w| w.name == args.workflow && !catalog.off.contains(&w.name))
        .ok_or_else(|| format!("no workflow \"{}\" switched on", args.workflow))?;
    for key in args.params.keys() {
        if !workflow.params.iter().any(|p| &p.key == key) {
            return Err(format!("\"{}\" has no field \"{key}\"", workflow.name));
        }
    }
    for key in args.files.keys() {
        if !workflow.files.iter().any(|f| &f.key == key) {
            return Err(format!("\"{}\" has no file \"{key}\"", workflow.name));
        }
    }
    let generated = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("config dir unavailable: {e}"))?
        .join("generated");
    std::fs::create_dir_all(&generated).map_err(|e| format!("cannot create output dir: {e}"))?;
    let mut roots = vec![generated.clone()];
    if let Some(root) = workspace_root.filter(|r| !r.trim().is_empty()) {
        roots.insert(0, PathBuf::from(root));
    }
    let mut uploads = Vec::new();
    for f in &workflow.files {
        let raw = args
            .files
            .get(&f.key)
            .and_then(Value::as_str)
            .ok_or_else(|| {
                format!(
                    "\"{}\" needs the {} file \"{}\"",
                    workflow.name, f.kind, f.key
                )
            })?;
        uploads.push((f, allowed_file(raw, &f.kind, &roots)?));
    }
    let mut values = Vec::new();
    for p in &workflow.params {
        if let Some(v) = args.params.get(&p.key) {
            values.push((p, checked_value(p, v)?));
        }
    }

    let http = client(Duration::from_secs(120))?;
    let oi = get_object_info(&http, &base).await?;
    let mut ui = get_json(
        &http,
        &format!("{base}/templates/{}.json", url_segment(&workflow.name)),
        TEMPLATE_CAP,
    )
    .await?;
    // Subgraph fields go into the node's promoted values before converting.
    for (p, v) in values.iter().filter(|(p, _)| p.promoted) {
        let defs: HashMap<String, Value> = subgraphs(&ui)
            .filter_map(|sg| Some((sg["id"].as_str()?.to_string(), sg.clone())))
            .collect();
        let node = ui["nodes"]
            .as_array_mut()
            .and_then(|n| {
                n.iter_mut().find(|n| {
                    id_of(&n["id"]).map(|i| i.to_string()).as_deref() == Some(p.node.as_str())
                })
            })
            .ok_or("the template changed since the scan")?;
        let sg = defs
            .get(node["type"].as_str().unwrap_or_default())
            .ok_or("the template changed since the scan")?;
        let i = promoted_names(sg)
            .iter()
            .position(|n| n == &p.input)
            .ok_or("the template changed since the scan")?;
        let slot = node["widgets_values"]
            .get_mut(i)
            .ok_or("the template changed since the scan")?;
        *slot = v.clone();
    }
    let mut prompt = convert(&ui, &oi)?;
    for (p, v) in values.iter().filter(|(p, _)| !p.promoted) {
        let node = prompt
            .get_mut(&p.node)
            .ok_or("the template changed since the scan")?;
        node["inputs"][&p.input] = v.clone();
    }
    for (f, path) in &uploads {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = format!(
            "{}-{}",
            random_u64() % 1_000_000_000,
            safe_file_name(&path.to_string_lossy())
        );
        let boundary = format!("norn{}", random_u64());
        let resp = http
            .post(format!("{base}/upload/image"))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(multipart_body(&boundary, &name, &bytes))
            .send()
            .await
            .map_err(|e| format!("upload failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("upload failed: HTTP {}", resp.status().as_u16()));
        }
        let answer: Value = resp
            .json()
            .await
            .map_err(|e| format!("upload failed: {e}"))?;
        let stored = answer["name"]
            .as_str()
            .ok_or("upload answer without a name")?;
        let sub = answer["subfolder"].as_str().unwrap_or_default();
        let value = if sub.is_empty() {
            stored.to_string()
        } else {
            format!("{sub}/{stored}")
        };
        let class = prompt
            .get(&f.node)
            .and_then(|n| n["class_type"].as_str())
            .ok_or("the template changed since the scan")?
            .to_string();
        let spec = oi
            .get(&class)
            .ok_or("the template changed since the scan")?;
        let field = spec_inputs(spec)
            .into_iter()
            .find(|(_, t, o)| {
                is_widget(t, o)
                    && o.as_object().is_some_and(|m| {
                        m.iter()
                            .any(|(k, v)| k.ends_with("_upload") && v == &Value::Bool(true))
                    })
            })
            .or_else(|| {
                spec_inputs(spec)
                    .into_iter()
                    .find(|(_, t, o)| is_widget(t, o))
            })
            .map(|(n, _, _)| n)
            .ok_or("the loader has no file field")?;
        prompt
            .get_mut(&f.node)
            .ok_or("the template changed since the scan")?["inputs"][&field] = json!(value);
    }
    fresh_seeds(&mut prompt, &oi);

    let queued: Value = http
        .post(format!("{base}/prompt"))
        .json(&json!({ "prompt": prompt, "client_id": format!("norn-{}", random_u64()) }))
        .send()
        .await
        .map_err(|e| format!("queueing failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("queueing failed: {e}"))?;
    if let Some(err) = queued.get("error").filter(|e| !e.is_null()) {
        let nodes = queued
            .get("node_errors")
            .map(|n| n.to_string())
            .unwrap_or_default();
        return Err(format!(
            "ComfyUI refused the workflow: {err} {}",
            nodes.chars().take(1500).collect::<String>()
        ));
    }
    let id = queued["prompt_id"]
        .as_str()
        .ok_or("queue answer without a prompt_id")?
        .to_string();
    let mut guard = Queued {
        base: base.clone(),
        id: id.clone(),
        done: false,
    };
    let deadline = tokio::time::Instant::now() + RUN_TIMEOUT;
    let entry = loop {
        tokio::time::sleep(POLL).await;
        if tokio::time::Instant::now() > deadline {
            return Err(format!(
                "{} did not finish within {} minutes",
                workflow.name,
                RUN_TIMEOUT.as_secs() / 60
            ));
        }
        let Ok(history) = get_json(&http, &format!("{base}/history/{id}"), HISTORY_CAP).await
        else {
            continue;
        };
        let Some(entry) = history.get(&id) else {
            continue;
        };
        let status = entry["status"]["status_str"].as_str().unwrap_or_default();
        if status == "error" {
            guard.done = true;
            let messages = entry["status"]["messages"].to_string();
            return Err(format!(
                "{} failed on the server: {}",
                workflow.name,
                messages.chars().take(1500).collect::<String>()
            ));
        }
        if entry["status"]["completed"] == Value::Bool(true) {
            break entry.clone();
        }
    };
    guard.done = true;

    let mut saved = Vec::new();
    for (file, sub, kind) in saved_files(&entry) {
        let mut resp = http
            .get(format!("{base}/view"))
            .query(&[("filename", &file), ("subfolder", &sub), ("type", &kind)])
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| format!("download failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("download failed: {e}"))?;
        let path = generated.join(format!(
            "{}-{}",
            random_u64() % 1_000_000_000,
            safe_file_name(&file)
        ));
        let mut written: u64 = 0;
        let mut out =
            std::fs::File::create(&path).map_err(|e| format!("cannot write result: {e}"))?;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("download failed: {e}"))?
        {
            written += chunk.len() as u64;
            if written > DOWNLOAD_CAP {
                drop(out);
                let _ = std::fs::remove_file(&path);
                return Err(format!("{file} is larger than {} GB", DOWNLOAD_CAP >> 30));
            }
            std::io::Write::write_all(&mut out, &chunk)
                .map_err(|e| format!("cannot write result: {e}"))?;
        }
        saved.push(path.display().to_string());
    }
    log::info!(
        "{TOOL_NAME}: {} saved {} file(s)",
        workflow.name,
        saved.len()
    );
    if saved.is_empty() {
        return Ok(format!("{} finished but saved no file", workflow.name));
    }
    Ok(format!(
        "{} finished; saved:\n{}",
        workflow.name,
        saved.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server description with the shapes the converter reads.
    fn oi() -> Value {
        json!({
            "Loader": { "input": { "required": { "name": [["a.safetensors", "b.safetensors"], {}] } },
                        "input_order": { "required": ["name"] }, "output": ["MODEL"], "output_node": false },
            "Sampler": { "input": { "required": {
                            "model": ["MODEL", {}],
                            "seed": ["INT", { "default": 0, "min": 0, "max": 100, "control_after_generate": true }],
                            "steps": ["INT", { "default": 20, "min": 1, "max": 50 }] },
                          "optional": { "denoise": ["FLOAT", { "default": 1.0 }] } },
                         "input_order": { "required": ["model", "seed", "steps"], "optional": ["denoise"] },
                         "output": ["LATENT"], "output_node": false },
            "Text": { "input": { "required": { "text": ["STRING", { "multiline": true }] } },
                      "input_order": { "required": ["text"] }, "output": ["STRING"], "output_node": false },
            "Save": { "input": { "required": { "x": ["LATENT", {}], "filename_prefix": ["STRING", { "default": "out" }] } },
                      "input_order": { "required": ["x", "filename_prefix"] }, "output": [], "output_node": true },
            "Preview": { "input": { "required": { "x": ["LATENT", {}] } }, "output": [], "output_node": true },
            "Paid": { "input": { "required": {} }, "output": ["LATENT"], "output_node": false, "api_node": true },
            "LoadImage": { "input": { "required": { "image": [["x.png"], { "image_upload": true }] } },
                           "input_order": { "required": ["image"] }, "output": ["IMAGE"], "output_node": false }
        })
    }

    fn node(id: i64, class: &str, inputs: Value, values: Value) -> Value {
        json!({ "id": id, "type": class, "mode": 0, "inputs": inputs, "outputs": [], "widgets_values": values })
    }

    #[test]
    fn widgets_links_seeds_and_defaults_follow_the_editor() {
        let ui = json!({
            "nodes": [
                node(1, "Loader", json!([]), json!(["b.safetensors"])),
                node(2, "Sampler", json!([{ "name": "model", "type": "MODEL", "link": 10 }]), json!([7, "randomize", 30])),
                node(3, "Save", json!([{ "name": "x", "type": "LATENT", "link": 11 }]), json!(["pre"])),
                node(4, "Preview", json!([{ "name": "x", "type": "LATENT", "link": 12 }]), json!([])),
                { "id": 5, "type": "MarkdownNote", "mode": 0, "widgets_values": ["hi"] }
            ],
            "links": [[10, 1, 0, 2, 0, "MODEL"], [11, 2, 0, 3, 0, "LATENT"], [12, 2, 0, 4, 0, "LATENT"]]
        });
        let out = convert(&ui, &oi()).unwrap();
        assert_eq!(out["1"]["inputs"], json!({ "name": "b.safetensors" }));
        // The seed's "randomize" is skipped; the optional denoise the
        // template predates takes its default.
        assert_eq!(
            out["2"]["inputs"],
            json!({ "model": ["1", 0], "seed": 7, "steps": 30, "denoise": 1.0 })
        );
        assert_eq!(
            out["3"]["inputs"],
            json!({ "x": ["2", 0], "filename_prefix": "pre" })
        );
        // Previews and notes stay out.
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn subgraphs_bypass_and_reroutes_resolve_like_the_editor() {
        let sg = json!({
            "id": "sub-1",
            "inputs": [
                { "name": "text", "type": "STRING", "linkIds": [21] },
                { "name": "steps", "type": "INT", "linkIds": [22] }
            ],
            "outputs": [{ "name": "LATENT", "type": "LATENT", "linkIds": [23] }],
            "nodes": [
                node(7, "Text", json!([{ "name": "text", "type": "STRING", "widget": { "name": "text" }, "link": 21 }]), json!(["inner"])),
                node(8, "Sampler", json!([
                    { "name": "model", "type": "MODEL", "link": 20 },
                    { "name": "steps", "type": "INT", "widget": { "name": "steps" }, "link": 22 }
                ]), json!([1, "fixed", 5]))
            ],
            "links": [
                { "id": 20, "origin_id": -10, "origin_slot": 2, "target_id": 8, "target_slot": 0, "type": "MODEL" },
                { "id": 21, "origin_id": -10, "origin_slot": 0, "target_id": 7, "target_slot": 0, "type": "STRING" },
                { "id": 22, "origin_id": -10, "origin_slot": 1, "target_id": 8, "target_slot": 1, "type": "INT" },
                { "id": 23, "origin_id": 8, "origin_slot": 0, "target_id": -20, "target_slot": 0, "type": "LATENT" }
            ]
        });
        let mut sg = sg;
        sg["inputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "name": "model", "type": "MODEL", "linkIds": [20] }));
        let ui = json!({
            "nodes": [
                node(1, "Loader", json!([]), json!(["a.safetensors"])),
                { "id": 2, "type": "Reroute", "mode": 0, "inputs": [{ "name": "", "type": "*", "link": 30 }], "outputs": [] },
                { "id": 3, "type": "sub-1", "mode": 0,
                  "inputs": [
                      { "name": "text", "type": "STRING", "widget": { "name": "text" }, "link": null },
                      { "name": "steps", "type": "INT", "widget": { "name": "steps" }, "link": null },
                      { "name": "model", "type": "MODEL", "link": 31 }
                  ],
                  "outputs": [], "widgets_values": ["outer text", 12] },
                { "id": 4, "type": "Sampler", "mode": 4,
                  "inputs": [{ "name": "model", "type": "LATENT", "link": 32 }],
                  "outputs": [{ "name": "LATENT", "type": "LATENT" }], "widgets_values": [0, "fixed", 1] },
                node(5, "Save", json!([{ "name": "x", "type": "LATENT", "link": 33 }]), json!(["p"]))
            ],
            "links": [[30, 1, 0, 2, 0, "MODEL"], [31, 2, 0, 3, 2, "MODEL"], [32, 3, 0, 4, 0, "LATENT"], [33, 4, 0, 5, 0, "LATENT"]],
            "definitions": { "subgraphs": [sg] }
        });
        let out = convert(&ui, &oi()).unwrap();
        // Promoted values come from the outer node, in subgraph input order.
        assert_eq!(out["3:7"]["inputs"]["text"], json!("outer text"));
        assert_eq!(out["3:8"]["inputs"]["steps"], json!(12));
        // Through the reroute into the subgraph.
        assert_eq!(out["3:8"]["inputs"]["model"], json!(["1", 0]));
        // The bypassed sampler passes the subgraph's output straight on.
        assert_eq!(out["5"]["inputs"]["x"], json!(["3:8", 0]));
        assert!(!out.contains_key("4"));
    }

    #[test]
    fn a_template_that_does_not_run_says_why() {
        let have = HashMap::from([(
            "checkpoints".to_string(),
            HashSet::from(["a.safetensors".to_string()]),
        )]);
        let mut needs = node(1, "Loader", json!([]), json!(["b.safetensors"]));
        needs["properties"] =
            json!({ "models": [{ "directory": "checkpoints", "name": "b.safetensors" }] });
        let ui = json!({ "nodes": [needs], "links": [] });
        let (reason, detail) = skip_reason(&ui, &oi(), &have).unwrap();
        assert_eq!(reason, "models");
        assert!(detail.contains("b.safetensors"), "{detail}");

        let unknown = json!({ "nodes": [node(1, "Mystery", json!([]), json!([]))], "links": [] });
        let (reason, detail) = skip_reason(&unknown, &oi(), &have).unwrap();
        assert_eq!(reason, "unsupported");
        assert!(detail.contains("Mystery"));
    }

    #[test]
    fn what_it_does_not_understand_is_refused() {
        let unknown = json!({ "nodes": [node(1, "Mystery", json!([]), json!([]))], "links": [] });
        assert!(convert(&unknown, &oi()).unwrap_err().contains("Mystery"));
        let paid = json!({ "nodes": [node(1, "Paid", json!([]), json!([]))], "links": [] });
        assert!(convert(&paid, &oi()).unwrap_err().contains("paid"));
        // A save without its input would fail on the server.
        let open = json!({ "nodes": [node(1, "Save", json!([{ "name": "x", "type": "LATENT", "link": null }]), json!(["p"]))], "links": [] });
        assert!(convert(&open, &oi()).unwrap_err().contains("no value"));
        // A link listed on one slot but stored for another.
        let skew = json!({
            "nodes": [
                node(1, "Loader", json!([]), json!(["a.safetensors"])),
                node(2, "Sampler", json!([{ "name": "model", "type": "MODEL", "link": 9 }]), json!([1, "fixed", 2]))
            ],
            "links": [[9, 1, 0, 2, 3, "MODEL"]]
        });
        assert!(convert(&skew, &oi()).unwrap_err().contains("disagrees"));
    }

    #[test]
    fn inputs_skip_model_files_and_seeds_and_name_files() {
        let sg = json!({
            "id": "sub-2",
            "inputs": [
                { "name": "text", "type": "STRING", "linkIds": [1] },
                { "name": "seed", "type": "INT", "linkIds": [2] },
                { "name": "name", "type": "COMBO", "linkIds": [3] },
                { "name": "steps", "type": "INT", "linkIds": [4] }
            ],
            "outputs": [],
            "nodes": [
                node(1, "Text", json!([{ "name": "text", "type": "STRING", "widget": { "name": "text" }, "link": 1 }]), json!([""])),
                node(2, "Sampler", json!([
                    { "name": "seed", "type": "INT", "widget": { "name": "seed" }, "link": 2 },
                    { "name": "steps", "type": "INT", "widget": { "name": "steps" }, "link": 4 }
                ]), json!([0, "randomize", 20])),
                node(3, "Loader", json!([{ "name": "name", "type": "COMBO", "widget": { "name": "name" }, "link": 3 }]), json!(["a.safetensors"]))
            ],
            "links": [
                { "id": 1, "origin_id": -10, "origin_slot": 0, "target_id": 1, "target_slot": 0 },
                { "id": 2, "origin_id": -10, "origin_slot": 1, "target_id": 2, "target_slot": 0 },
                { "id": 3, "origin_id": -10, "origin_slot": 2, "target_id": 3, "target_slot": 0 },
                { "id": 4, "origin_id": -10, "origin_slot": 3, "target_id": 2, "target_slot": 1 }
            ]
        });
        let ui = json!({
            "nodes": [
                { "id": 9, "type": "sub-2", "mode": 0, "inputs": [
                    { "name": "text", "label": "Prompt", "type": "STRING", "widget": { "name": "text" }, "link": null }
                  ], "outputs": [], "widgets_values": ["a cat", 5, "a.safetensors", 25] },
                { "id": 4, "type": "LoadImage", "title": "Start image", "mode": 0, "inputs": [], "outputs": [], "widgets_values": ["x.png", "image"] }
            ],
            "links": [],
            "definitions": { "subgraphs": [sg] }
        });
        let (params, files) = inputs_of(&ui, &oi());
        let keys: Vec<&str> = params.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["prompt", "steps"]);
        assert_eq!(params[1].min, Some(1.0));
        assert_eq!(params[1].max, Some(50.0));
        assert_eq!(files[0].key, "start_image");
        assert_eq!(files[0].node, "4");
    }

    #[test]
    fn values_are_checked_against_the_field() {
        let p = |kind: &str| Param {
            key: "f".into(),
            label: "f".into(),
            kind: kind.into(),
            default: Value::Null,
            min: Some(1.0),
            max: Some(10.0),
            choices: vec!["a".into(), "b".into()],
            node: "1".into(),
            input: "f".into(),
            promoted: false,
        };
        assert_eq!(checked_value(&p("int"), &json!(5)).unwrap(), json!(5));
        assert!(checked_value(&p("int"), &json!(11)).is_err());
        assert!(checked_value(&p("int"), &json!(2.5)).is_err());
        assert!(checked_value(&p("float"), &json!(0.5)).is_err());
        assert_eq!(
            checked_value(&p("choice"), &json!("b")).unwrap(),
            json!("b")
        );
        assert!(checked_value(&p("choice"), &json!("c")).is_err());
        assert!(checked_value(&p("text"), &json!(3)).is_err());
        assert!(checked_value(&p("text"), &json!("x".repeat(TEXT_CAP + 1))).is_err());
        assert!(checked_value(&p("bool"), &json!(true)).is_ok());
    }

    #[test]
    fn only_files_of_the_project_or_results_go_out() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(project.join("a.png"), b"x").unwrap();
        std::fs::write(project.join("notes.txt"), b"x").unwrap();
        std::fs::write(elsewhere.join("b.png"), b"x").unwrap();
        let roots = vec![project.clone()];
        assert!(allowed_file("a.png", "image", &roots).is_ok());
        assert!(allowed_file("a.png", "video", &roots).is_err());
        assert!(allowed_file("notes.txt", "image", &roots).is_err());
        assert!(allowed_file("../elsewhere/b.png", "image", &roots).is_err());
        let outside = elsewhere.join("b.png");
        assert!(allowed_file(outside.to_str().unwrap(), "image", &roots).is_err());
        assert!(allowed_file("missing.png", "image", &roots).is_err());
    }

    #[test]
    fn node_descriptions_keep_the_order_of_dynamic_fields() {
        let oi = parse_object_info(br#"{"N": {"input": {"required": {"mode": ["COMFY_DYNAMICCOMBO_V3",
            {"options": [{"key": "on", "inputs": {"required": {"zeta": ["FLOAT", {}], "alpha": ["INT", {}]}}}]}]}},
            "input_order": {"required": ["mode"]}}}"#).unwrap();
        let opts = &oi["N"]["input"]["required"]["mode"][1];
        let names: Vec<String> = dynamic_inputs(opts, &json!("on"))
            .into_iter()
            .map(|(n, _, _)| n)
            .collect();
        assert_eq!(names, ["zeta", "alpha"]);
        // The server's own order stays.
        assert_eq!(oi["N"]["input_order"], json!({ "required": ["mode"] }));
    }

    #[test]
    fn models_versions_names_and_results() {
        let ui = json!({ "nodes": [{ "id": 1, "type": "Loader", "properties": { "models": [
            { "name": "a.safetensors", "directory": "diffusion_models", "url": "https://x" }] } }] });
        let need = required_models(&ui);
        let mut have: HashMap<String, HashSet<String>> = HashMap::new();
        assert_eq!(
            missing_models(&need, &have),
            ["diffusion_models/a.safetensors"]
        );
        // A file of that name in a subfolder is a different loader value.
        have.insert(
            "diffusion_models".into(),
            ["sub/a.safetensors".to_string()].into(),
        );
        assert_eq!(missing_models(&need, &have).len(), 1);
        have.insert(
            "diffusion_models".into(),
            ["a.safetensors".to_string()].into(),
        );
        assert!(missing_models(&need, &have).is_empty());

        assert!(version_at_least("0.49.0", "0.11.0"));
        assert!(!version_at_least("0.9.0", "0.11.0"));
        assert!(version_at_least("dev", "0.11.0"));

        assert!(safe_segment("video_wan2_2_14B_i2v"));
        assert!(!safe_segment("../x"));
        assert!(!safe_segment("a/b"));
        assert_eq!(safe_file_name("../../evil.mp4"), "evil.mp4");
        assert_eq!(safe_file_name("..\\x\\.."), "result");

        let entry = json!({ "outputs": {
            "9": { "images": [{ "filename": "a.png", "subfolder": "", "type": "output" },
                              { "filename": "t.png", "subfolder": "", "type": "temp" }] },
            "12": { "video": [{ "filename": "v.mp4", "subfolder": "video", "type": "output" }] }
        }});
        let mut files = saved_files(&entry);
        files.sort();
        assert_eq!(
            files,
            [
                ("a.png".to_string(), String::new(), "output".to_string()),
                (
                    "v.mp4".to_string(),
                    "video".to_string(),
                    "output".to_string()
                )
            ]
        );
    }

    /// A live scan (`NORN_COMFY_BASE=http://host:port`): reads only.
    #[test]
    #[ignore]
    fn live_scan_lists_what_runs() {
        let base = std::env::var("NORN_COMFY_BASE").expect("NORN_COMFY_BASE");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let catalog = rt.block_on(scan(&base)).unwrap();
        eprintln!(
            "checked {}, runnable {}",
            catalog.checked,
            catalog.workflows.len()
        );
        for w in &catalog.workflows {
            let params: Vec<String> = w
                .params
                .iter()
                .map(|p| format!("{}:{}", p.key, p.kind))
                .collect();
            let files: Vec<String> = w
                .files
                .iter()
                .map(|f| format!("{}:{}", f.key, f.kind))
                .collect();
            eprintln!("{} [{}] {:?} {:?}", w.name, w.media, params, files);
        }
        assert!(catalog.checked > 0);
    }

    /// The editor's own conversion of every open-source template, saved as
    /// `<name>.ui.json` / `<name>.api.json` pairs plus `object_info.json`
    /// one level up (`NORN_COMFY_ORACLE=<dir>`). Not in CI: the pairs come
    /// from a live ComfyUI.
    #[test]
    #[ignore]
    fn matches_the_editor_on_real_templates() {
        let dir = PathBuf::from(std::env::var("NORN_COMFY_ORACLE").expect("NORN_COMFY_ORACLE"));
        let oi =
            parse_object_info(&std::fs::read(dir.join("../object_info.json")).unwrap()).unwrap();
        let (mut same, mut refused, mut differ) = (0, 0, Vec::new());
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let Some(stem) = name.strip_suffix(".ui.json") else {
                continue;
            };
            let ui: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let editor: Value = serde_json::from_str(
                &std::fs::read_to_string(dir.join(format!("{stem}.api.json"))).unwrap(),
            )
            .unwrap();
            let Ok(ours) = convert(&ui, &oi) else {
                refused += 1;
                continue;
            };
            let mut ok = true;
            for (id, node) in editor.as_object().unwrap() {
                let class = node["class_type"].as_str().unwrap();
                if oi.get(class).is_some_and(display_only) {
                    continue;
                }
                let Some(mine) = ours.get(id) else {
                    eprintln!("{stem}: missing {id} {class}");
                    ok = false;
                    break;
                };
                let names: HashSet<String> = oi
                    .get(class)
                    .map(spec_inputs)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(n, _, _)| n)
                    .collect();
                for (k, v) in node["inputs"].as_object().unwrap() {
                    let base = k.split('.').next().unwrap();
                    if !names.contains(base) && mine["inputs"].get(k).is_none() {
                        continue;
                    }
                    let m = &mine["inputs"][k];
                    let close = m
                        .as_f64()
                        .zip(v.as_f64())
                        .is_some_and(|(a, b)| (a - b).abs() < 1e-9);
                    if m != v && !close {
                        if ok {
                            eprintln!("{stem}: {id} {class}.{k}: {m} != {v}");
                        }
                        ok = false;
                    }
                }
            }
            if ours.len()
                != editor
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(_, n)| {
                        !oi.get(n["class_type"].as_str().unwrap())
                            .is_some_and(display_only)
                    })
                    .count()
            {
                ok = false;
            }
            if ok {
                same += 1;
            } else {
                differ.push(stem.to_string());
            }
        }
        eprintln!(
            "same {same}, refused {refused}, differ {}: {differ:?}",
            differ.len()
        );
        assert!(differ.len() <= 4, "{differ:?}");
        assert!(same >= 205);
    }
}
