//! The web preview beside the chat: Edge, Chrome or Chromium runs without a
//! window, steered over the DevTools protocol. The panel shows its picture
//! and passes the user's mouse and keys on; the model steers it through the
//! preview tools and reads text, console and, with a vision model, a
//! screenshot.
//!
//! Safety:
//! - its own empty profile under the app's config folder, deleted on close:
//!   none of the user's logins, cookies or saved passwords;
//! - the model moves freely on local pages (localhost, loopback, files of the
//!   open project). Another site asks the user first; a page that leads the
//!   model's browser elsewhere is stopped at the request;
//! - it never types into a password field of another site;
//! - downloads are refused, dialogs are answered and logged, pop-ups open
//!   in the same tab;
//! - nothing of it is written anywhere except the temp profile.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager as _};

/// Where the preview reports to: the window, or nothing in a test.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub fn emitter(app: &AppHandle) -> Emit {
    let app = app.clone();
    Arc::new(move |event, value| {
        let _ = app.emit(event, value);
    })
}
use tokio::sync::{Notify, mpsc, oneshot};
use url::Url;

use crate::providers::ToolSpec;

/// Longest page text handed to the model per step.
const MAX_PAGE_TEXT: usize = 12_000;
/// Console and network lines kept.
const MAX_LOG: usize = 300;
/// Console and network lines handed to the model per step.
const MAX_LOG_PER_STEP: usize = 40;
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// What the phone view emulates.
const PHONE: Viewport = Viewport {
    width: 390,
    height: 844,
    scale: 3.0,
    mobile: true,
};
const PHONE_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 \
                           (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

/// Pop-ups and new tabs open in the preview's one tab. Every way a page can
/// ask for another tab goes through here — window.open, link and button
/// targets, form targets, formtarget and <base target> — so nothing reaches
/// a site the user has not allowed.
const SAME_TAB: &str = r#"(() => {
  window.open = function (u) { if (u) location.href = new URL(u, location.href).href; return null; };
  document.addEventListener('click', (e) => {
    const el = e.target && e.target.closest ? e.target : null;
    if (!el) return;
    const a = el.closest('a[target], button[target]');
    if (a) a.target = '_self';
    const ft = el.closest('[formtarget]');
    if (ft) ft.removeAttribute('formtarget');
  }, true);
  document.addEventListener('submit', (e) => {
    const f = e.target;
    if (f && f.target && f.target !== '_self') f.target = '_self';
  }, true);
  const nativeSubmit = HTMLFormElement.prototype.submit;
  HTMLFormElement.prototype.submit = function () {
    this.target = '_self';
    return nativeSubmit.apply(this, arguments);
  };
  // <base target="_blank"> would retarget every link and form on the page.
  const fixBase = () => {
    const b = document.querySelector('base[target]');
    if (b && b.target !== '_self') b.target = '_self';
  };
  fixBase();
  new MutationObserver(fixBase).observe(document, { childList: true, subtree: true });
})();"#;

/// The page as text, with numbers for what can be used.
const SNAPSHOT: &str = r#"(() => {
  const MAX = 12000, out = [], refs = [];
  let size = 0;
  window.__nornRefs = refs;
  const clean = (s) => (s || '').replace(/\s+/g, ' ').trim();
  const shown = (el) => {
    const r = el.getBoundingClientRect(), s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none' && s.opacity !== '0';
  };
  const visible = (el) => {
    const r = el.getBoundingClientRect();
    return r.bottom > 0 && r.top < innerHeight && r.right > 0 && r.left < innerWidth;
  };
  const usable = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=switch],[role=option],[contenteditable=""],[contenteditable=true],[onclick],[tabindex]:not([tabindex="-1"])';
  const label = (el) => clean(
    el.getAttribute('aria-label') || (el.labels && el.labels[0] && el.labels[0].innerText) ||
    el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('alt') ||
    (el.tagName === 'INPUT' ? '' : el.innerText) || el.getAttribute('name') || ''
  ).slice(0, 80);
  const push = (line) => { if (size <= MAX) { out.push(line); size += line.length + 1; } };
  const walk = (root) => {
    for (const el of root.children) {
      if (size > MAX) return;
      const tag = el.tagName;
      if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'svg', 'SVG', 'HEAD'].includes(tag)) continue;
      if (!shown(el) && !(el.shadowRoot || tag === 'DETAILS')) continue;
      if (el.matches(usable)) {
        const n = refs.push(el) - 1;
        let kind = el.getAttribute('role') || tag.toLowerCase();
        let extra = '';
        if (tag === 'INPUT') {
          kind = 'input ' + (el.type || 'text');
          if (el.type === 'checkbox' || el.type === 'radio') extra = el.checked ? ' checked' : ' unchecked';
          else if (el.type === 'password') extra = el.value ? ' (filled)' : '';
          else if (el.value) extra = ' value="' + el.value.slice(0, 60) + '"';
        } else if (tag === 'TEXTAREA' && el.value) {
          extra = ' value="' + clean(el.value).slice(0, 60) + '"';
        } else if (tag === 'SELECT') {
          extra = ' selected="' + ((el.selectedOptions[0] || {}).text || '') + '" options: ' +
            Array.from(el.options).slice(0, 12).map((o) => o.text).join(' | ');
        } else if (tag === 'A') {
          extra = ' -> ' + (el.getAttribute('href') || '').slice(0, 100);
        }
        if (el.disabled) extra += ' disabled';
        if (!visible(el)) extra += ' (scrolled out)';
        push('[' + n + '] ' + kind + ' "' + label(el) + '"' + extra);
        if (['A', 'BUTTON', 'INPUT', 'SELECT', 'TEXTAREA'].includes(tag)) continue;
      } else if (/^H[1-6]$/.test(tag)) {
        push('#'.repeat(+tag[1]) + ' ' + clean(el.innerText).slice(0, 150));
        continue;
      } else if (tag === 'IMG') {
        push('image "' + clean(el.alt).slice(0, 80) + '"');
        continue;
      } else if (tag === 'IFRAME') {
        push('frame ' + (el.src || '').slice(0, 100));
        continue;
      }
      let own = '';
      for (const c of el.childNodes) if (c.nodeType === 3) own += c.textContent;
      own = clean(own);
      if (own) push(own.slice(0, 300));
      if (el.shadowRoot) walk(el.shadowRoot);
      walk(el);
    }
  };
  walk(document.body || document.documentElement);
  return {
    url: location.href, title: document.title, text: out.join('\n'), cut: size > MAX,
    scroll: Math.round(scrollY), height: document.documentElement.scrollHeight, window: innerHeight
  };
})()"#;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Viewport {
    width: u32,
    height: u32,
    scale: f64,
    mobile: bool,
}

/// One DevTools connection.
struct Conn {
    out: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next: AtomicU64,
    /// The browser's side ended: nothing will be answered any more.
    closed: AtomicBool,
}

impl Conn {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            // Checked under the lock the reader clears the list under: a call
            // is either dropped by it or never enters.
            if self.closed.load(Ordering::Relaxed) {
                return Err(CLOSED.to_string());
            }
            pending.insert(id, tx);
        }
        self.out
            .send(json!({ "id": id, "method": method, "params": params }).to_string())
            .map_err(|_| CLOSED.to_string())?;
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CLOSED.to_string()),
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                Err(format!("the preview did not answer ({method})"))
            }
        }
    }

    /// The connection ended: whoever still waits for an answer hears
    /// "closed" now instead of running into the timeout.
    fn close(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            self.closed.store(true, Ordering::Relaxed);
            pending.clear();
        }
    }

    /// Without waiting: what the event reader sends (it cannot wait for
    /// answers it reads itself).
    fn send(&self, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let _ = self
            .out
            .send(json!({ "id": id, "method": method, "params": params }).to_string());
    }
}

const CLOSED: &str = "the preview is closed";

