//! Search services behind the `web_search` tool (user ask 2026-12-19).
//!
//! The user picks which services may be asked and in which order; a search
//! runs down that list and takes the first service that returns results, so
//! a blocked or exhausted one (DuckDuckGo's challenge page, a used-up free
//! quota) falls through to the next instead of failing the call. A service
//! that is switched off is never asked.
//!
//! Every service is reached through its documented API (endpoints and field
//! names as their docs state them, checked 2026-12-19); DuckDuckGo keeps the
//! keyless HTML endpoint from `web.rs`. Keys live in the keyring/vault under
//! `search:<id>` and are read inside Rust only. The SearXNG address is the
//! user's own entry, so it may be on the local network (fetched pages stay
//! behind the outbound guard).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};

use super::keys;
use super::web::{self, SearchResult};

/// Every service, in the order a fresh install offers them.
pub const SERVICES: [&str; 7] = [
    "brave",
    "tavily",
    "exa",
    "searxng",
    "duckduckgo",
    "marginalia",
    "wikipedia",
];
/// Switched on in a fresh install: the ones that need no key or address.
/// Marginalia's shared public key answered "QPM Limit Exceeded" at once on
/// 2026-12-19, so it waits for the user (and ideally an own free key).
const ON_BY_DEFAULT: [&str; 2] = ["duckduckgo", "wikipedia"];
/// The services asked with an API key.
const SENDS_KEY: [&str; 4] = ["brave", "tavily", "exa", "marginalia"];
const FILE: &str = "search-services.json";
const RESULTS: usize = 8;
const SNIPPET_CHARS: usize = 400;
const TIMEOUT: Duration = Duration::from_secs(20);
const BODY_CAP: usize = 2 * 1024 * 1024;
/// How long a service that is out of quota or does not answer is passed
/// over: asking it again on every search costs its full timeout each time.
const PAUSE: Duration = Duration::from_secs(300);
/// The services passed over for now, and since when.
static PAUSED: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Wikimedia refuses generic agents and asks for a way to reach the client.
const USER_AGENT: &str = concat!(
    "NornStudio/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/Test0rMaik/NornStudio)"
);

/// The user's choice, as the settings page edits it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchConfig {
    /// All services, most wanted first.
    pub order: Vec<String>,
    /// The services that may be asked.
    pub on: Vec<String>,
    /// Base address of the user's SearXNG, e.g. http://searxng.local:8080.
    #[serde(default)]
    pub searxng_url: String,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            order: SERVICES.iter().map(|s| s.to_string()).collect(),
            on: ON_BY_DEFAULT.iter().map(|s| s.to_string()).collect(),
            searxng_url: String::new(),
        }
    }
}

impl SearchConfig {
    /// Unknown ids dropped, duplicates dropped, missing services appended,
    /// so a stored file from an older build still lists every service.
    fn normalised(mut self) -> Self {
        let mut order: Vec<String> = Vec::new();
        for id in &self.order {
            if SERVICES.contains(&id.as_str()) && !order.contains(id) {
                order.push(id.clone());
            }
        }
        for id in SERVICES {
            if !order.iter().any(|o| o == id) {
                order.push(id.to_string());
            }
        }
        self.order = order;
        let on = std::mem::take(&mut self.on);
        for id in on {
            if SERVICES.contains(&id.as_str()) && !self.on.contains(&id) {
                self.on.push(id);
            }
        }
        self.searxng_url = self.searxng_url.trim().trim_end_matches('/').to_string();
        self
    }

    /// The services to ask, in order.
    fn chain(&self) -> Vec<&str> {
        self.order
            .iter()
            .filter(|id| self.on.contains(id))
            .map(String::as_str)
            .collect()
    }
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join(FILE))
}

fn load(app: &AppHandle) -> SearchConfig {
    config_path(app)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<SearchConfig>(&s).ok())
        .unwrap_or_default()
        .normalised()
}

#[tauri::command]
pub fn search_config_get(app: AppHandle) -> SearchConfig {
    load(&app)
}

