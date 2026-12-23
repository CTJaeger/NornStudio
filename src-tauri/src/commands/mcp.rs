//! MCP: tools of outside servers (Model Context Protocol), over stdio or
//! HTTP. The list of servers lives in mcp.json in the config folder; their
//! variables and headers (tokens, mostly) only in the key store, under
//! `mcp:<server>`. Every call asks the user first (runner.rs), "always"
//! holds for one tool in one conversation.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_util::TryStreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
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
/// The longest line a stdio server may send. Above the HTTP cap because a
/// result with an inline image is one line; without any bound a server that
/// never ends its line would grow the buffer for ever.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// A provider's limit for tool names.
const MAX_NAME: usize = 64;
/// How long a server that did not start is left alone in chats: each try
/// can take START_TIMEOUT, and a try per tool round makes every chat crawl.
const RETRY_AFTER: Duration = Duration::from_secs(300);
/// What the approval card shows of a call's arguments.
const MAX_SHOWN_ARGS: usize = 4000;
/// The answer to a request under a session id the server no longer knows.
const SESSION_ENDED: &str = "the server answered with HTTP 404 (its session ended)";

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

/// Writes a settings file in one step (a crash mid-write must not leave half
/// a file). A file that is there but cannot be read as JSON was loaded as
/// "empty"; it is set aside as `<name>.broken` before the new content takes
/// its place, so what the user had is not lost.
pub(crate) fn write_config(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config")
        .to_string();
    if let Ok(old) = std::fs::read(path)
        && !old.is_empty()
        && serde_json::from_slice::<Value>(&old).is_err()
    {
        let _ = std::fs::copy(path, path.with_file_name(format!("{name}.broken")));
    }
    let part = path.with_file_name(format!("{name}.part"));
    std::fs::write(&part, text)?;
    std::fs::rename(&part, path)
}

/// Letters, digits, - and _ only: names become parts of tool names. No "__"
/// and no "_" at the end: "mcp__<server>__<tool>" must split in one way
/// only, or two servers can show the same tool name and an approval for one
/// reaches the other.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.contains("__")
        && !name.ends_with('_')
}

fn link_local(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified(),
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_link_local() || v4.is_unspecified(),
            None => v6.is_unicast_link_local(),
        },
    }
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
    // By the parsed host: as text an IPv6 address stands in brackets and
    // would never be recognised as an address.
    let ip = match url.host() {
        Some(url::Host::Ipv4(v4)) => Some(std::net::IpAddr::V4(v4)),
        Some(url::Host::Ipv6(v6)) => Some(std::net::IpAddr::V6(v6)),
        _ => None,
    };
    if ip.is_some_and(link_local) {
        return Err("the address must not point at a link-local network".into());
    }
    Ok(url)
}

/// validate_url only sees an address written in numbers; a name that
/// resolves into the same range is the same target.
async fn refuse_link_local_name(url: &url::Url) -> Result<(), String> {
    let Some(url::Host::Domain(host)) = url.host() else {
        return Ok(());
    };
    let port = url.port_or_known_default().unwrap_or(80);
    let lookup = tokio::net::lookup_host((host, port));
    // A name that does not resolve fails at the connection, with the clearer
    // error.
    let Ok(Ok(found)) = tokio::time::timeout(Duration::from_secs(10), lookup).await else {
        return Ok(());
    };
    if found.into_iter().any(|a| link_local(a.ip())) {
        return Err("the address must not point at a link-local network".into());
    }
    Ok(())
}

