//! MCP: tools of outside servers (Model Context Protocol), over stdio or
//! HTTP. The list of servers lives in mcp.json in the config folder; their
//! variables and headers (tokens, mostly) only in the key store, under
//! `mcp:<server>`. Every call asks the user first (runner.rs), "always"
//! holds for one tool in one conversation.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures_util::TryStreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

use crate::providers::ToolSpec;

const PROTOCOL: &str = "2025-06-18";
const START_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(300);
/// What one tool result may bring into the conversation.
const MAX_RESULT: usize = 64 * 1024;
/// What one HTTP answer may occupy in memory: a tool result may carry 64 KB,
/// but a hostile or buggy server must not stream without bound.
const MAX_BODY: usize = 1024 * 1024;
/// A provider's limit for tool names.
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ServerConfig {
    pub name: String,
    pub enabled: bool,
    /// "stdio" or "http".
    pub kind: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub servers: Vec<ServerConfig>,
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?
        .join("mcp.json"))
}

pub fn load(app: &AppHandle) -> Config {
    config_path(app)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Letters, digits, - and _ only: names become parts of tool names.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The address rules for a streamable-HTTP server: http(s), no embedded
/// credentials, and no link-local target — the cloud-metadata endpoint must
/// never receive this server's headers, directly or through a redirect.
/// Local addresses stay allowed: a local MCP server is the common case.
fn validate_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("invalid address: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("the address must start with http:// or https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the address must not carry credentials — use a header".into());
    }
    if let Some(host) = url.host_str()
        && let Ok(ip) = host.parse::<std::net::IpAddr>()
    {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => v6.is_unicast_link_local(),
        };
        if blocked {
            return Err("the address must not point at a link-local network".into());
        }
    }
    Ok(url)
}

/// A header name must be a valid HTTP token and the value printable ASCII:
/// reqwest silently drops what it cannot send, so an unvalidated pair turns a
/// pasted CRLF block into a missing header or — worse — an injected one.
fn valid_header(name: &str, value: &str) -> bool {
    const TOKEN: &[u8] =
        b"!#$%&'*+-.^_`|~0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| TOKEN.contains(&b))
        && !value.is_empty()
        && value.len() <= 8192
        && value.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

#[tauri::command]
pub fn mcp_config(app: AppHandle) -> Config {
    load(&app)
}

#[tauri::command]
pub async fn mcp_config_save(app: AppHandle, config: Config) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for s in &config.servers {
        if !valid_name(&s.name) {
            return Err(format!("invalid server name: {}", s.name));
        }
        if !seen.insert(s.name.to_lowercase()) {
            return Err(format!("the name {} is used twice", s.name));
        }
    }
    let path = config_path(&app)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("mcp.json not saved: {e}"))?;
    // Changed or removed servers start anew on next use; their stale start-up
    // errors go with them. Errors of UNCHANGED servers stay visible — saving
    // elsewhere must not hide why another server is down.
    let keep: Vec<ServerConfig> = config.servers.into_iter().filter(|s| s.enabled).collect();
    let stale: Vec<String> = {
        let mut map = SERVERS.lock().map_err(|_| "state lock poisoned")?;
        let names: Vec<String> = map
            .iter()
            .filter(
                |(_, s)| match keep.iter().find(|k| k.name == s.config.name) {
                    Some(k) => *k != s.config,
                    None => true,
                },
            )
            .map(|(n, _)| n.clone())
            .collect();
        let gone: Vec<Arc<Server>> = names.iter().filter_map(|n| map.remove(n)).collect();
        for s in gone {
            s.end();
        }
        names
    };
    if let Ok(mut errors) = ERRORS.lock() {
        for name in &stale {
            errors.remove(name);
        }
    }
    Ok(())
}

/// Moves a server's stored variables/headers to the new key when the user
/// renames the server in the settings — the frontend cannot read a secret to
/// re-save it under the new name. A missing old key is not an error.
#[tauri::command]
pub async fn mcp_rename_secrets(app: AppHandle, from: String, to: String) -> Result<(), String> {
    let Some(text) = crate::commands::keys::read_secret(&app, &from).await? else {
        return Ok(());
    };
    crate::commands::keys::key_save(app.clone(), to.clone(), text).await?;
    crate::commands::keys::key_delete(app, from).await
}