#[tauri::command]
pub fn search_config_set(app: AppHandle, config: SearchConfig) -> Result<SearchConfig, String> {
    let config = config.normalised();
    if !config.searxng_url.is_empty() {
        base_url(&config.searxng_url)?;
    }
    let path = config_path(&app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create config dir: {e}"))?;
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    super::mcp::write_config(&path, &text)
        .map_err(|e| format!("cannot save search services: {e}"))?;
    Ok(config)
}

/// One test query against one service, switched on or not; the number of
/// results, or why it failed.
#[tauri::command]
pub async fn search_service_test(app: AppHandle, id: String) -> Result<usize, String> {
    if !SERVICES.contains(&id.as_str()) {
        return Err(format!("unknown search service: {id}"));
    }
    let config = load(&app);
    let hits = ask(&app, &config, &id, "Rust programming language").await?;
    if hits.is_empty() {
        return Err("no results".to_string());
    }
    // It answers again: searches use it at once.
    if let Ok(mut paused) = PAUSED.lock() {
        paused.remove(&id);
    }
    Ok(hits.len())
}

/// The `web_search` tool: down the user's list until a service answers.
pub async fn search(app: &AppHandle, arguments: &str) -> Result<String, String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    let query = web::query_arg(&args)?;
    let config = load(app);
    let chain = config.chain();
    if chain.is_empty() {
        return Err(
            "no search service is switched on (Settings → Tools & Permissions); \
             use web_fetch with a direct URL"
                .to_string(),
        );
    }
    let mut skipped: Vec<String> = Vec::new();
    // Never all of them: when every service is paused, the search asks them
    // anyway rather than fail without having tried.
    let all_paused = chain.iter().all(|id| paused(id));
    for id in chain {
        if !all_paused && paused(id) {
            skipped.push(format!("{}: paused after an error", label(id)));
            continue;
        }
        match ask(app, &config, id, query).await {
            Ok(hits) if !hits.is_empty() => {
                log::debug!("web_search answered by {id}");
                return Ok(answer(id, &skipped, &hits));
            }
            Ok(_) => skipped.push(format!("{}: no results", label(id))),
            Err(e) => {
                log::debug!("web_search: {id} failed: {e}");
                if worth_a_pause(&e)
                    && let Ok(mut map) = PAUSED.lock()
                {
                    map.insert(id.to_string(), Instant::now());
                }
                skipped.push(format!("{}: {e}", label(id)));
            }
        }
    }
    Err(format!(
        "no search service returned results ({}); retry with other words, or use \
         web_fetch with a direct URL",
        skipped.join("; ")
    ))
}

fn paused(id: &str) -> bool {
    PAUSED
        .lock()
        .is_ok_and(|map| map.get(id).is_some_and(|at| at.elapsed() < PAUSE))
}

/// Errors that will be the same on the next search: no quota (402, 429), a
/// service that is down (5xx) or does not answer in time.
fn worth_a_pause(error: &str) -> bool {
    [
        "answered 402",
        "answered 429",
        "answered 5",
        "request failed",
    ]
    .iter()
    .any(|sign| error.starts_with(sign))
}

fn answer(id: &str, skipped: &[String], hits: &[SearchResult]) -> String {
    let mut head = format!("Results from {}", label(id));
    if !skipped.is_empty() {
        head.push_str(&format!(" (tried first: {})", skipped.join("; ")));
    }
    format!("{head}\n\n{}", web::format_results(hits))
}

fn label(id: &str) -> &'static str {
    match id {
        "brave" => "Brave",
        "tavily" => "Tavily",
        "exa" => "Exa",
        "searxng" => "SearXNG",
        "duckduckgo" => "DuckDuckGo",
        "marginalia" => "Marginalia",
        "wikipedia" => "Wikipedia",
        _ => "unknown",
    }
}

async fn key(app: &AppHandle, id: &str) -> Result<Option<String>, String> {
    Ok(keys::read_secret(app, &format!("search:{id}"))
        .await?
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty()))
}