/// A redirect is followed within the server's own origin only: the user's
/// headers and the session id travel with every request, and only a few
/// standard headers are taken off on the way to another host.
fn same_origin(from: &url::Url, to: &url::Url) -> bool {
    from.origin() == to.origin()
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
    write_config(&path, &text).map_err(|e| format!("mcp.json not saved: {e}"))?;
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
    if let Ok(mut failed) = FAILED.lock() {
        failed.retain(|_, (config, _)| keep.contains(config));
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
        /// Set when the server's output ended: the process is gone.
        dead: Arc<AtomicBool>,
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
/// The servers that did not start, as they were configured, and when.
static FAILED: LazyLock<Mutex<HashMap<String, (ServerConfig, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One open question on a stdio link. Dropped before its answer came (Stop
/// in the chat, the time limit, a broken pipe) it takes its entry away and
/// tells the server, which would otherwise keep working on the call.
struct Asked {
    id: u64,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    stdin: Arc<tokio::sync::Mutex<tokio::process::ChildStdin>>,
    /// Whether the server is to be told (never for "initialize").
    cancel: bool,
    done: bool,
}

impl Drop for Asked {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(mut m) = self.pending.lock() {
            m.remove(&self.id);
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if !self.cancel {
            return;
        }
        let note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": self.id, "reason": "the call was stopped" }
        });
        let stdin = Arc::clone(&self.stdin);
        runtime.spawn(async move {
            let mut pipe = stdin.lock().await;
            let _ = pipe.write_all(format!("{note}\n").as_bytes()).await;
            let _ = pipe.flush().await;
        });
    }
}

/// The next line without its line end, None at the end of the stream. A
/// line above `cap` comes back empty: it is read to its end, not kept.
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    cap: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut line: Vec<u8> = Vec::new();
    let mut over = false;
    let mut any = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(any.then_some(line));
        }
        any = true;
        let end = chunk.iter().position(|&b| b == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        if over || line.len() + part.len() > cap {
            over = true;
            line.clear();
        } else {
            line.extend_from_slice(part);
        }
        let used = end.map_or(chunk.len(), |n| n + 1);
        reader.consume(used);
        if end.is_some() {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

/// An event stream read piece by piece: the answer is handed on when its
/// event is complete, not when the server ends the stream (it may keep it
/// open, or go on sending notes).
#[derive(Default)]
struct EventStream {
    /// Bytes of a line that is not complete yet.
    rest: Vec<u8>,
    /// The data lines of the event being read.
    data: String,
}

impl EventStream {
    /// What one event occupies in memory.
    fn held(&self) -> usize {
        self.rest.len() + self.data.len()
    }

    fn feed(&mut self, chunk: &[u8], id: u64) -> Option<Value> {
        self.rest.extend_from_slice(chunk);
        while let Some(end) = self.rest.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.rest.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if let Some(answer) = self.event_end(id) {
                    return Some(answer);
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        None
    }

    /// The event read so far, if it is the answer to `id`.
    fn event_end(&mut self, id: u64) -> Option<Value> {
        let data = std::mem::take(&mut self.data);
        serde_json::from_str::<Value>(&data).ok().filter(|v| {
            v.get("id").and_then(Value::as_u64) == Some(id) && v.get("method").is_none()
        })
    }
}

/// A command as Windows starts it: npx means npx.cmd.
#[cfg(windows)]
pub(crate) fn resolve(command: &str) -> PathBuf {
    let path = PathBuf::from(command);
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(str::to_lowercase)
        .collect();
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
                return c;
            }
        }
    }
    path
}

/// The process of a stdio server, not started yet.
fn command_for(config: &ServerConfig) -> tokio::process::Command {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt as _;
        // A .cmd/.bat is started under its own path, not as "cmd /c <path>
        // <arguments>": the standard library then quotes every argument for
        // cmd (or refuses one it cannot quote), so an argument like
        // "https://host/mcp?a=1&b=2" is not cut at the "&" and run as a
        // second command.
        let mut c = tokio::process::Command::new(resolve(config.command.trim()));
        c.as_std_mut()
            .creation_flags(crate::commands::exec::CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut command = tokio::process::Command::new(config.command.trim());
    command.args(&config.args);
    command
}

impl Server {
    async fn start(config: ServerConfig, secrets: Vec<(String, String)>) -> Result<Self, String> {
        let link = match config.kind.as_str() {
            "http" => {
                let url = validate_url(&config.url)?;
                refuse_link_local_name(&url).await?;
                for (k, v) in &secrets {
                    if !valid_header(k, v) {
                        return Err(format!("the header \"{k}\" is not a valid name/value pair"));
                    }
                }
                Link::Http {
                    client: reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(15))
                        // A redirect must not leave the approved server: it
                        // could 302 to a metadata endpoint or a foreign host
                        // and hand over its headers.
                        .redirect(reqwest::redirect::Policy::custom(|attempt| {
                            let stays = attempt
                                .previous()
                                .first()
                                .is_some_and(|from| same_origin(from, attempt.url()));
                            if !stays {
                                attempt.error("the server redirected to another address")
                            } else if attempt.previous().len() > 5 {
                                attempt.error("too many redirects")
                            } else {
                                attempt.follow()
                            }
                        }))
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
        let mut command = command_for(config);
        command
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
        let dead = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&dead);
        tokio::spawn(async move {
            let mut output = BufReader::new(stdout);
            // Read as bytes: one line that is no UTF-8 (or too long) is left
            // out like any other line that is no JSON, it does not end the
            // reading of a server that is still alive.
            while let Ok(Some(line)) = read_line_capped(&mut output, MAX_LINE).await {
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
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
            // The server ended: every open question fails, and the next use
            // starts it anew.
            ended.store(true, Ordering::Relaxed);
            if let Ok(mut m) = answers.lock() {
                m.clear();
            }
        });
        Ok(Link::Stdio {
            child: Mutex::new(Some(Box::new(child))),
            said,
            stdin,
            pending,
            dead,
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
            Link::Stdio { pending, stdin, .. } => {
                let (tx, rx) = oneshot::channel();
                pending
                    .lock()
                    .map_err(|_| "state lock poisoned")?
                    .insert(id, tx);
                let mut asked = Asked {
                    id,
                    pending: Arc::clone(pending),
                    stdin: Arc::clone(stdin),
                    cancel: false,
                    done: false,
                };
                self.send_line(message.to_string()).await?;
                asked.cancel = method != "initialize";
                match tokio::time::timeout(CALL_TIMEOUT, rx).await {
                    Ok(Ok(v)) => {
                        asked.done = true;
                        v
                    }
                    Ok(Err(_)) => {
                        asked.done = true;
                        return Err("the server stopped".into());
                    }
                    Err(_) => return Err("the server did not answer in time".into()),
                }
            }
            Link::Http { .. } => {
                let mut answer = self.post(&message, Some(id)).await;
                if method != "initialize" && answer.as_ref().is_err_and(|e| e == SESSION_ENDED) {
                    // The server forgot the session (it restarted, or the
                    // session ran out): sign on again, then ask once more.
                    Box::pin(self.sign_on()).await?;
                    answer = self.post(&message, Some(id)).await;
                }
                answer?.ok_or("the server sent no answer")?
            }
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

    /// The opening exchange, again: for a session the server ended.
    async fn sign_on(&self) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": { "name": "Norn Studio", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
        .await?;
        self.notify("notifications/initialized").await
    }

    /// False once a stdio server's process is gone.
    fn alive(&self) -> bool {
        match &self.link {
            Link::Stdio { dead, .. } => !dead.load(Ordering::Relaxed),
            Link::Http { .. } => true,
        }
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
        let sent_session = session.lock().ok().and_then(|s| s.clone());
        if let Some(s) = &sent_session {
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
        if status == reqwest::StatusCode::NOT_FOUND && sent_session.is_some() {
            if let Ok(mut slot) = session.lock()
                && *slot == sent_session
            {
                *slot = None;
            }
            return Err(SESSION_ENDED.into());
        }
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
        let mut chunks = response.bytes_stream();
        if stream {
            // The cap holds per event: notes before the answer must not use
            // up what the answer may occupy.
            let mut events = EventStream::default();
            while let Some(chunk) = chunks.try_next().await.map_err(|e| e.to_string())? {
                if let Some(answer) = events.feed(&chunk, id) {
                    return Ok(Some(answer));
                }
                if events.held() > MAX_BODY {
                    return Err("the server's answer is too large".into());
                }
            }
            return Ok(events.event_end(id));
        }
        // Read with a hard cap: response.text() would buffer an unbounded
        // body before the (later) MAX_RESULT check ever applied.
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = chunks.try_next().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err("the server's answer is too large".into());
            }
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| format!("the server's answer is no JSON: {e}"))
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
    start_enabled(app, true).await
}

/// Whether this very configuration failed to start a short while ago.
fn failed_lately(server: &ServerConfig) -> bool {
    FAILED.lock().is_ok_and(|m| {
        m.get(&server.name)
            .is_some_and(|(config, at)| config == server && at.elapsed() < RETRY_AFTER)
    })
}

/// `retry` also starts the servers that failed a short while ago: the
/// settings ask for that, a chat round does not.
async fn start_enabled(app: &AppHandle, retry: bool) -> Vec<Arc<Server>> {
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
            Some(s) if s.config == server && s.alive() => ready.push(s),
            Some(s) if !s.alive() => {
                // Its process ended: its tools go, and it starts anew.
                if let Ok(mut m) = SERVERS.lock() {
                    m.remove(&server.name);
                }
                s.end();
                start.push(server);
            }
            _ if !retry && failed_lately(&server) => {}
            _ => start.push(server),
        }
    }
    let started = futures_util::future::join_all(start.into_iter().map(|config| async move {
        let tried = config.clone();
        let result = match secrets(app, &config.name).await {
            Ok(secrets) => Server::start(config, secrets).await,
            Err(e) => Err(format!("its keys cannot be read: {e}")),
        };
        (tried, result)
    }))
    .await;
    // Starting took a while: a server switched off, changed or removed in
    // the meantime must not come to life after the fact.
    let wanted = load(app).servers;
    for (tried, result) in started {
        let name = tried.name.clone();
        match result {
            Ok(server) if !wanted.iter().any(|w| w.enabled && *w == tried) => server.end(),
            Ok(server) => {
                if let Ok(mut f) = FAILED.lock() {
                    f.remove(&name);
                }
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
                if let Ok(mut f) = FAILED.lock() {
                    f.insert(name.clone(), (tried, Instant::now()));
                }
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
    for server in start_enabled(app, false).await {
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
    (shown.unwrap_or_else(|| name.to_string()), shown_args(&args))
}

/// The arguments as the approval card shows them. What does not fit is
/// counted: the user approves the whole call and must see that there is more.
fn shown_args(args: &str) -> String {
    let total = args.chars().count();
    let mut shown: String = args.chars().take(MAX_SHOWN_ARGS).collect();
    if total > MAX_SHOWN_ARGS {
        shown.push_str(&format!(
            "\n… [{} more characters not shown]",
            total - MAX_SHOWN_ARGS
        ));
    }
    shown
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

    /// Two servers must never show the same tool name.
    #[test]
    fn server_names_split_tool_names_in_one_way() {
        assert_eq!(tool_name("a", "b__c"), tool_name("a__b", "c"));
        assert_eq!(tool_name("a", "_b"), tool_name("a_", "b"));
        assert!(!valid_name("a__b") && !valid_name("a_") && valid_name("a_b"));
    }

    #[test]
    fn answers_come_from_the_stream() {
        let text = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"note\"}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\n";
        let answer = |id: u64| {
            let mut events = EventStream::default();
            events.feed(text.as_bytes(), id)
        };
        assert_eq!(answer(7).unwrap()["result"]["ok"], true);
        assert!(answer(8).is_none());
    }

    /// The answer is there with the end of its event, in whatever pieces it
    /// arrives and whether or not the stream goes on.
    #[test]
    fn the_answer_does_not_wait_for_the_end_of_the_stream() {
        let mut events = EventStream::default();
        assert!(
            events
                .feed(
                    b"data: {\"jsonrpc\":\"2.0\",\"method\":\"note\"}\r\n\r\nda",
                    3
                )
                .is_none()
        );
        assert!(
            events
                .feed(b"ta: {\"jsonrpc\":\"2.0\",\"id\":3,", 3)
                .is_none()
        );
        assert!(events.feed(b"\"result\":{}}\n", 3).is_none());
        assert!(events.feed(b"\n: still open", 3).is_some());
        // Without the closing blank line the end of the stream ends the event.
        let mut events = EventStream::default();
        assert!(events.feed(b"data: {\"id\":4,\"result\":1}\n", 4).is_none());
        assert!(events.event_end(4).is_some());
    }

    #[tokio::test]
    async fn lines_are_read_as_bytes_and_capped() {
        let input: &[u8] =
            b"{\"a\":1}\r\n\xff\xfe broken\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n{\"b\":2}";
        let mut reader = BufReader::with_capacity(4, input);
        let mut next = async || read_line_capped(&mut reader, 20).await.unwrap();
        assert_eq!(next().await.unwrap(), b"{\"a\":1}");
        assert_eq!(next().await.unwrap(), b"\xff\xfe broken");
        assert_eq!(next().await.unwrap(), b"");
        assert_eq!(next().await.unwrap(), b"{\"b\":2}");
        assert!(next().await.is_none());
    }

    #[test]
    fn redirects_stay_with_the_server() {
        let url = |s: &str| url::Url::parse(s).unwrap();
        let from = url("https://mcp.example/mcp");
        assert!(same_origin(&from, &url("https://mcp.example/v2/mcp")));
        assert!(same_origin(&from, &url("https://mcp.example:443/x")));
        assert!(!same_origin(&from, &url("https://other.example/mcp")));
        assert!(!same_origin(&from, &url("http://mcp.example/mcp")));
        assert!(!same_origin(&from, &url("https://mcp.example:8443/mcp")));
    }

    #[test]
    fn link_local_targets_are_refused() {
        assert!(validate_url("http://169.254.169.254/latest").is_err());
        assert!(validate_url("http://[::ffff:169.254.169.254]/").is_err());
        assert!(validate_url("http://[fe80::1]:8080/mcp").is_err());
        assert!(validate_url("http://127.0.0.1:8080/mcp").is_ok());
        assert!(link_local("fe80::1".parse().unwrap()));
        assert!(!link_local("192.168.1.5".parse().unwrap()));
    }

    #[test]
    fn the_card_says_when_arguments_are_cut() {
        assert_eq!(shown_args("{}"), "{}");
        let long = "ä".repeat(MAX_SHOWN_ARGS + 25);
        let shown = shown_args(&long);
        assert!(
            shown.ends_with("[25 more characters not shown]"),
            "{}",
            &shown[shown.len() - 40..]
        );
    }

    #[test]
    fn a_broken_settings_file_is_set_aside_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(&path, "{ \"servers\": [ {").unwrap();
        write_config(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mcp.json.broken")).unwrap(),
            "{ \"servers\": [ {"
        );
        // A good file is replaced without a copy, and no part file stays.
        std::fs::remove_file(dir.path().join("mcp.json.broken")).unwrap();
        write_config(&path, "{\"servers\":[]}").unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_start_is_not_tried_again_at_once() {
        let server = ServerConfig {
            name: "cooldown-test".into(),
            enabled: true,
            kind: "stdio".into(),
            command: "nothing".into(),
            ..Default::default()
        };
        assert!(!failed_lately(&server));
        FAILED
            .lock()
            .unwrap()
            .insert(server.name.clone(), (server.clone(), Instant::now()));
        assert!(failed_lately(&server));
        // A changed line is a new try.
        let changed = ServerConfig {
            command: "other".into(),
            ..server.clone()
        };
        assert!(!failed_lately(&changed));
        FAILED.lock().unwrap().remove(&server.name);
    }

    /// An argument with cmd's special characters reaches a .cmd script as
    /// one argument and runs nothing.
    #[cfg(windows)]
    #[tokio::test]
    async fn script_arguments_are_not_run_by_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("show.cmd");
        std::fs::write(&script, "@echo off\r\necho [%1]\r\n").unwrap();
        let config = ServerConfig {
            name: "t".into(),
            enabled: true,
            kind: "stdio".into(),
            command: script.display().to_string(),
            args: vec!["https://host.example/mcp?a=1&echo injected".into()],
            url: String::new(),
        };
        let out = command_for(&config).output().await.unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(lines[0].contains("a=1&echo injected"), "{text}");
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