/// The variables (stdio) or headers (http) of a server, from the key store.
async fn secrets(app: &AppHandle, name: &str) -> Result<Vec<(String, String)>, String> {
    let Some(text) = crate::commands::keys::read_secret(app, &format!("mcp:{name}")).await? else {
        return Ok(Vec::new());
    };
    let map: HashMap<String, String> = serde_json::from_str(&text).unwrap_or_default();
    let mut list: Vec<(String, String)> = map.into_iter().collect();
    list.sort();
    Ok(list)
}

// ---------------------------------------------------------------- the link

struct RemoteTool {
    /// The name the model sees.
    shown: String,
    name: String,
    description: String,
    schema: Value,
}

/// The last lines a server wrote to stderr, redacted: why it did not start.
type Said = Arc<Mutex<VecDeque<String>>>;
const SAID_LINES: usize = 12;
const SAID_LINE_CHARS: usize = 300;

fn keep_said(said: &Said, line: &str) {
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    if let Ok(mut lines) = said.lock() {
        if lines.len() == SAID_LINES {
            lines.pop_front();
        }
        lines.push_back(line.chars().take(SAID_LINE_CHARS).collect());
    }
}

/// The start error with what the server itself said, when it said anything.
fn with_said(error: String, said: &[String]) -> String {
    if said.is_empty() {
        error
    } else {
        format!("{error}\n{}", said.join("\n"))
    }
}

enum Link {
    Stdio {
        child: Mutex<Option<Box<tokio::process::Child>>>,
        said: Said,
        stdin: Arc<tokio::sync::Mutex<tokio::process::ChildStdin>>,
        pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
        #[cfg(windows)]
        job: isize,
    },
    Http {
        client: reqwest::Client,
        url: String,
        headers: Vec<(String, String)>,
        session: Mutex<Option<String>>,
    },
}

// SAFETY: the job handle is only closed once, in end().
#[cfg(windows)]
unsafe impl Send for Link {}
#[cfg(windows)]
unsafe impl Sync for Link {}

struct Server {
    config: ServerConfig,
    link: Link,
    next_id: AtomicU64,
    tools: Mutex<Vec<RemoteTool>>,
}

static SERVERS: LazyLock<Mutex<HashMap<String, Arc<Server>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Why a server did not start, for the settings.
static ERRORS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static STARTING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// A command as Windows starts it: npx means npx.cmd, which runs in cmd.
#[cfg(windows)]
fn resolve(command: &str) -> (PathBuf, bool) {
    let path = PathBuf::from(command);
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(str::to_lowercase)
        .collect();
    let script = |p: &std::path::Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_lowercase().as_str(), "cmd" | "bat"))
    };
    let candidates = |base: PathBuf| -> Vec<PathBuf> {
        if base.extension().is_some() {
            vec![base]
        } else {
            exts.iter()
                .map(|e| PathBuf::from(format!("{}{e}", base.display())))
                .collect()
        }
    };
    let dirs: Vec<PathBuf> = if path.components().count() > 1 {
        vec![PathBuf::new()]
    } else {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default()
    };
    for dir in dirs {
        for c in candidates(dir.join(&path)) {
            if c.is_file() {
                let s = script(&c);
                return (c, s);
            }
        }
    }
    (path, false)
}