async fn ask(
    app: &AppHandle,
    config: &SearchConfig,
    id: &str,
    query: &str,
) -> Result<Vec<SearchResult>, String> {
    if id == "duckduckgo" {
        return web::duckduckgo(query).await;
    }
    let mut client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .user_agent(USER_AGENT);
    if SENDS_KEY.contains(&id) {
        // The key travels in a header of the service's own; a redirect
        // would carry it along to wherever it points.
        client = client.redirect(reqwest::redirect::Policy::none());
    }
    let client = client.build().map_err(|e| format!("http client: {e}"))?;
    let need_key = || async {
        key(app, id)
            .await?
            .ok_or_else(|| "no API key saved".to_string())
    };
    let n = RESULTS.to_string();
    let request = match id {
        "brave" => client
            .get("https://api.search.brave.com/res/v1/web/search")
            .header("X-Subscription-Token", need_key().await?)
            .query(&[("q", query), ("count", n.as_str())]),
        "tavily" => client
            .post("https://api.tavily.com/search")
            .bearer_auth(need_key().await?)
            .json(&serde_json::json!({ "query": query, "max_results": RESULTS })),
        "exa" => client
            .post("https://api.exa.ai/search")
            .header("x-api-key", need_key().await?)
            .json(&serde_json::json!({ "query": query, "numResults": RESULTS })),
        "searxng" => {
            if config.searxng_url.is_empty() {
                return Err("no address set".to_string());
            }
            let base = base_url(&config.searxng_url)?;
            client
                .get(format!("{base}/search"))
                .query(&[("q", query), ("format", "json")])
        }
        "marginalia" => {
            // The public key is shared and often rate-limited; an own key
            // (free on request) is used when one is saved.
            let k = key(app, id).await?.unwrap_or_else(|| "public".to_string());
            client
                .get("https://api2.marginalia-search.com/search")
                .header("API-Key", k)
                .query(&[("query", query), ("count", n.as_str())])
        }
        "wikipedia" => client.get("https://en.wikipedia.org/w/api.php").query(&[
            ("action", "query"),
            ("list", "search"),
            ("srsearch", query),
            ("srlimit", n.as_str()),
            ("format", "json"),
        ]),
        other => return Err(format!("unknown search service: {other}")),
    };
    let resp = request
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    if id == "searxng" && status == reqwest::StatusCode::FORBIDDEN {
        // What SearXNG answers while its JSON output is not switched on.
        return Err(format!(
            "answered {status}: its settings.yml probably lacks \"json\" under search.formats"
        ));
    }
    if !status.is_success() {
        return Err(format!("answered {status}"));
    }
    let body = web::read_capped_stream(resp, BODY_CAP, "search response").await?;
    let json: Value =
        serde_json::from_slice(&body).map_err(|_| "answer was not JSON".to_string())?;
    Ok(parse(id, &json))
}

/// http(s) base address without a trailing slash.
fn base_url(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| "not a valid address".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("address must start with http:// or https://".to_string());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// The result list of one service's answer, as title / URL / snippet.
fn parse(id: &str, json: &Value) -> Vec<SearchResult> {
    let (list, snippet_keys): (Option<&Value>, &[&str]) = match id {
        "brave" => (json.pointer("/web/results"), &["description"]),
        "tavily" => (json.get("results"), &["content"]),
        "exa" => (json.get("results"), &["text", "highlights"]),
        "searxng" => (json.get("results"), &["content"]),
        "marginalia" => (json.get("results"), &["description"]),
        "wikipedia" => (json.pointer("/query/search"), &["snippet"]),
        _ => (None, &[]),
    };
    let Some(items) = list.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<SearchResult> = Vec::new();
    for item in items {
        let title = text_of(item.get("title"));
        let url = if id == "wikipedia" {
            wikipedia_url(&title)
        } else {
            text_of(item.get("url"))
        };
        if url.is_empty() || out.iter().any(|r| r.url == url) {
            continue;
        }
        let snippet = snippet_keys
            .iter()
            .map(|k| text_of(item.get(*k)))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        out.push(SearchResult {
            title,
            url,
            snippet: clean(&snippet),
        });
        if out.len() >= RESULTS {
            break;
        }
    }
    out
}

/// A string, or the first string of an array (Exa's highlights).
fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .find_map(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        _ => String::new(),
    }
}

/// Tags dropped (Wikipedia marks matches with spans), whitespace folded,
/// capped so one long answer cannot flood the model's context.
fn clean(s: &str) -> String {
    let mut plain = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('<') {
        plain.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        // A tag starts with a letter, "/" or "!" and has an end; any other
        // "<" is text ("a < b") and must not swallow what follows.
        let is_tag = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        match after.find('>') {
            Some(end) if is_tag => rest = &after[end + 1..],
            _ => {
                plain.push('<');
                rest = after;
            }
        }
    }
    plain.push_str(rest);
    let plain = unescape(&plain);
    let folded = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() > SNIPPET_CHARS {
        let cut: String = folded.chars().take(SNIPPET_CHARS).collect();
        format!("{cut}…")
    } else {
        folded
    }
}