struct Process {
    child: tokio::process::Child,
    port: u16,
    _profile: tempfile::TempDir,
    #[cfg(windows)]
    job: isize,
}

impl Process {
    fn end(mut self) {
        #[cfg(windows)]
        // SAFETY: the job handle is open and ours.
        unsafe {
            win::TerminateJobObject(self.job, 0);
            win::CloseHandle(self.job);
        }
        let _ = self.child.start_kill();
        // The profile can only go once the browser let go of its files; a
        // short wait, also when the app closes.
        for _ in 0..60 {
            if self.child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        for _ in 0..20 {
            if std::fs::remove_dir_all(self._profile.path()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[derive(Default)]
struct Inner {
    url: String,
    title: String,
    loading: bool,
    log: VecDeque<(u64, String)>,
    log_seq: u64,
    /// Log lines up to here went to the model already.
    told: u64,
    /// Sites the user let the model open.
    allowed: HashSet<String>,
    root: Option<PathBuf>,
    /// The panel's size, for the desktop view.
    panel: Option<Viewport>,
    phone: bool,
    main_frame: String,
    requests: HashMap<String, String>,
}

struct Session {
    conn: Conn,
    inner: Mutex<Inner>,
    loaded: Notify,
    navigations: AtomicU64,
    /// The model made the last move, not the user.
    agent: AtomicBool,
    /// Pages opened on purpose (address bar, model), not by a link inside
    /// the shown one: the panel gives each of those a tab.
    opens: AtomicU64,
    /// Model steps in flight. While one runs, every navigation counts as the
    /// model's, whatever the user does in the panel at the same moment.
    acting: AtomicU64,
    /// The phone's browser identification is set and has to be taken back
    /// for the desktop view.
    phone_agent: AtomicBool,
    process: Mutex<Option<Process>>,
    emit: Emit,
}

/// Marks a model step for as long as it lives.
struct Acting<'a>(&'a AtomicU64);

impl<'a> Acting<'a> {
    fn start(count: &'a AtomicU64) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Acting(count)
    }
}

impl Drop for Acting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Sites the user allowed before a preview was running; the session that
/// starts next takes them over.
static ALLOWED_AHEAD: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn take_allowed_ahead() -> HashSet<String> {
    ALLOWED_AHEAD
        .lock()
        .map(|mut ahead| std::mem::take(&mut *ahead))
        .unwrap_or_default()
}

/// Counts the user's "close": a preview that was still starting when it came
/// ends as soon as it is up.
static CLOSES: AtomicU64 = AtomicU64::new(0);
const CLOSED_EARLY: &str = "the preview was closed while it started";

static SESSION: LazyLock<Mutex<Option<Arc<Session>>>> = LazyLock::new(|| Mutex::new(None));
static STARTING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

fn current() -> Option<Arc<Session>> {
    SESSION.lock().ok().and_then(|s| s.clone())
}

#[derive(Clone, Serialize)]
struct State {
    open: bool,
    url: String,
    title: String,
    loading: bool,
    phone: bool,
    opens: u64,
}

impl Session {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn state(&self) -> State {
        let inner = self.inner();
        State {
            open: true,
            url: inner.url.clone(),
            title: inner.title.clone(),
            loading: inner.loading,
            phone: inner.phone,
            opens: self.opens.load(Ordering::Relaxed),
        }
    }

    fn emit_state(&self) {
        (self.emit)("preview://state", json!(self.state()));
    }

    fn log(&self, line: String) {
        let mut inner = self.inner();
        inner.log_seq += 1;
        let seq = inner.log_seq;
        let line: String = line.chars().take(500).collect();
        inner.log.push_back((seq, line));
        if inner.log.len() > MAX_LOG {
            inner.log.pop_front();
        }
    }

    /// A line that says the page has a fault: the model reads it like any
    /// other, the panel shows it to the user right away.
    fn problem(&self, line: String) {
        let line: String = line.chars().take(500).collect();
        (self.emit)("preview://problem", json!(line));
        self.log(line);
    }

    fn viewport(&self) -> Viewport {
        let inner = self.inner();
        if inner.phone {
            PHONE
        } else {
            inner.panel.unwrap_or(Viewport {
                width: 1280,
                height: 800,
                scale: 1.0,
                mobile: false,
            })
        }
    }

    /// Size, device and the picture stream for the current view.
    async fn apply_viewport(&self) -> Result<(), String> {
        let v = self.viewport();
        self.conn
            .call(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": v.width, "height": v.height,
                    "deviceScaleFactor": v.scale, "mobile": v.mobile
                }),
            )
            .await?;
        self.conn
            .call(
                "Emulation.setTouchEmulationEnabled",
                json!({ "enabled": v.mobile }),
            )
            .await?;
        if v.mobile {
            self.conn
                .call(
                    "Emulation.setUserAgentOverride",
                    json!({ "userAgent": PHONE_AGENT }),
                )
                .await?;
            self.phone_agent.store(true, Ordering::Relaxed);
        } else if self.phone_agent.swap(false, Ordering::Relaxed) {
            // An empty value restores the browser's own identification; left
            // in place, pages would keep serving their phone layout.
            let _ = self
                .conn
                .call("Emulation.setUserAgentOverride", json!({ "userAgent": "" }))
                .await;
        }
        let frame_scale = v.scale.min(2.0);
        let _ = self.conn.call("Page.stopScreencast", json!({})).await;
        self.conn
            .call(
                "Page.startScreencast",
                json!({
                    "format": "jpeg", "quality": 75,
                    "maxWidth": (f64::from(v.width) * frame_scale) as u32,
                    "maxHeight": (f64::from(v.height) * frame_scale) as u32
                }),
            )
            .await?;
        Ok(())
    }

    fn on_event(&self, method: &str, params: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match method {
            "Page.screencastFrame" => {
                self.conn.send(
                    "Page.screencastFrameAck",
                    json!({ "sessionId": params["sessionId"] }),
                );
                let meta = &params["metadata"];
                (self.emit)(
                    "preview://frame",
                    json!({
                        "data": params["data"],
                        "width": meta["deviceWidth"],
                        "height": meta["deviceHeight"]
                    }),
                );
            }
            "Page.frameStartedLoading" => {
                let main = self.inner().main_frame == text(&params["frameId"]);
                if main {
                    self.navigations.fetch_add(1, Ordering::Relaxed);
                    self.inner().loading = true;
                    self.emit_state();
                }
            }
            "Page.loadEventFired" => {
                self.inner().loading = false;
                self.loaded.notify_waiters();
                self.emit_state();
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                if frame.get("parentId").is_none() {
                    let url = text(&frame["url"]);
                    {
                        let mut inner = self.inner();
                        inner.main_frame = text(&frame["id"]);
                        inner.url = url.clone();
                    }
                    self.emit_state();
                }
            }
            "Page.javascriptDialogOpening" => {
                let kind = text(&params["type"]);
                self.log(format!("dialog ({kind}): {}", text(&params["message"])));
                self.conn.send(
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": kind == "alert" || kind == "beforeunload" }),
                );
            }
            "Runtime.consoleAPICalled" => {
                let kind = text(&params["type"]);
                let args: Vec<String> = params["args"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|arg| match arg.get("value") {
                                Some(Value::String(s)) => s.clone(),
                                Some(v) => v.to_string(),
                                None => text(&arg["description"]),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let line = format!("console.{kind}: {}", args.join(" "));
                if kind == "error" {
                    self.problem(line);
                } else {
                    self.log(line);
                }
            }
            "Runtime.exceptionThrown" => {
                let d = &params["exceptionDetails"];
                let what = d["exception"]["description"]
                    .as_str()
                    .map_or_else(|| text(&d["text"]), str::to_string);
                self.problem(format!("uncaught error: {what}"));
            }
            "Log.entryAdded" => {
                let e = &params["entry"];
                let level = text(&e["level"]);
                let line = format!("{level}: {} {}", text(&e["text"]), text(&e["url"]));
                if level == "error" {
                    self.problem(line);
                } else if level == "warning" {
                    self.log(line);
                }
            }
            "Network.requestWillBeSent" => {
                let mut inner = self.inner();
                if inner.requests.len() > 2000 {
                    inner.requests.clear();
                }
                inner
                    .requests
                    .insert(text(&params["requestId"]), text(&params["request"]["url"]));
            }
            "Network.responseReceived" => {
                let status = params["response"]["status"].as_u64().unwrap_or(0);
                let url = text(&params["response"]["url"]);
                if status >= 400 && !is_favicon_probe(&url) {
                    self.problem(format!("HTTP {status} {url}"));
                }
            }
            "Network.loadingFailed" => {
                if params["canceled"].as_bool() != Some(true) {
                    let url = self
                        .inner()
                        .requests
                        .get(&text(&params["requestId"]))
                        .cloned()
                        .unwrap_or_default();
                    if !is_favicon_probe(&url) {
                        self.problem(format!(
                            "failed to load {url}: {}",
                            text(&params["errorText"])
                        ));
                    }
                }
            }
            "Fetch.requestPaused" => self.on_request(params),
            _ => {}
        }
    }

    /// The model's browser stays on pages it may use.
    fn on_request(&self, params: &Value) {
        let id = params["requestId"].clone();
        let url = params["request"]["url"].as_str().unwrap_or_default();
        let main = params["frameId"].as_str() == Some(self.inner().main_frame.as_str())
            || self.inner().main_frame.is_empty();
        let blocked = main
            && match Url::parse(url) {
                Ok(parsed) => {
                    let inner = self.inner();
                    let agent = self.agent.load(Ordering::Relaxed)
                        || self.acting.load(Ordering::Relaxed) > 0;
                    let outside_files =
                        parsed.scheme() == "file" && !is_local(&parsed, inner.root.as_deref());
                    agent && (outside_files || !may_use(&parsed, &inner))
                }
                Err(_) => false,
            };
        if blocked {
            self.log(format!(
                "blocked: the page led to {url}. Open it with preview_open, so that the user \
                 can allow the site."
            ));
            // The load will never complete: do not leave the panel waiting
            // for a page that is not coming.
            self.inner().loading = false;
            self.loaded.notify_waiters();
            self.emit_state();
            self.conn.send(
                "Fetch.failRequest",
                json!({ "requestId": id, "errorReason": "BlockedByClient" }),
            );
        } else {
            self.conn
                .send("Fetch.continueRequest", json!({ "requestId": id }));
        }
    }
}

/// The browser asks every site for `/favicon.ico` by itself; a page that
/// has none is not faulty.
fn is_favicon_probe(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| u.path() == "/favicon.ico")
}

/// Only a deliberate act makes the next navigation the user's: a click, a
/// key, typed text. The pointer passing over the panel or the wheel leads
/// nowhere, and must not open the way for a step of the model that is
/// under way.
fn is_user_act(event: &Value) -> bool {
    match event["kind"].as_str() {
        Some("mouse") => matches!(
            event["type"].as_str(),
            Some("mousePressed" | "mouseReleased")
        ),
        Some("key" | "text") => true,
        _ => false,
    }
}

/// A name that ends like a file of a web project, before any `/`, `?` or `#`.
fn looks_like_file(input: &str) -> bool {
    let name = input.split(['/', '?', '#', ':']).next().unwrap_or_default();
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        [
            "html", "htm", "xhtml", "php", "md", "svg", "pdf", "css", "js", "mjs", "json", "txt",
            "xml", "png", "jpg", "jpeg", "gif", "webp",
        ]
        .contains(&ext.to_ascii_lowercase().as_str())
    })
}

/// A local page: loopback addresses and the files of the open project.
fn is_local(url: &Url, root: Option<&Path>) -> bool {
    match url.scheme() {
        "about" => true,
        "file" => {
            let (Ok(path), Some(root)) = (url.to_file_path(), root) else {
                return false;
            };
            match (path.canonicalize(), root.canonicalize()) {
                (Ok(path), Ok(root)) => path.starts_with(root),
                _ => false,
            }
        }
        "http" | "https" => match url.host() {
            Some(url::Host::Domain(d)) => {
                let d = d.to_ascii_lowercase();
                d == "localhost" || d.ends_with(".localhost")
            }
            Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

fn may_use(url: &Url, inner: &Inner) -> bool {
    is_local(url, inner.root.as_deref())
        || (matches!(url.scheme(), "http" | "https")
            && url
                .host_str()
                .is_some_and(|h| inner.allowed.contains(&h.to_ascii_lowercase())))
}

/// What the user or the model typed, as an address.
fn address(input: &str, root: Option<&Path>, for_model: bool) -> Result<Url, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("no address given".to_string());
    }
    let lower = input.to_ascii_lowercase();
    if ["http://", "https://", "file://"]
        .iter()
        .any(|p| lower.starts_with(p))
        || lower == "about:blank"
    {
        return Url::parse(input).map_err(|e| format!("not a valid address: {e}"));
    }
    if lower.contains("://") || lower.starts_with("javascript:") || lower.starts_with("data:") {
        return Err("only http, https and file addresses open in the preview".to_string());
    }
    static HOST_PORT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(localhost|127\.\d+\.\d+\.\d+|\[::1\]|[\w.-]+:\d+)(/|$)")
            .expect("static pattern")
    });
    if HOST_PORT.is_match(&lower) {
        return Url::parse(&format!("http://{input}")).map_err(|e| e.to_string());
    }
    let file = match root {
        Some(root) if for_model => crate::commands::file_tools::resolve_in_root(root, input).ok(),
        Some(root) => Some(root.join(input)),
        None => None,
    };
    let file = match file {
        Some(f) if f.exists() => Some(f),
        _ if !for_model && Path::new(input).is_absolute() => Some(PathBuf::from(input)),
        _ => None,
    };
    if let Some(file) = file {
        return Url::from_file_path(&file).map_err(|()| format!("not a file path: {input}"));
    }
    // `index.html` that is not there is a missing file, not a site the user
    // would have to allow.
    if looks_like_file(input) {
        return Err(format!("{input} was not found in the project"));
    }
    static DOMAIN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[\w-]+(\.[\w-]+)+(:\d+)?([/?#]\S*)?$").expect("static pattern")
    });
    if DOMAIN.is_match(input) {
        return Url::parse(&format!("https://{input}")).map_err(|e| e.to_string());
    }
    Err(format!(
        "{input} is neither an address nor a file of the project"
    ))
}