impl Server {
    async fn start(config: ServerConfig, secrets: Vec<(String, String)>) -> Result<Self, String> {
        let link = match config.kind.as_str() {
            "http" => {
                let url = validate_url(&config.url)?;
                for (k, v) in &secrets {
                    if !valid_header(k, v) {
                        return Err(format!("the header \"{k}\" is not a valid name/value pair"));
                    }
                }
                Link::Http {
                    client: reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(15))
                        // A redirect must not leave the address rules: the
                        // approved server could 302 to a metadata endpoint
                        // and hand over its headers. reqwest strips sensitive
                        // headers on cross-origin hops by itself.
                        .redirect(reqwest::redirect::Policy::custom(
                            |attempt| match validate_url(attempt.url().as_ref()) {
                                Ok(_) => attempt.follow(),
                                Err(e) => attempt.error(e),
                            },
                        ))
                        .build()
                        .map_err(|e| e.to_string())?,
                    url: url.to_string(),
                    headers: secrets,
                    session: Mutex::new(None),
                }
            }
            _ => Self::spawn(&config, secrets)?,
        };
        let server = Self {
            config,
            link,
            next_id: AtomicU64::new(1),
            tools: Mutex::new(Vec::new()),
        };
        let ready = async {
            server
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": PROTOCOL,
                        "capabilities": {},
                        "clientInfo": { "name": "Norn Studio", "version": env!("CARGO_PKG_VERSION") }
                    }),
                )
                .await?;
            server.notify("notifications/initialized").await?;
            server.list_tools().await
        };
        let error = match tokio::time::timeout(START_TIMEOUT, ready).await {
            Ok(Ok(())) => return Ok(server),
            Ok(Err(e)) => e,
            Err(_) => "the server did not answer in time".to_string(),
        };
        // A server that just died may still have its last words in the pipe.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let said: Vec<String> = match &server.link {
            Link::Stdio { said, .. } => said
                .lock()
                .map(|lines| lines.iter().cloned().collect())
                .unwrap_or_default(),
            Link::Http { .. } => Vec::new(),
        };
        server.end();
        Err(with_said(error, &said))
    }

    fn spawn(config: &ServerConfig, env: Vec<(String, String)>) -> Result<Link, String> {
        if config.command.trim().is_empty() {
            return Err("no command given".into());
        }
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt as _;
            let (exe, script) = resolve(config.command.trim());
            let mut c = if script {
                let mut c = tokio::process::Command::new("cmd");
                c.arg("/d").arg("/c").arg(&exe);
                c
            } else {
                tokio::process::Command::new(&exe)
            };
            c.as_std_mut()
                .creation_flags(crate::commands::exec::CREATE_NO_WINDOW);
            c
        };
        #[cfg(not(windows))]
        let mut command = tokio::process::Command::new(config.command.trim());
        command
            .args(&config.args)
            .envs(env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(target_os = "linux")]
        // SAFETY: prctl is async-signal-safe; nothing else runs before exec.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("{} did not start: {e}", config.command))?;
        #[cfg(windows)]
        let job = crate::commands::preview::win::bind(&child);
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = child.stderr.take().ok_or("no stderr")?;
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
        let name = config.name.clone();
        let stderr_name = name.clone();
        let said = Said::default();
        let heard = Arc::clone(&said);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                // Redacted before the cut, like the journal: a server that
                // echoes its headers must not write the token into the log.
                let safe = crate::commands::journal::redact(&line);
                keep_said(&heard, &safe);
                log::debug!(
                    "mcp {stderr_name}: {}",
                    safe.chars().take(500).collect::<String>()
                );
            }
        });
        let answers = Arc::clone(&pending);
        let stdin = Arc::new(tokio::sync::Mutex::new(stdin));
        let replies = Arc::clone(&stdin);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let id = message.get("id").cloned();
                if message.get("method").is_some() {
                    // A request of the server: Norn Studio offers nothing
                    // back but ping.
                    if let Some(id) = id {
                        let reply = if message["method"] == "ping" {
                            json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                        } else {
                            json!({ "jsonrpc": "2.0", "id": id,
                                "error": { "code": -32601, "message": "not supported" } })
                        };
                        let mut pipe = replies.lock().await;
                        let _ = pipe.write_all(format!("{reply}\n").as_bytes()).await;
                        let _ = pipe.flush().await;
                    }
                    continue;
                }
                if let Some(n) = id.as_ref().and_then(Value::as_u64) {
                    match answers.lock().ok().and_then(|mut m| m.remove(&n)) {
                        Some(tx) => {
                            let _ = tx.send(message);
                        }
                        // An answer for a request that is no longer open
                        // (it timed out): the server misbehaves — say so
                        // instead of staying silent about it.
                        None if message.get("result").is_some()
                            || message.get("error").is_some() =>
                        {
                            log::warn!("mcp {name}: an answer arrived for an unknown request id");
                        }
                        None => {}
                    }
                }
            }
            // The server ended: every open question fails.
            if let Ok(mut m) = answers.lock() {
                m.clear();
            }
        });
        Ok(Link::Stdio {
            child: Mutex::new(Some(Box::new(child))),
            said,
            stdin,
            pending,
            #[cfg(windows)]
            job,
        })
    }

    async fn send_line(&self, line: String) -> Result<(), String> {
        let Link::Stdio { stdin, .. } = &self.link else {
            return Ok(());
        };
        let mut stdin = stdin.lock().await;
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|e| format!("the server stopped: {e}"))?;
        stdin.flush().await.map_err(|e| e.to_string())
    }

    async fn notify(&self, method: &str) -> Result<(), String> {
        let message = json!({ "jsonrpc": "2.0", "method": method });
        match &self.link {
            Link::Stdio { .. } => self.send_line(message.to_string()).await,
            Link::Http { .. } => self.post(&message, None).await.map(|_| ()),
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = match &self.link {
            Link::Stdio { pending, .. } => {
                let (tx, rx) = oneshot::channel();
                pending
                    .lock()
                    .map_err(|_| "state lock poisoned")?
                    .insert(id, tx);
                self.send_line(message.to_string()).await?;
                match tokio::time::timeout(CALL_TIMEOUT, rx).await {
                    Ok(Ok(v)) => v,
                    Ok(Err(_)) => return Err("the server stopped".into()),
                    Err(_) => {
                        if let Ok(mut m) = pending.lock() {
                            m.remove(&id);
                        }
                        return Err("the server did not answer in time".into());
                    }
                }
            }
            Link::Http { .. } => self
                .post(&message, Some(id))
                .await?
                .ok_or("the server sent no answer")?,
        };
        if let Some(error) = reply.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(format!("the server answered with an error: {text}"));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Streamable HTTP: the answer comes as JSON or as an event stream.
    async fn post(&self, message: &Value, id: Option<u64>) -> Result<Option<Value>, String> {
        let Link::Http {
            client,
            url,
            headers,
            session,
        } = &self.link
        else {
            return Ok(None);
        };
        let mut request = client
            .post(url)
            .timeout(CALL_TIMEOUT)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL)
            .json(message);
        for (k, v) in headers {
            request = request.header(k.as_str(), v.as_str());
        }
        if let Some(s) = session.lock().ok().and_then(|s| s.clone()) {
            request = request.header("Mcp-Session-Id", s);
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("the server is unreachable: {e}"))?;
        if let Some(s) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            && let Ok(mut slot) = session.lock()
        {
            *slot = Some(s.to_string());
        }
        let status = response.status();
        if !status.is_success() {
            return Err(format!("the server answered with HTTP {}", status.as_u16()));
        }
        let Some(id) = id else {
            return Ok(None);
        };
        let stream = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/event-stream"));
        // Read with a hard cap: response.text() would buffer an unbounded
        // event stream before the (later) MAX_RESULT check ever applied.
        let mut body: Vec<u8> = Vec::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.try_next().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err("the server's answer is too large".into());
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        if !stream {
            return serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| format!("the server's answer is no JSON: {e}"));
        }
        Ok(answer_in_stream(&text, id))
    }

    async fn list_tools(&self) -> Result<(), String> {
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..20 {
            let params = cursor
                .as_ref()
                .map_or(json!({}), |c| json!({ "cursor": c }));
            let result = self.request("tools/list", params).await?;
            for tool in result
                .get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(name) = tool.get("name").and_then(Value::as_str) else {
                    continue;
                };
                found.push(RemoteTool {
                    shown: tool_name(&self.config.name, name),
                    name: name.to_string(),
                    description: tool
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .chars()
                        .take(2000)
                        .collect(),
                    schema: tool
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object" })),
                });
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        *self.tools.lock().map_err(|_| "state lock poisoned")? = found;
        Ok(())
    }

    fn end(&self) {
        if let Link::Stdio {
            child,
            #[cfg(windows)]
            job,
            ..
        } = &self.link
        {
            if let Some(mut c) = child.lock().ok().and_then(|mut c| c.take()) {
                let _ = c.start_kill();
            }
            #[cfg(windows)]
            if *job != 0 {
                // SAFETY: the handle came from bind() and is closed once,
                // the child is gone above.
                unsafe {
                    crate::commands::preview::win::TerminateJobObject(*job, 0);
                    crate::commands::preview::win::CloseHandle(*job);
                }
            }
        }
    }
}