/// The HTML entities search services send in snippets, as their characters;
/// an unknown one stays as written.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest[1..]
            .char_indices()
            .take(10)
            .find(|(_, c)| *c == ';')
            .and_then(|(end, _)| {
                let name = &rest[1..=end];
                let c = match name {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    "nbsp" => ' ',
                    _ => {
                        let code = name.strip_prefix('#')?;
                        let n = match code.strip_prefix(['x', 'X']) {
                            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                            None => code.parse().ok()?,
                        };
                        char::from_u32(n).filter(|c| !c.is_control())?
                    }
                };
                Some((c, end + 2))
            });
        match known {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn wikipedia_url(title: &str) -> String {
    if title.is_empty() {
        return String::new();
    }
    let mut url = url::Url::parse("https://en.wikipedia.org/wiki/").expect("static URL");
    url.path_segments_mut()
        .expect("http URL has segments")
        .pop_if_empty()
        .push(&title.replace(' ', "_"));
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_config_is_normalised() {
        let c = SearchConfig {
            order: vec![
                "wikipedia".into(),
                "nope".into(),
                "brave".into(),
                "brave".into(),
            ],
            on: vec!["brave".into(), "nope".into()],
            searxng_url: " http://10.0.0.5:8080/ ".into(),
        }
        .normalised();
        assert_eq!(c.order.len(), SERVICES.len());
        assert_eq!(
            &c.order[..2],
            &["wikipedia".to_string(), "brave".to_string()]
        );
        assert_eq!(c.on, vec!["brave".to_string()]);
        assert_eq!(c.searxng_url, "http://10.0.0.5:8080");
    }

    #[test]
    fn the_chain_keeps_the_order_and_skips_what_is_off() {
        let c = SearchConfig {
            order: vec!["wikipedia".into(), "brave".into(), "duckduckgo".into()],
            on: vec!["duckduckgo".into(), "wikipedia".into()],
            searxng_url: String::new(),
        }
        .normalised();
        assert_eq!(c.chain(), vec!["wikipedia", "duckduckgo"]);
        assert_eq!(
            SearchConfig::default().chain(),
            vec!["duckduckgo", "wikipedia"]
        );
    }

    #[test]
    fn each_service_answer_parses_to_results() {
        let brave = serde_json::json!({"web": {"results": [
            {"title": "A", "url": "https://a.example/", "description": "about <strong>a</strong>"}
        ]}});
        let r = parse("brave", &brave);
        assert_eq!(
            (r[0].url.as_str(), r[0].snippet.as_str()),
            ("https://a.example/", "about a")
        );

        let tavily = serde_json::json!({"results": [
            {"title": "T", "url": "https://t.example/", "content": "text"},
            {"title": "T2", "url": "https://t.example/", "content": "dup"}
        ]});
        assert_eq!(parse("tavily", &tavily).len(), 1);

        let exa = serde_json::json!({"results": [
            {"title": "E", "url": "https://e.example/", "highlights": ["first", "second"]}
        ]});
        assert_eq!(parse("exa", &exa)[0].snippet, "first");

        let wiki = serde_json::json!({"query": {"search": [
            {"title": "Rust (programming language)", "pageid": 1, "snippet": "a <span class=\"searchmatch\">language</span>"}
        ]}});
        let w = parse("wikipedia", &wiki);
        assert_eq!(
            w[0].url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(w[0].snippet, "a language");

        let marginalia = serde_json::json!({"results": [
            {"title": "M", "url": "https://m.example/", "description": "d"}
        ]});
        assert_eq!(parse("marginalia", &marginalia)[0].title, "M");
        assert!(parse("searxng", &serde_json::json!({"unexpected": true})).is_empty());
    }

    #[test]
    fn a_long_snippet_is_capped() {
        let long = "x ".repeat(SNIPPET_CHARS);
        assert_eq!(clean(&long).chars().count(), SNIPPET_CHARS + 1);
    }

    #[test]
    fn snippets_keep_their_text() {
        assert_eq!(clean("if a < b then c"), "if a < b then c");
        assert_eq!(clean("x <b>bold</b> y < z"), "x bold y < z");
        assert_eq!(
            clean("&lt;div&gt; &amp; &#39;q&#x27; &quot;r&quot;&nbsp;s &unknown; R&D"),
            "<div> & 'q' \"r\" s &unknown; R&D"
        );
        assert_eq!(clean("caf&#233; &#0; &"), "café &#0; &");
    }

    #[test]
    fn only_lasting_errors_pause_a_service() {
        assert!(worth_a_pause("answered 429 Too Many Requests"));
        assert!(worth_a_pause("answered 402 Payment Required"));
        assert!(worth_a_pause("answered 503 Service Unavailable"));
        assert!(worth_a_pause("request failed: operation timed out"));
        assert!(!worth_a_pause("no API key saved"));
        assert!(!worth_a_pause("answered 400 Bad Request"));
        assert!(!paused("pause-test"));
        PAUSED
            .lock()
            .unwrap()
            .insert("pause-test".into(), Instant::now());
        assert!(paused("pause-test"));
        PAUSED.lock().unwrap().remove("pause-test");
    }

    #[test]
    fn the_searxng_address_must_be_http() {
        assert_eq!(
            base_url("http://10.0.0.5:8080/").unwrap(),
            "http://10.0.0.5:8080"
        );
        assert!(base_url("ftp://x").is_err());
        assert!(base_url("nonsense").is_err());
    }
}