/// A port nobody listens on right now.
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free port for the preview: {e}"))
}

/// A Chromium browser of the system: Edge, Chrome, Chromium or Brave, also
/// as Snap or Flatpak on Linux. All speak the same DevTools protocol.
fn find_browser() -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        for var in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                found.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
                found.push(base.join(r"Google\Chrome\Application\chrome.exe"));
                found.push(base.join(r"Chromium\Application\chrome.exe"));
            }
        }
    }
    #[cfg(windows)]
    if let Some(base) = std::env::var_os("PROGRAMFILES") {
        found.push(PathBuf::from(base).join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
    }
    #[cfg(target_os = "macos")]
    for app in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ] {
        found.push(PathBuf::from(app));
        if let Some(home) = crate::paths::home_dir() {
            found.push(home.join(app.trim_start_matches('/')));
        }
    }
    #[cfg(not(windows))]
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "microsoft-edge",
                "microsoft-edge-stable",
                "brave-browser",
                "brave",
            ] {
                found.push(dir.join(name));
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        found.push(PathBuf::from("/snap/bin/chromium"));
        let mut flatpak = vec![PathBuf::from("/var/lib/flatpak/exports/bin")];
        if let Some(home) = crate::paths::home_dir() {
            flatpak.push(home.join(".local/share/flatpak/exports/bin"));
        }
        for dir in flatpak {
            for id in [
                "org.chromium.Chromium",
                "com.google.Chrome",
                "com.microsoft.Edge",
                "com.brave.Browser",
            ] {
                found.push(dir.join(id));
            }
        }
    }
    found.into_iter().find(|p| p.is_file())
}