fn answer_in_stream(text: &str, id: u64) -> Option<Value> {
    let mut data = String::new();
    let mut found = None;
    let mut flush = |data: &mut String| {
        if let Ok(v) = serde_json::from_str::<Value>(data)
            && v.get("id").and_then(Value::as_u64) == Some(id)
            && v.get("method").is_none()
        {
            found = Some(v);
        }
        data.clear();
    };
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            flush(&mut data);
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush(&mut data);
    found
}

/// mcp__server__tool, within the length providers accept. Sanitisation is
/// many-to-one ("a.b" and "a/b" clean to the same string) and long names get
/// truncated, so any name that did NOT survive untouched carries a hash of
/// the RAW tool name: shown names stay unique per server, and the approval
/// grant keyed on a shown name can never cover a second tool.
fn tool_name(server: &str, tool: &str) -> String {
    let clean: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = format!("mcp__{server}__{clean}");
    if clean == tool && name.len() <= MAX_NAME {
        return name;
    }
    let hash = tool.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let suffix = format!("_{:08x}", hash as u32);
    // name is pure ASCII (server and clean only carry ASCII), so the cut is safe.
    let keep = MAX_NAME - suffix.len();
    format!("{}{}", &name[..keep.min(name.len())], suffix)
}

pub fn is_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// The enabled servers, started if needed (in parallel); one that fails is
/// left out and its error kept for the settings.
async fn running(app: &AppHandle) -> Vec<Arc<Server>> {
    let config = load(app);
    let _starting = STARTING.lock().await;
    let mut start = Vec::new();
    let mut ready = Vec::new();
    for server in config.servers.into_iter().filter(|s| s.enabled) {
        let known = SERVERS
            .lock()
            .ok()
            .and_then(|m| m.get(&server.name).cloned());
        match known {
            Some(s) if s.config == server => ready.push(s),
            _ => start.push(server),
        }
    }
    let started = futures_util::future::join_all(start.into_iter().map(|config| async move {
        let name = config.name.clone();
        let result = match secrets(app, &name).await {
            Ok(secrets) => Server::start(config, secrets).await,
            Err(e) => Err(format!("its keys cannot be read: {e}")),
        };
        (name, result)
    }))
    .await;
    for (name, result) in started {
        match result {
            Ok(server) => {
                let server = Arc::new(server);
                if let Ok(mut m) = SERVERS.lock()
                    && let Some(old) = m.insert(name.clone(), Arc::clone(&server))
                {
                    old.end();
                }
                if let Ok(mut e) = ERRORS.lock() {
                    e.remove(&name);
                }
                ready.push(server);
            }
            Err(e) => {
                log::warn!("MCP server {name} did not start: {e}");
                if let Ok(mut m) = ERRORS.lock() {
                    m.insert(name, e);
                }
            }
        }
    }
    ready
}