#[cfg(windows)]
pub(crate) mod win {
    #[repr(C)]
    #[derive(Default)]
    pub struct BasicLimit {
        pub per_process_user_time: i64,
        pub per_job_user_time: i64,
        pub limit_flags: u32,
        pub min_working_set: usize,
        pub max_working_set: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    pub struct IoCounters {
        pub counts: [u64; 6],
    }
    #[repr(C)]
    #[derive(Default)]
    pub struct ExtendedLimit {
        pub basic: BasicLimit,
        pub io: IoCounters,
        pub process_memory: usize,
        pub job_memory: usize,
        pub peak_process_memory: usize,
        pub peak_job_memory: usize,
    }
    pub const KILL_ON_JOB_CLOSE: u32 = 0x2000;
    pub const EXTENDED_LIMIT_INFORMATION: i32 = 9;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
        pub fn SetInformationJobObject(job: isize, class: i32, info: *const u8, len: u32) -> i32;
        pub fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        pub fn TerminateJobObject(job: isize, exit_code: u32) -> i32;
        pub fn CloseHandle(handle: isize) -> i32;
    }

    /// The browser ends with Norn Studio, even when that crashes.
    pub fn bind(child: &tokio::process::Child) -> isize {
        // SAFETY: plain calls; every result is checked or harmless.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job == 0 {
                return 0;
            }
            let info = ExtendedLimit {
                basic: BasicLimit {
                    limit_flags: KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetInformationJobObject(
                job,
                EXTENDED_LIMIT_INFORMATION,
                (&raw const info).cast(),
                std::mem::size_of::<ExtendedLimit>() as u32,
            );
            if let Some(process) = child.raw_handle() {
                AssignProcessToJobObject(job, process as isize);
            }
            job
        }
    }
}

/// The folder the preview's browser profile lives in: under the app's config
/// dir, not in /tmp — the path belongs to Norn Studio's browser alone, and a
/// system temp cleaner cannot pull it away mid-session. (A confined Snap
/// browser keeps its own copy in its private storage, which Norn Studio
/// cannot reach.)
fn profile_base(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|e| format!("no folder for the preview: {e}"))?
        .join("preview"))
}

/// The running preview, started when needed.
async fn ensure(emit: Emit, base: &Path, root: Option<&Path>) -> Result<Arc<Session>, String> {
    let _starting = STARTING.lock().await;
    if let Some(session) = current() {
        if let Some(root) = root {
            session.inner().root = Some(root.to_path_buf());
        }
        session.inner().allowed.extend(take_allowed_ahead());
        return Ok(session);
    }
    let closes = CLOSES.load(Ordering::Relaxed);
    let exe = find_browser().ok_or_else(|| {
        "no Microsoft Edge, Google Chrome, Chromium or Brave was found for the preview".to_string()
    })?;
    std::fs::create_dir_all(base).map_err(|e| format!("no folder for the preview: {e}"))?;
    // Windows runs Norn Studio once, and no preview is up here: every
    // profile in the folder is a leftover of a run that was ended hard.
    #[cfg(windows)]
    sweep_stale_profiles(base);
    let profile = tempfile::Builder::new()
        .prefix("norn-preview-")
        .tempdir_in(base)
        .map_err(|e| format!("no folder for the preview: {e}"))?;
    let port = free_port()?;
    let mut command = tokio::process::Command::new(&exe);
    command
        .arg("--headless=new")
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-features=Translate,MediaRouter,AutofillServerCommunication",
            "--password-store=basic",
            "--use-mock-keychain",
            "--mute-audio",
            "--hide-scrollbars",
            "about:blank",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(crate::commands::exec::CREATE_NO_WINDOW);
    // Linux: the browser ends with Norn Studio, even when that crashes.
    // PDEATHSIG follows the *thread* that spawned the child — a tokio worker
    // here, and the runtime lives as long as the app — so the signal fires
    // when the app goes, not earlier. kill_on_drop and the window's shutdown
    // hook are the backstops.
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe; nothing else runs in the child
    // before exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|e| format!("the preview browser did not start: {e}"))?;
    #[cfg(windows)]
    let job = win::bind(&child);
    let process = Process {
        child,
        port,
        _profile: profile,
        #[cfg(windows)]
        job,
    };
    match connect(emit, process, root).await {
        Ok(session) => {
            // The user closed the panel while the browser was starting: there
            // was no session to end then, so it ends now.
            if CLOSES.load(Ordering::Relaxed) != closes {
                close_now();
                return Err(CLOSED_EARLY.to_string());
            }
            session.inner().allowed.extend(take_allowed_ahead());
            Ok(session)
        }
        Err((process, e)) => {
            if let Some(process) = process {
                process.end();
            }
            // Allowed for the preview that did not come up; asked again
            // with the next try.
            drop(take_allowed_ahead());
            Err(e)
        }
    }
}

/// Removes the browser profiles a crashed run left in the preview folder.
#[cfg(any(windows, test))]
fn sweep_stale_profiles(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        // file_type does not follow links: only real folders of ours go.
        let ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with("norn-preview-")
            && entry.file_type().is_ok_and(|t| t.is_dir());
        if ours {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

type Failed = (Option<Process>, String);

// The process rides back on failure so the caller can end it; it is
// built once per preview start.
#[allow(clippy::result_large_err)]
async fn connect(
    emit: Emit,
    process: Process,
    root: Option<&Path>,
) -> Result<Arc<Session>, Failed> {
    let port = process.port;
    let fail = |process, e: String| -> Failed { (Some(process), e) };
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(e) => return Err(fail(process, e.to_string())),
    };
    // Asked over the port, not read from the profile: a Snap or Flatpak
    // browser keeps its own temp folder, which Norn Studio cannot see.
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    loop {
        let ready = client
            .get(format!("http://127.0.0.1:{port}/json/version"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if ready {
            break;
        }
        if tokio::time::Instant::now() > deadline {
            return Err(fail(
                process,
                "the preview browser did not get ready".to_string(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let targets: Value = match client
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .send()
        .await
    {
        Ok(r) => r.json().await.unwrap_or(Value::Null),
        Err(e) => {
            return Err(fail(
                process,
                format!("the preview browser is unreachable: {e}"),
            ));
        }
    };
    let Some(ws_url) = targets.as_array().and_then(|list| {
        list.iter()
            .find(|t| t["type"] == "page")
            .and_then(|t| t["webSocketDebuggerUrl"].as_str())
            .map(str::to_string)
    }) else {
        return Err(fail(process, "the preview browser has no page".to_string()));
    };
    let ws = match tokio_tungstenite::connect_async(&ws_url).await {
        Ok((ws, _)) => ws,
        Err(e) => return Err(fail(process, format!("no connection to the preview: {e}"))),
    };
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink
                .send(tokio_tungstenite::tungstenite::Message::Text(text.into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let session = Arc::new(Session {
        conn: Conn {
            out: tx,
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        },
        inner: Mutex::new(Inner {
            root: root.map(Path::to_path_buf),
            url: "about:blank".to_string(),
            ..Default::default()
        }),
        loaded: Notify::new(),
        navigations: AtomicU64::new(0),
        agent: AtomicBool::new(false),
        opens: AtomicU64::new(0),
        acting: AtomicU64::new(0),
        phone_agent: AtomicBool::new(false),
        process: Mutex::new(Some(process)),
        emit,
    });
    let reader = Arc::clone(&session);
    tokio::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            if let Some(id) = value.get("id").and_then(Value::as_u64) {
                let tx = reader
                    .conn
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut p| p.remove(&id));
                if let Some(tx) = tx {
                    let result = match value.get("error") {
                        Some(e) => Err(e["message"].as_str().unwrap_or("error").to_string()),
                        None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(result);
                }
            } else if let Some(method) = value.get("method").and_then(Value::as_str) {
                reader.on_event(method, &value["params"]);
                // The panel's title follows the page, not only the model's
                // looks. Asked from a task of its own: the reader cannot
                // wait for an answer it has to read itself.
                if method == "Page.loadEventFired" {
                    let session = Arc::clone(&reader);
                    tokio::spawn(async move {
                        if let Ok(Value::String(title)) = session.eval("document.title").await {
                            session.inner().title = title;
                            session.emit_state();
                        }
                    });
                }
            }
        }
        // The browser went away: the preview is closed.
        reader.conn.close();
        let mine = SESSION
            .lock()
            .ok()
            .is_some_and(|s| s.as_ref().is_some_and(|s| Arc::ptr_eq(s, &reader)));
        if mine {
            close_now();
        }
    });
    let setup = async {
        let conn = &session.conn;
        for domain in [
            "Page.enable",
            "Runtime.enable",
            "Log.enable",
            "Network.enable",
        ] {
            conn.call(domain, json!({})).await?;
        }
        conn.call("Page.setDownloadBehavior", json!({ "behavior": "deny" }))
            .await?;
        conn.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": SAME_TAB }),
        )
        .await?;
        conn.call(
            "Fetch.enable",
            json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }] }),
        )
        .await?;
        let tree = conn.call("Page.getFrameTree", json!({})).await?;
        session.inner().main_frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        session.apply_viewport().await
    };
    if let Err(e) = setup.await {
        let process = session.process.lock().ok().and_then(|mut p| p.take());
        return Err((process, format!("the preview did not start: {e}")));
    }
    if let Ok(mut slot) = SESSION.lock() {
        *slot = Some(Arc::clone(&session));
    }
    session.emit_state();
    Ok(session)
}

fn close_now() {
    // What was allowed for a preview that ends here does not pass on.
    drop(take_allowed_ahead());
    let session = SESSION.lock().ok().and_then(|mut s| s.take());
    if let Some(session) = session {
        if let Some(process) = session.process.lock().ok().and_then(|mut p| p.take()) {
            process.end();
        }
        (session.emit)(
            "preview://state",
            json!(State {
                open: false,
                url: String::new(),
                title: String::new(),
                loading: false,
                phone: false,
                opens: 0,
            }),
        );
    }
}

/// Ends the preview with the app.
pub fn shutdown() {
    close_now();
}

impl Session {
    /// Goes to an address and waits for the page.
    async fn go(&self, url: &Url) -> Result<(), String> {
        let notified = self.loaded.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let result = self
            .conn
            .call("Page.navigate", json!({ "url": url.as_str() }))
            .await?;
        if let Some(error) = result.get("errorText").and_then(Value::as_str) {
            return Err(format!(
                "{url} could not be loaded: {error}{}",
                if error.contains("CONNECTION_REFUSED") {
                    " — does the server run?"
                } else {
                    ""
                }
            ));
        }
        // A move inside the open document (only the #fragment changes) loads
        // nothing: the protocol leaves `loaderId` out then, and the load
        // event this would wait for never comes.
        if result.get("loaderId").is_none() {
            tokio::time::sleep(Duration::from_millis(300)).await;
            return Ok(());
        }
        if tokio::time::timeout(LOAD_TIMEOUT, notified).await.is_err() && self.inner().loading {
            // The page never said it arrived. Say so in the log the model
            // reads, instead of letting it assume the page is there.
            self.log(format!("{url} did not finish loading"));
        }
        Ok(())
    }

    /// After a step: time for the page to react, and to load when it left.
    async fn settle(&self, before: u64) {
        tokio::time::sleep(Duration::from_millis(400)).await;
        if self.navigations.load(Ordering::Relaxed) != before && self.inner().loading {
            let notified = self.loaded.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner().loading {
                let _ = tokio::time::timeout(LOAD_TIMEOUT, notified).await;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    async fn eval(&self, expression: &str) -> Result<Value, String> {
        let result = self
            .conn
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(e) = result.get("exceptionDetails") {
            return Err(format!(
                "the page refused: {}",
                e["exception"]["description"]
                    .as_str()
                    .or_else(|| e["text"].as_str())
                    .unwrap_or("error")
            ));
        }
        Ok(result["result"]["value"].clone())
    }

    /// The page as text for the model, with what came in since the last step.
    async fn describe(&self) -> Result<String, String> {
        let page = self.eval(SNAPSHOT).await?;
        let title = page["title"].as_str().unwrap_or_default().to_string();
        self.inner().title.clone_from(&title);
        self.emit_state();
        let mut out = format!(
            "Page: {title}\nAddress: {}\nScrolled to {} of {} px, window {} px high{}\n---\n{}",
            page["url"].as_str().unwrap_or_default(),
            page["scroll"],
            page["height"],
            page["window"],
            if self.inner().phone {
                ", phone view"
            } else {
                ""
            },
            page["text"].as_str().unwrap_or_default()
        );
        if page["cut"].as_bool() == Some(true) {
            out.push_str("\n[the page goes on; scroll to see more]");
        }
        out.truncate(out.floor_char_boundary(MAX_PAGE_TEXT + 600));
        let lines: Vec<String> = {
            let mut inner = self.inner();
            let told = inner.told;
            inner.told = inner.log_seq;
            inner
                .log
                .iter()
                .filter(|(seq, _)| *seq > told)
                .map(|(_, l)| l.clone())
                .collect()
        };
        if !lines.is_empty() {
            out.push_str("\n---\nConsole and network since the last step:\n");
            let skip = lines.len().saturating_sub(MAX_LOG_PER_STEP);
            if skip > 0 {
                out.push_str(&format!("[{skip} earlier lines left out]\n"));
            }
            out.push_str(&lines[skip..].join("\n"));
        }
        Ok(out)
    }

    async fn screenshot(&self) -> Result<String, String> {
        let shot = self
            .conn
            .call(
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": 70 }),
            )
            .await?;
        shot["data"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "no screenshot".to_string())
    }

    /// The middle of a numbered element, scrolled into view.
    async fn locate(&self, n: u64) -> Result<(f64, f64, Value), String> {
        let found = self
            .eval(&format!(
                "((n) => {{ const el = (window.__nornRefs || [])[n]; \
                 if (!el || !el.isConnected) return null; \
                 el.scrollIntoView({{ block: 'center', inline: 'center' }}); \
                 const r = el.getBoundingClientRect(); \
                 return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, \
                 password: el.type === 'password', tag: el.tagName }}; }})({n})"
            ))
            .await?;
        if found.is_null() {
            return Err(format!(
                "there is no element [{n}] on the page now; look at the page again"
            ));
        }
        Ok((
            found["x"].as_f64().unwrap_or_default(),
            found["y"].as_f64().unwrap_or_default(),
            found,
        ))
    }

    async fn click_at(&self, x: f64, y: f64) -> Result<(), String> {
        // The picture has no cursor: the panel draws the model's own, and
        // the user sees where it goes before it clicks.
        (self.emit)("preview://pointer", json!({ "x": x, "y": y }));
        tokio::time::sleep(Duration::from_millis(450)).await;
        for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
            self.conn
                .call(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": kind, "x": x, "y": y, "button": "left",
                        "buttons": buttons, "clickCount": 1
                    }),
                )
                .await?;
        }
        Ok(())
    }

    async fn key(&self, key: &str) -> Result<(), String> {
        let (code, keycode, text) = key_info(key)
            .ok_or_else(|| format!("unknown key {key}; use Enter, Tab, Escape, arrows, …"))?;
        for kind in ["keyDown", "keyUp"] {
            let mut params = json!({
                "type": kind, "key": key, "code": code,
                "windowsVirtualKeyCode": keycode, "nativeVirtualKeyCode": keycode
            });
            if kind == "keyDown" && !text.is_empty() {
                params["text"] = json!(text);
            }
            self.conn.call("Input.dispatchKeyEvent", params).await?;
        }
        Ok(())
    }
}

fn key_info(key: &str) -> Option<(&'static str, u32, &'static str)> {
    Some(match key {
        "Enter" => ("Enter", 13, "\r"),
        "Tab" => ("Tab", 9, ""),
        "Escape" => ("Escape", 27, ""),
        "Backspace" => ("Backspace", 8, ""),
        "Delete" => ("Delete", 46, ""),
        "ArrowUp" => ("ArrowUp", 38, ""),
        "ArrowDown" => ("ArrowDown", 40, ""),
        "ArrowLeft" => ("ArrowLeft", 37, ""),
        "ArrowRight" => ("ArrowRight", 39, ""),
        "PageUp" => ("PageUp", 33, ""),
        "PageDown" => ("PageDown", 34, ""),
        "Home" => ("Home", 36, ""),
        "End" => ("End", 35, ""),
        " " | "Space" => ("Space", 32, " "),
        _ => return None,
    })
}

// ---------------------------------------------------------------- model tools

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "preview_open".to_string(),
            description: "Open a web page in the preview beside the chat, where the user \
                          watches: a local server address (http://localhost:5173), a file \
                          of the project (index.html) or another site, which the user is \
                          asked to allow. Returns the page as text with numbered elements."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Address or project file" },
                    "device": { "type": "string", "enum": ["desktop", "phone"], "description": "View, default desktop" }
                },
                "required": ["url"]
            }),
        },
        ToolSpec {
            name: "preview_look".to_string(),
            description: "Look at the page in the preview again: its text with numbered \
                          elements, new console and network messages and, when you can see \
                          images, a screenshot."
                .to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolSpec {
            name: "preview_act".to_string(),
            description: "Use the page in the preview like a person: `click` an element, \
                          `type` text into a field (replaces its content; `submit` presses \
                          Enter after), `press` a key, `scroll` up or down, go `back` or \
                          `forward`, `reload`, or switch the `device` between desktop and \
                          phone. `ref` is an element's number from the last look. Returns \
                          the page afterwards."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["click", "type", "press", "scroll", "back", "forward", "reload", "device"] },
                    "ref": { "type": "integer", "description": "Element number for click and type" },
                    "text": { "type": "string", "description": "What to type, or for select fields the option" },
                    "submit": { "type": "boolean", "description": "Press Enter after typing" },
                    "key": { "type": "string", "description": "Enter, Tab, Escape, Backspace, ArrowUp, ArrowDown, PageDown, …" },
                    "direction": { "type": "string", "enum": ["up", "down"] },
                    "device": { "type": "string", "enum": ["desktop", "phone"] }
                },
                "required": ["action"]
            }),
        },
    ]
}