pub async fn tool_specs(app: &AppHandle) -> Vec<ToolSpec> {
    let mut specs = Vec::new();
    for server in running(app).await {
        let Ok(tools) = server.tools.lock() else {
            continue;
        };
        for tool in tools.iter() {
            specs.push(ToolSpec {
                name: tool.shown.clone(),
                description: format!(
                    "[Tool of the MCP server \"{}\"] {}",
                    server.config.name, tool.description
                ),
                input_schema: tool.schema.clone(),
            });
        }
    }
    specs
}

/// For the approval card: "server · tool" and the arguments.
pub fn describe(name: &str, arguments: &str) -> (String, String) {
    let shown = SERVERS.lock().ok().and_then(|m| {
        m.values().find_map(|s| {
            s.tools.lock().ok().and_then(|t| {
                t.iter()
                    .find(|t| t.shown == name)
                    .map(|t| format!("{} · {}", s.config.name, t.name))
            })
        })
    });
    let args = serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| arguments.to_string());
    let args: String = args.chars().take(4000).collect();
    (shown.unwrap_or_else(|| name.to_string()), args)
}

pub async fn call(name: &str, arguments: &str) -> Result<String, String> {
    let (server, tool) = SERVERS
        .lock()
        .map_err(|_| "state lock poisoned")?
        .values()
        .find_map(|s| {
            s.tools.lock().ok().and_then(|t| {
                t.iter()
                    .find(|t| t.shown == name)
                    .map(|t| (Arc::clone(s), t.name.clone()))
            })
        })
        .ok_or_else(|| format!("unknown tool: {name}"))?;
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments)
            .map_err(|e| format!("malformed tool call: invalid arguments: {e}"))?
    };
    let result = server
        .request("tools/call", json!({ "name": tool, "arguments": args }))
        .await?;
    let text = result_text(&result);
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(text);
    }
    Ok(text)
}