pub fn is_tool(name: &str) -> bool {
    matches!(name, "preview_open" | "preview_look" | "preview_act")
}

fn args_of(arguments: &str) -> Result<Value, String> {
    serde_json::from_str(arguments)
        .map_err(|e| format!("malformed tool call: invalid arguments: {e}"))
}

/// The site the user has to allow before this call, if any.
pub fn approval_target(name: &str, arguments: &str, root: &Path) -> Result<Option<String>, String> {
    let session = current();
    let allowed = |url: &Url| {
        session.as_ref().is_some_and(|s| may_use(url, &s.inner())) || is_local(url, Some(root))
    };
    if name == "preview_open" {
        let args = args_of(arguments)?;
        let given = args["url"].as_str().unwrap_or_default();
        let url = address(given, Some(root), true)?;
        if url.scheme() == "file" && !is_local(&url, Some(root)) {
            return Err("only files of the open project open in the preview".to_string());
        }
        return Ok((!allowed(&url)).then(|| url.to_string()));
    }
    let Some(session) = session.as_ref() else {
        return Ok(None);
    };
    let here = session.inner().url.clone();
    match Url::parse(&here) {
        Ok(url) if url.scheme() == "file" && !is_local(&url, Some(root)) => Err(
            "the preview shows a file outside the open project; open a page of the project first"
                .to_string(),
        ),
        // Only real sites ask; the browser's own error page is no site.
        Ok(url) if matches!(url.scheme(), "http" | "https") && !allowed(&url) => {
            Ok(Some(url.to_string()))
        }
        _ => Ok(None),
    }
}

/// The user allowed the site: for the rest of the preview session.
pub fn allow(url: &str) {
    let Some(host) = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    else {
        return;
    };
    match current() {
        Some(session) => {
            session.inner().allowed.insert(host);
        }
        // No preview yet — the call that was just allowed starts it. Kept
        // for that session, or its first request would be stopped and the
        // user asked a second time.
        None => {
            if let Ok(mut ahead) = ALLOWED_AHEAD.lock() {
                ahead.insert(host);
            }
        }
    }
}

/// Runs a preview tool; the second value is a screenshot for vision models.
pub async fn execute(
    app: &AppHandle,
    name: &str,
    arguments: &str,
    root: &Path,
    vision: bool,
) -> Result<(String, Option<String>), String> {
    execute_inner(
        emitter(app),
        &profile_base(app)?,
        name,
        arguments,
        root,
        vision,
    )
    .await
}

/// The tool body, split from [`execute`] so the manual browser test runs with
/// a fake emitter and a profile folder of its own.
async fn execute_inner(
    emit: Emit,
    base: &Path,
    name: &str,
    arguments: &str,
    root: &Path,
    vision: bool,
) -> Result<(String, Option<String>), String> {
    let args = args_of(arguments)?;
    let session = if name == "preview_open" {
        ensure(emit, base, Some(root)).await?
    } else {
        current()
            .ok_or_else(|| "the preview is not open; open a page with preview_open".to_string())?
    };
    session.agent.store(true, Ordering::Relaxed);
    let _acting = Acting::start(&session.acting);
    match name {
        "preview_open" => {
            let url = address(args["url"].as_str().unwrap_or_default(), Some(root), true)?;
            let phone = args["device"].as_str() == Some("phone");
            if phone != session.inner().phone {
                session.inner().phone = phone;
                session.apply_viewport().await?;
            }
            session.opens.fetch_add(1, Ordering::Relaxed);
            session.go(&url).await?;
            let text = session.describe().await?;
            let shot = if vision {
                session.screenshot().await.ok()
            } else {
                None
            };
            Ok((text, shot))
        }
        "preview_look" => {
            let text = session.describe().await?;
            let shot = if vision {
                session.screenshot().await.ok()
            } else {
                None
            };
            Ok((text, shot))
        }
        "preview_act" => {
            let before = session.navigations.load(Ordering::Relaxed);
            act(&session, &args).await?;
            session.settle(before).await;
            Ok((session.describe().await?, None))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

async fn act(session: &Session, args: &Value) -> Result<(), String> {
    let action = args["action"].as_str().unwrap_or_default();
    let element = || {
        args["ref"]
            .as_u64()
            .or_else(|| {
                args["ref"]
                    .as_str()?
                    .trim()
                    .trim_matches(['[', ']'])
                    .parse()
                    .ok()
            })
            .ok_or_else(|| format!("{action} needs `ref`, an element number from the last look"))
    };
    match action {
        "click" => {
            let (x, y, _) = session.locate(element()?).await?;
            session.click_at(x, y).await
        }
        "type" => {
            let n = element()?;
            let text = args["text"].as_str().unwrap_or_default();
            let (x, y, found) = session.locate(n).await?;
            if found["password"].as_bool() == Some(true) {
                let here = Url::parse(&session.inner().url).ok();
                let root = session.inner().root.clone();
                if !here.is_some_and(|u| is_local(&u, root.as_deref())) {
                    return Err(
                        "Norn Studio does not type into password fields of other sites; the user \
                         has to do that"
                            .to_string(),
                    );
                }
            }
            if found["tag"] == "SELECT" {
                let picked = session
                    .eval(&format!(
                        "((n, want) => {{ const el = window.__nornRefs[n]; \
                         const o = Array.from(el.options).find((o) => o.text.trim() === want || o.value === want); \
                         if (!o) return false; el.value = o.value; \
                         el.dispatchEvent(new Event('input', {{ bubbles: true }})); \
                         el.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})({n}, {})",
                        json!(text)
                    ))
                    .await?;
                if picked != json!(true) {
                    return Err(format!("the field has no option {text}"));
                }
                return Ok(());
            }
            session.click_at(x, y).await?;
            session
                .eval(&format!(
                    "((n) => {{ const el = window.__nornRefs[n]; el.focus(); \
                     if (el.select) el.select(); \
                     else if (el.isContentEditable) document.execCommand('selectAll'); }})({n})"
                ))
                .await?;
            if text.is_empty() {
                session.key("Backspace").await?;
            } else {
                session
                    .conn
                    .call("Input.insertText", json!({ "text": text }))
                    .await?;
            }
            if args["submit"].as_bool() == Some(true) {
                session.key("Enter").await?;
            }
            Ok(())
        }
        "press" => session.key(args["key"].as_str().unwrap_or_default()).await,
        "scroll" => {
            let v = session.viewport();
            let down = args["direction"].as_str() != Some("up");
            let step = f64::from(v.height) * 0.8;
            session
                .conn
                .call(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseWheel",
                        "x": f64::from(v.width) / 2.0, "y": f64::from(v.height) / 2.0,
                        "deltaX": 0, "deltaY": if down { step } else { -step }
                    }),
                )
                .await
                .map(|_| ())
        }
        "back" | "forward" => history_step(session, action == "back").await,
        "reload" => session
            .conn
            .call("Page.reload", json!({}))
            .await
            .map(|_| ()),
        "device" => {
            session.inner().phone = args["device"].as_str() == Some("phone");
            session.apply_viewport().await?;
            session.emit_state();
            Ok(())
        }
        other => Err(format!("unknown action {other}")),
    }
}

async fn history_step(session: &Session, back: bool) -> Result<(), String> {
    let history = session
        .conn
        .call("Page.getNavigationHistory", json!({}))
        .await?;
    let at = history["currentIndex"].as_i64().unwrap_or(0);
    let to = if back { at - 1 } else { at + 1 };
    let entry = history["entries"]
        .as_array()
        .and_then(|e| usize::try_from(to).ok().and_then(|i| e.get(i)))
        .ok_or_else(|| "there is no page to go to".to_string())?;
    session
        .conn
        .call(
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry["id"] }),
        )
        .await
        .map(|_| ())
}

// ---------------------------------------------------------------- the panel

/// The user opens an address in the panel.
#[tauri::command]
pub async fn preview_open(app: AppHandle, url: String, root: Option<String>) -> Result<(), String> {
    let root = root.map(PathBuf::from);
    let session = match ensure(emitter(&app), &profile_base(&app)?, root.as_deref()).await {
        Ok(session) => session,
        // The user closed it again before it was up: nothing to report.
        Err(e) if e == CLOSED_EARLY => return Ok(()),
        Err(e) => return Err(e),
    };
    session.agent.store(false, Ordering::Relaxed);
    if url.trim().is_empty() {
        return Ok(());
    }
    let target = address(&url, root.as_deref(), false)?;
    session.opens.fetch_add(1, Ordering::Relaxed);
    let result = session
        .conn
        .call("Page.navigate", json!({ "url": target.as_str() }))
        .await?;
    match result.get("errorText").and_then(Value::as_str) {
        Some(error) => Err(format!("{target}: {error}")),
        None => Ok(()),
    }
}

#[tauri::command]
pub async fn preview_nav(action: String) -> Result<(), String> {
    let session = current().ok_or_else(|| CLOSED.to_string())?;
    session.agent.store(false, Ordering::Relaxed);
    match action.as_str() {
        "back" | "forward" => history_step(&session, action == "back").await,
        "reload" => session
            .conn
            .call("Page.reload", json!({}))
            .await
            .map(|_| ()),
        _ => Err(format!("unknown action {action}")),
    }
}

/// The panel's size, for the desktop view.
#[tauri::command]
pub async fn preview_resize(width: u32, height: u32, scale: f64) -> Result<(), String> {
    let Some(session) = current() else {
        return Ok(());
    };
    let next = Viewport {
        width: width.clamp(200, 4000),
        height: height.clamp(200, 4000),
        scale: scale.clamp(0.5, 3.0),
        mobile: false,
    };
    let changed = {
        let mut inner = session.inner();
        let changed = inner.panel != Some(next) && !inner.phone;
        inner.panel = Some(next);
        changed
    };
    if changed {
        session.apply_viewport().await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn preview_device(phone: bool) -> Result<(), String> {
    let session = current().ok_or_else(|| CLOSED.to_string())?;
    session.inner().phone = phone;
    session.apply_viewport().await?;
    session.emit_state();
    Ok(())
}

/// The user's mouse and keys, passed on field by field.
#[tauri::command]
pub async fn preview_input(event: Value) -> Result<(), String> {
    let session = current().ok_or_else(|| CLOSED.to_string())?;
    if is_user_act(&event) {
        session.agent.store(false, Ordering::Relaxed);
    }
    let pick = |keys: &[&str]| {
        let mut out = serde_json::Map::new();
        for key in keys {
            if let Some(v) = event.get(*key) {
                out.insert((*key).to_string(), v.clone());
            }
        }
        Value::Object(out)
    };
    let (method, params) = match event["kind"].as_str() {
        Some("mouse") => (
            "Input.dispatchMouseEvent",
            pick(&[
                "type",
                "x",
                "y",
                "button",
                "buttons",
                "clickCount",
                "modifiers",
            ]),
        ),
        Some("wheel") => {
            let mut p = pick(&["x", "y", "deltaX", "deltaY", "modifiers"]);
            p["type"] = json!("mouseWheel");
            ("Input.dispatchMouseEvent", p)
        }
        Some("key") => (
            "Input.dispatchKeyEvent",
            pick(&[
                "type",
                "key",
                "code",
                "text",
                "windowsVirtualKeyCode",
                "nativeVirtualKeyCode",
                "modifiers",
            ]),
        ),
        Some("text") => ("Input.insertText", pick(&["text"])),
        _ => return Err("unknown input".to_string()),
    };
    session.conn.call(method, params).await.map(|_| ())
}

/// What lies at a point of the page, for the user to show it to the model:
/// a selector that finds it again, its tag and the start of its text.
const PICK: &str = r#"((x, y) => {
  const el = document.elementFromPoint(x, y);
  if (!el) return null;
  const esc = (s) => (window.CSS && CSS.escape ? CSS.escape(s) : s);
  const step = (e) => {
    if (e.id) return '#' + esc(e.id);
    let s = e.tagName.toLowerCase();
    const same = e.parentElement
      ? [...e.parentElement.children].filter((c) => c.tagName === e.tagName)
      : [];
    if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(e) + 1) + ')';
    return s;
  };
  const path = [];
  for (let e = el; e && e.nodeType === 1 && e !== document.documentElement; e = e.parentElement) {
    path.unshift(step(e));
    if (e.id) break;
  }
  const r = el.getBoundingClientRect();
  const open = el.cloneNode(false).outerHTML.replace(/<\/[^>]+>$/, '');
  return {
    selector: path.join(' > '),
    html: open.slice(0, 300),
    text: (el.innerText || el.value || el.alt || '').trim().replace(/\s+/g, ' ').slice(0, 200),
    x: r.left, y: r.top, width: r.width, height: r.height
  };
})"#;

/// The element at a point of the page; null where there is none.
#[tauri::command]
pub async fn preview_pick(x: f64, y: f64) -> Result<Value, String> {
    let session = current().ok_or_else(|| CLOSED.to_string())?;
    if !x.is_finite() || !y.is_finite() {
        return Err("no such point".to_string());
    }
    session.eval(&format!("{PICK}({x}, {y})")).await
}