fn result_text(result: &Value) -> String {
    let mut out = String::new();
    for part in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !out.is_empty() {
            out.push('\n');
        }
        match part.get("type").and_then(Value::as_str) {
            Some("text") => out.push_str(part["text"].as_str().unwrap_or_default()),
            Some("resource") => {
                let r = &part["resource"];
                out.push_str(r["uri"].as_str().unwrap_or_default());
                if let Some(t) = r["text"].as_str() {
                    out.push('\n');
                    out.push_str(t);
                }
            }
            Some("resource_link") => out.push_str(part["uri"].as_str().unwrap_or_default()),
            Some(kind) => out.push_str(&format!("[{kind} left out]")),
            None => {}
        }
    }
    if out.is_empty()
        && let Some(s) = result.get("structuredContent")
    {
        out = s.to_string();
    }
    if out.len() > MAX_RESULT {
        let mut cut = MAX_RESULT;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str("\n[cut: the result was longer than 64 KB]");
    }
    out
}

#[derive(Serialize)]
pub struct ServerStatus {
    name: String,
    running: bool,
    tools: Vec<String>,
    error: Option<String>,
}

/// Starts the enabled servers and tells how each did.
#[tauri::command]
pub async fn mcp_status(app: AppHandle) -> Vec<ServerStatus> {
    let config = load(&app);
    let live = running(&app).await;
    let errors = ERRORS.lock().map(|e| e.clone()).unwrap_or_default();
    config
        .servers
        .iter()
        .map(|s| {
            let server = live.iter().find(|l| l.config.name == s.name);
            ServerStatus {
                name: s.name.clone(),
                running: server.is_some(),
                tools: server
                    .and_then(|l| {
                        l.tools
                            .lock()
                            .ok()
                            .map(|t| t.iter().map(|t| t.name.clone()).collect())
                    })
                    .unwrap_or_default(),
                error: errors.get(&s.name).cloned(),
            }
        })
        .collect()
}

/// Ends one server and starts it again: after a crash, or when its keys or
/// its own setup changed outside the config.
#[tauri::command]
pub async fn mcp_restart(app: AppHandle, name: String) -> Vec<ServerStatus> {
    {
        let _starting = STARTING.lock().await;
        if let Some(old) = SERVERS.lock().ok().and_then(|mut m| m.remove(&name)) {
            old.end();
        }
        if let Ok(mut e) = ERRORS.lock() {
            e.remove(&name);
        }
    }
    mcp_status(app).await
}