#[tauri::command]
pub fn preview_close() {
    CLOSES.fetch_add(1, Ordering::Relaxed);
    close_now();
}

#[tauri::command]
pub fn preview_status() -> Option<Value> {
    current().map(|s| serde_json::to_value(s.state()).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_local_pages() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<h1>x</h1>").unwrap();
        let root = Some(dir.path());
        assert_eq!(
            address("localhost:5173/a", root, true).unwrap().as_str(),
            "http://localhost:5173/a"
        );
        let file = address("index.html", root, true).unwrap();
        assert_eq!(file.scheme(), "file");
        assert!(is_local(&file, root));
        assert!(address("../x.html", root, true).is_err());
        assert!(address("javascript:alert(1)", root, true).is_err());
        assert_eq!(
            address("example.com", root, true).unwrap().as_str(),
            "https://example.com/"
        );
        for local in [
            "http://localhost:3000",
            "http://127.0.0.1/",
            "http://[::1]:8080",
            "http://app.localhost",
        ] {
            assert!(is_local(&Url::parse(local).unwrap(), None), "{local}");
        }
        for foreign in [
            "https://example.com",
            "http://192.168.0.1",
            "http://localhost.evil.com",
        ] {
            assert!(!is_local(&Url::parse(foreign).unwrap(), None), "{foreign}");
        }
        let mut inner = Inner::default();
        let site = Url::parse("https://Example.com/x").unwrap();
        assert!(!may_use(&site, &inner));
        inner.allowed.insert("example.com".into());
        assert!(may_use(&site, &inner));
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("o.html"), "x").unwrap();
        let other = Url::from_file_path(outside.path().join("o.html")).unwrap();
        assert!(!is_local(&other, root));
    }

    /// Starts the browser of this computer: run by hand with --ignored.
    #[tokio::test]
    #[ignore]
    async fn the_model_uses_a_local_page() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("index.html"),
            r#"<h1>Kontakt</h1><input id="n" placeholder="Name">
<button onclick="document.getElementById('out').textContent='Hallo '+document.getElementById('n').value; console.error('kaputt')">Senden</button>
<p id="out"></p><a href="https://example.com/">fremd</a>"#,
        )
        .unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&frames);
        let emit: Emit = Arc::new(move |event, _| {
            if event == "preview://frame" {
                seen.fetch_add(1, Ordering::Relaxed);
            }
        });
        let root = dir.path();
        let prof = tempfile::tempdir().unwrap();
        let run = |name: &'static str, args: Value| {
            let emit = Arc::clone(&emit);
            let base = prof.path();
            async move { execute_inner(emit, base, name, &args.to_string(), root, true).await }
        };
        assert_eq!(
            approval_target(
                "preview_open",
                &json!({ "url": "index.html" }).to_string(),
                root
            )
            .unwrap(),
            None
        );
        let (page, shot) = run("preview_open", json!({ "url": "index.html" }))
            .await
            .unwrap();
        println!("{page}");
        assert!(page.contains("# Kontakt"), "{page}");
        assert!(shot.is_some_and(|s| s.len() > 1000));
        let field = page.lines().find(|l| l.contains("input text")).unwrap();
        let n: u64 = field[1..field.find(']').unwrap()].parse().unwrap();
        run(
            "preview_act",
            json!({ "action": "type", "ref": n, "text": "Norn" }),
        )
        .await
        .unwrap();
        let button = page.lines().find(|l| l.contains("\"Senden\"")).unwrap();
        let b: u64 = button[1..button.find(']').unwrap()].parse().unwrap();
        let (after, _) = run("preview_act", json!({ "action": "click", "ref": b }))
            .await
            .unwrap();
        println!("{after}");
        assert!(after.contains("Hallo Norn"), "{after}");
        assert!(after.contains("console.error: kaputt"), "{after}");
        let link = after.lines().find(|l| l.contains("fremd")).unwrap();
        let l: u64 = link[1..link.find(']').unwrap()].parse().unwrap();
        let (blocked, _) = run("preview_act", json!({ "action": "click", "ref": l }))
            .await
            .unwrap();
        println!("{blocked}");
        assert!(
            blocked.contains("blocked: the page led to https://example.com/"),
            "{blocked}"
        );
        assert_eq!(
            approval_target(
                "preview_open",
                &json!({ "url": "https://example.com" }).to_string(),
                root
            )
            .unwrap(),
            Some("https://example.com/".to_string())
        );
        let (phone, _) = run(
            "preview_act",
            json!({ "action": "device", "device": "phone" }),
        )
        .await
        .unwrap();
        assert!(phone.contains("phone view"), "{phone}");
        assert!(frames.load(Ordering::Relaxed) > 0);
        shutdown();
    }

    #[test]
    fn a_missing_project_file_is_no_site() {
        let dir = tempfile::tempdir().unwrap();
        let root = Some(dir.path());
        for missing in ["index.html", "README.md", "page.php?x=1", "app.js#top"] {
            let err = address(missing, root, true).unwrap_err();
            assert!(err.contains("was not found in the project"), "{err}");
        }
        // Sites, also with a file in their path, stay sites.
        assert_eq!(
            address("example.com/index.html", root, true)
                .unwrap()
                .as_str(),
            "https://example.com/index.html"
        );
        assert!(address("example.org", root, false).is_ok());
    }

    #[test]
    fn only_deliberate_input_counts_as_the_users_move() {
        let mouse = |kind: &str| json!({ "kind": "mouse", "type": kind });
        assert!(!is_user_act(&mouse("mouseMoved")));
        assert!(!is_user_act(&json!({ "kind": "wheel", "deltaY": 40 })));
        assert!(is_user_act(&mouse("mousePressed")));
        assert!(is_user_act(&mouse("mouseReleased")));
        assert!(is_user_act(&json!({ "kind": "key", "type": "keyDown" })));
        assert!(is_user_act(&json!({ "kind": "text", "text": "a" })));
        assert!(!is_user_act(&json!({ "kind": "other" })));

        let steps = AtomicU64::new(0);
        {
            let _one = Acting::start(&steps);
            let _two = Acting::start(&steps);
            assert_eq!(steps.load(Ordering::Relaxed), 2);
        }
        assert_eq!(steps.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_site_allowed_before_the_start_waits_for_the_session() {
        // No preview runs in the unit tests: the host is kept for the next.
        allow("https://Example.com/path");
        assert!(take_allowed_ahead().contains("example.com"));
        assert!(take_allowed_ahead().is_empty());
        allow("not an address");
        assert!(take_allowed_ahead().is_empty());
    }

    #[test]
    fn leftover_profiles_are_swept_and_nothing_else() {
        let base = tempfile::tempdir().unwrap();
        let stale = base.path().join("norn-preview-abc123");
        std::fs::create_dir_all(stale.join("Default")).unwrap();
        std::fs::write(stale.join("Default/Cookies"), "x").unwrap();
        std::fs::create_dir(base.path().join("other")).unwrap();
        std::fs::write(base.path().join("norn-preview-file"), "x").unwrap();
        sweep_stale_profiles(base.path());
        assert!(!stale.exists());
        assert!(base.path().join("other").is_dir());
        assert!(base.path().join("norn-preview-file").is_file());
    }

    #[test]
    fn favicon_probes_are_no_page_faults() {
        assert!(is_favicon_probe("http://localhost:5173/favicon.ico"));
        assert!(!is_favicon_probe("http://localhost:5173/img/favicon.ico"));
        assert!(!is_favicon_probe("http://localhost:5173/app.js"));
    }

    #[test]
    fn keys_carry_codes() {
        assert_eq!(key_info("Enter"), Some(("Enter", 13, "\r")));
        assert!(key_info("F13").is_none());
    }
}