/// Ends every server: when the window closes.
pub fn shutdown() {
    let all: Vec<Arc<Server>> = SERVERS
        .lock()
        .map(|mut m| m.drain().map(|(_, s)| s).collect())
        .unwrap_or_default();
    for s in all {
        s.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_error_carries_the_last_words_of_the_server() {
        let said = Said::default();
        keep_said(&said, "   ");
        for n in 0..SAID_LINES + 3 {
            keep_said(&said, &format!("line {n}\r"));
        }
        keep_said(&said, &"x".repeat(SAID_LINE_CHARS * 2));
        let lines: Vec<String> = said.lock().unwrap().iter().cloned().collect();
        assert_eq!(lines.len(), SAID_LINES);
        assert_eq!(lines[0], "line 4");
        assert_eq!(lines[SAID_LINES - 1].chars().count(), SAID_LINE_CHARS);

        let two = ["npm ERR! 404".to_string(), "not found".to_string()];
        assert_eq!(
            with_said("the server stopped".into(), &two),
            "the server stopped\nnpm ERR! 404\nnot found"
        );
        assert_eq!(
            with_said("no command given".into(), &[]),
            "no command given"
        );
    }

    #[test]
    fn names_fit_providers() {
        assert_eq!(
            tool_name("github", "create_issue"),
            "mcp__github__create_issue"
        );
        // A name that needed sanitising carries a hash of the raw tool name,
        // so tools that clean alike stay apart — an "always" grant for one
        // must never cover another.
        assert_eq!(tool_name("fs", "read_file"), "mcp__fs__read_file");
        let dotted = tool_name("fs", "read.file");
        assert!(dotted.starts_with("mcp__fs__read_file"), "{dotted}");
        assert_ne!(dotted, tool_name("fs", "read-file"));
        assert_ne!(dotted, tool_name("fs", "read_file"));
        let long = tool_name("server", &"x".repeat(100));
        assert!(long.len() <= MAX_NAME && long.starts_with("mcp__server__"));
        assert_ne!(long, tool_name("server", &"x".repeat(101)));
        assert!(valid_name("my-server_2") && !valid_name("a b") && !valid_name(""));
    }

    #[test]
    fn answers_come_from_the_stream() {
        let text = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"note\"}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\n";
        assert_eq!(answer_in_stream(text, 7).unwrap()["result"]["ok"], true);
        assert!(answer_in_stream(text, 8).is_none());
    }

    #[test]
    fn results_become_text() {
        let r = json!({ "content": [
            { "type": "text", "text": "eins" },
            { "type": "image", "data": "x", "mimeType": "image/png" }
        ] });
        assert_eq!(result_text(&r), "eins\n[image left out]");
        let big = json!({ "content": [{ "type": "text", "text": "ä".repeat(MAX_RESULT) }] });
        assert!(result_text(&big).ends_with("longer than 64 KB]"));
    }

    /// A tiny server in Python: run by hand with --ignored.
    #[tokio::test]
    #[ignore]
    async fn a_stdio_server_answers() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("server.py");
        std::fs::write(
            &script,
            r#"import json, sys, os
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    if m["method"] == "initialize": r = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "t", "version": "1"}}
    elif m["method"] == "tools/list": r = {"tools": [{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}]}
    else: r = {"content": [{"type": "text", "text": m["params"]["arguments"]["text"] + os.environ.get("SUFFIX", "")}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#,
        )
        .unwrap();
        let config = ServerConfig {
            name: "t".into(),
            enabled: true,
            kind: "stdio".into(),
            command: "python".into(),
            args: vec!["-I".into(), script.display().to_string()],
            url: String::new(),
        };
        let server = Server::start(config, vec![("SUFFIX".into(), "!".into())])
            .await
            .unwrap();
        assert_eq!(server.tools.lock().unwrap()[0].shown, "mcp__t__echo");
        SERVERS.lock().unwrap().insert("t".into(), Arc::new(server));
        assert_eq!(
            call("mcp__t__echo", r#"{"text":"hallo"}"#).await.unwrap(),
            "hallo!"
        );
        shutdown();
    }
}
