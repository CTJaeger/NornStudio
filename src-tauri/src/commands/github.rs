//! Phase 2b — GitHub auth + clone.
//!
//! The token lives only inside Rust: it is stored through the same vault as
//! provider keys (provider id `github`, see commands/keys.rs), read back only
//! here, and handed to libgit2 through the credential callback — never in
//! argv, environment, URLs or error strings, and never across IPC to the
//! frontend, which sees presence booleans and the verified login. The `gh`
//! CLI import is the same shape: `gh auth token` runs here, its stdout is
//! stored here, and only the verified login crosses IPC.
//!
//! Posture mirrors commands/web.rs: the user-configured base URL is validated
//! (scheme, no embedded credentials), the HTTP client has a timeout, no
//! automatic redirects (a redirect would carry the bearer token to another
//! host), a User-Agent, and capped body reads.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use git2::{Cred, FetchOptions, RemoteCallbacks, build::RepoBuilder};
use tokio::io::AsyncReadExt;

use crate::commands::{exec, keys};

/// Vault provider id for the GitHub token — the same service namespace as
/// chat provider keys (`ai-studio:{provider_id}`), so no new storage code.
const TOKEN_PROVIDER: &str = "github";
/// Upper bound on one API call.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on the `gh` probe / credential read.
const GH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// The repo picker's list, most recently pushed first: read page by page so
/// accounts with organizations reach their older repositories too.
const MAX_LIST_REPOS: usize = 300;
const REPOS_PER_PAGE: usize = 100;
/// The repo list is the largest body read here; a broken or hostile response
/// must not force a large allocation before the cap fires.
const MAX_BODY_BYTES: usize = 1 << 20;
/// One page of 100 full repository objects sits close to 1 MiB.
const MAX_REPO_PAGE_BYTES: usize = 2 << 20;
/// Same-origin redirects followed for one GET (a renamed repository).
const MAX_REDIRECTS: usize = 3;
/// PATs are a few hundred characters; the cap only rejects paste accidents.
const MAX_TOKEN_CHARS: usize = 1024;
/// `gh auth token` output is small; the cap keeps a wedged child from growing
/// the buffer.
const GH_OUTPUT_CAP: usize = 8 * 1024;
/// Logins are display strings; cap them so one odd API record cannot force a
/// huge UI string.
const MAX_DISPLAY_CHARS: usize = 100;
const USER_AGENT: &str = concat!("NornStudio/", env!("CARGO_PKG_VERSION"));

#[derive(serde::Serialize)]
pub struct GithubAuthStatus {
    /// True when a token is stored for provider `github`. A locked vaultfile
    /// surfaces as an Err (the UI then offers the unlock prompt), never as a
    /// silent "no token".
    pub token_present: bool,
    /// True when the `gh` CLI is on PATH — offers one-click import of its
    /// credential.
    pub gh_present: bool,
}

#[derive(serde::Serialize, Clone)]
pub struct GithubUser {
    pub login: String,
    pub name: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct GithubRepo {
    pub name: String,
    pub full_name: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub clone_url: String,
    #[serde(default)]
    pub ssh_url: String,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub pushed_at: Option<String>,
}

/// An API failure with the HTTP status kept separate: callers act on 401
/// (delete a dead token) differently from network errors (keep it).
struct ApiError {
    status: Option<u16>,
    msg: String,
}

// -- pure validation (unit-tested without network or vault) ----------------

fn validate_base_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    let url =
        reqwest::Url::parse(trimmed).map_err(|_| format!("`{trimmed}` is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("`{trimmed}` is not an http(s) URL"));
    }
    // Credentials in the base URL would leak into every request line and into
    // any error that quotes the URL.
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the base URL must not embed credentials".to_string());
    }
    Ok(url)
}

fn validate_clone_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    // The scp-style form (git@host:path) is what people paste and what git
    // accepts, but reqwest cannot parse it. Normalize it to ssh:// so one
    // validated value serves the scheme check, the host match and libgit2.
    let owned;
    let candidate = match trimmed.split_once('@') {
        Some((user, hostpath)) if !trimmed.starts_with("ssh://") => {
            let (host, path) = hostpath
                .split_once(':')
                .filter(|(h, p)| !h.is_empty() && !p.is_empty())
                .ok_or_else(|| format!("`{trimmed}` is not a valid clone URL"))?;
            if !user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err(format!("`{trimmed}` is not a valid clone URL"));
            }
            owned = format!("ssh://{user}@{host}/{path}");
            owned.as_str()
        }
        _ => trimmed,
    };
    let url =
        reqwest::Url::parse(candidate).map_err(|_| format!("`{trimmed}` is not a valid URL"))?;
    match url.scheme() {
        // http is refused: the token would cross in plaintext. ssh authenticates
        // through the user's identity key or agent, never through the vault.
        "https" | "ssh" | "file" => {}
        other => {
            return Err(format!(
                "clone URL scheme `{other}` is not supported — use https (token), ssh (key) or file (local)"
            ));
        }
    }
    if url.password().is_some() {
        return Err("the clone URL must not embed a password".to_string());
    }
    // Only the ssh form carries a username; an https username is a stray
    // credential the vault token must never sit next to.
    if url.scheme() != "ssh" && !url.username().is_empty() {
        return Err("the clone URL must not embed a username".to_string());
    }
    Ok(url)
}

/// API root for a base URL: the public API host for github.com, the base as-is
/// when it already names an API path, `/api/v3` appended otherwise (GitHub
/// Enterprise convention).
fn api_root(base: &reqwest::Url) -> String {
    let root = base.as_str().trim_end_matches('/').to_string();
    let host = base.host_str().unwrap_or("");
    if host == "github.com" || host == "www.github.com" {
        return "https://api.github.com".to_string();
    }
    if host == "api.github.com" || root.ends_with("/api") || root.contains("/api/v") {
        return root;
    }
    format!("{root}/api/v3")
}

/// Validates a pasted token. The error strings never quote the input: a token
/// in an error message would end up in logs and the status bar.
fn sanitize_token(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("the token is empty".to_string());
    }
    if t.chars().count() > MAX_TOKEN_CHARS {
        return Err(format!(
            "the token is longer than {MAX_TOKEN_CHARS} characters"
        ));
    }
    if t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        // Whitespace means a paste accident; control characters must never
        // reach a header.
        return Err("the token contains whitespace or control characters".to_string());
    }
    Ok(t.to_string())
}

fn validate_target(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    if !p.is_absolute() {
        return Err("the clone target must be an absolute path".to_string());
    }
    let parent = p
        .parent()
        .filter(|parent| parent.is_dir())
        .ok_or_else(|| format!("the clone target's parent does not exist: {}", p.display()))?;
    let _ = parent;
    // A symlink at the target must never be cloned through: a link planted in
    // the workspace could point libgit2's writes outside it.
    if p.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return Err(format!("the clone target is a symlink: {}", p.display()));
    }
    // An existing non-empty target is refused with a clear message instead of
    // libgit2's generic "already exists and is not an empty directory".
    if p.symlink_metadata().is_ok() && p.read_dir().map(|mut d| d.next().is_some()).unwrap_or(true)
    {
        return Err(format!(
            "the clone target already exists and is not empty: {}",
            p.display()
        ));
    }
    Ok(p.to_path_buf())
}

// -- io helpers -------------------------------------------------------------

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        // No redirect follow: the bearer token must not be replayed against a
        // host the user did not configure.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("http client: {e}"))
}

async fn read_body_capped(resp: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("reading the API response failed: {e}"))?;
        if out.len() + chunk.len() > cap {
            return Err(format!("the API response exceeded the {cap} byte cap"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Reads a child pipe with a cap (a wedged child must not grow the buffer).
async fn read_capped_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut r: R,
    cap: usize,
) -> Result<String, String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = r
            .read(&mut chunk)
            .await
            .map_err(|e| format!("reading command output failed: {e}"))?;
        if n == 0 {
            break;
        }
        if buf.len() + n > cap {
            return Err(format!("command output exceeded the {cap} byte cap"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(buf).map_err(|_| "command output was not valid UTF-8".to_string())
}

async fn api_get(
    token: &str,
    base: &reqwest::Url,
    path_query: &str,
) -> Result<serde_json::Value, ApiError> {
    api_request(token, base, path_query, None, MAX_BODY_BYTES).await
}

/// The shared request path: bearer header, no redirects, capped body read and
/// the status mapping every command relies on. `body` turns it into a POST.
async fn api_request(
    token: &str,
    base: &reqwest::Url,
    path_query: &str,
    body: Option<&serde_json::Value>,
    cap: usize,
) -> Result<serde_json::Value, ApiError> {
    let mut url = format!("{}{}", api_root(base), path_query);
    let client = client().map_err(|e| ApiError {
        status: None,
        msg: e,
    })?;
    let mut hops = 0;
    let resp = loop {
        let req = match body {
            Some(b) => client.post(&url).json(b),
            None => client.get(&url),
        };
        let resp = req.bearer_auth(token).send().await.map_err(|e| ApiError {
            status: None,
            // The URL carries no credential (bearer is a header), so quoting
            // the failing request is safe.
            msg: format!("the request to {url} failed: {e}"),
        })?;
        // A renamed or transferred repository answers with a redirect to its
        // new API path. Followed by hand, for reads only and only within the
        // same origin: the token never travels to another host.
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok());
        match same_origin_redirect(&url, resp.status().as_u16(), location) {
            Some(next) if body.is_none() && hops < MAX_REDIRECTS => {
                url = next;
                hops += 1;
            }
            _ => break resp,
        }
    };
    let status = resp.status().as_u16();
    // The answer arrived, it was only too large: an HTTP failure, not a
    // network one.
    let body = read_body_capped(resp, cap).await.map_err(|e| ApiError {
        status: Some(status),
        msg: e,
    })?;
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| ApiError {
        status: Some(status),
        msg: format!("the API returned a non-JSON response (HTTP {status})"),
    })?;
    match status {
        200..=299 => Ok(value),
        401 => Err(ApiError {
            status: Some(status),
            msg: "GitHub rejected the token (401) — check that it is valid and carries the scopes this feature needs".to_string(),
        }),
        403 | 429 => {
            // GitHub's own error body says whether this is a rate limit or a
            // scope/permission refusal; keep it (capped) so map_failure can
            // tell them apart. It never contains the bearer token.
            let detail = value
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .chars()
                .take(200)
                .collect::<String>();
            let msg = if detail.to_ascii_lowercase().contains("rate limit") {
                "the API rate limit is exhausted — wait for the reset and try again".to_string()
            } else {
                format!("the API refused the request (HTTP {status}): {detail}")
            };
            Err(ApiError {
                status: Some(status),
                msg,
            })
        }
        other => {
            // A 4xx carries the reason in the body ("Validation Failed",
            // field/code pairs); a bare status number is useless to the user.
            // GitHub's body never repeats the bearer token.
            let mut msg = format!("the API returned HTTP {other}");
            if let Some(m) = value.get("message").and_then(|v| v.as_str()) {
                let m = m.chars().take(200).collect::<String>();
                if !m.is_empty() {
                    msg.push_str(": ");
                    msg.push_str(&m);
                }
            }
            let fields: Vec<String> = value
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .take(3)
                        .filter_map(|e| {
                            let field = e.get("field").and_then(|v| v.as_str()).unwrap_or("");
                            let code = e.get("code").and_then(|v| v.as_str()).unwrap_or("");
                            let pair = format!("{field} {code}").trim().to_string();
                            if pair.is_empty() {
                                None
                            } else {
                                Some(pair)
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !fields.is_empty() {
                msg.push_str(&format!(" — {}", fields.join(", ")));
            }
            Err(ApiError {
                status: Some(other),
                msg,
            })
        }
    }
}

/// The target of a redirect answer when it stays on the origin (scheme, host
/// and port) of the request; None for every other answer.
fn same_origin_redirect(current: &str, status: u16, location: Option<&str>) -> Option<String> {
    if !matches!(status, 301 | 302 | 307 | 308) {
        return None;
    }
    let current = reqwest::Url::parse(current).ok()?;
    let next = current.join(location?).ok()?;
    (next.origin() == current.origin() && next.username().is_empty() && next.password().is_none())
        .then(|| next.to_string())
}

/// Adds one page of a list answer to `out`: the entries `keep` accepts, up
/// to `max_items`. True when a further page is worth asking for.
fn take_page(
    out: &mut Vec<serde_json::Value>,
    page: &serde_json::Value,
    per_page: usize,
    max_items: usize,
    keep: fn(&serde_json::Value) -> bool,
) -> bool {
    let Some(entries) = page.as_array() else {
        return false;
    };
    for entry in entries.iter().filter(|e| keep(e)) {
        if out.len() == max_items {
            break;
        }
        out.push(entry.clone());
    }
    out.len() < max_items && entries.len() >= per_page
}

/// Reads a list endpoint page by page until `max_items` kept entries are
/// there, the list ends or `MAX_PAGES` pages were read.
async fn api_get_pages(
    token: &str,
    base: &reqwest::Url,
    path_query: &str,
    per_page: usize,
    max_items: usize,
    cap: usize,
    keep: fn(&serde_json::Value) -> bool,
) -> Result<Vec<serde_json::Value>, ApiError> {
    let mut out = Vec::new();
    let sep = if path_query.contains('?') { '&' } else { '?' };
    for page in 1..=MAX_PAGES {
        let v = api_request(
            token,
            base,
            &format!("{path_query}{sep}per_page={per_page}&page={page}"),
            None,
            cap,
        )
        .await?;
        if !take_page(&mut out, &v, per_page, max_items, keep) {
            break;
        }
    }
    Ok(out)
}

fn parse_user(v: &serde_json::Value) -> Result<GithubUser, String> {
    let login = v
        .get("login")
        .and_then(|l| l.as_str())
        .ok_or_else(|| "the API response had no `login` field".to_string())?;
    Ok(GithubUser {
        login: login.chars().take(MAX_DISPLAY_CHARS).collect(),
        name: v
            .get("name")
            .and_then(|n| n.as_str())
            .map(|s| s.chars().take(MAX_DISPLAY_CHARS).collect()),
    })
}

fn home_dir() -> PathBuf {
    crate::paths::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// The first existing default ssh identity key — the files ssh falls back to
/// when the agent holds nothing. Only the PATH is handed to libgit2; the
/// private key never enters app code, logs or IPC.
fn default_identity_key_in(dir: &Path) -> Option<PathBuf> {
    ["id_ed25519", "id_rsa", "id_ecdsa"]
        .iter()
        .map(|name| dir.join(".ssh").join(name))
        .find(|p| p.is_file())
}

fn default_identity_key() -> Option<PathBuf> {
    default_identity_key_in(&home_dir())
}

/// The host `gh` knows a base URL by: its login for exactly this host is the
/// one to import, never the github.com one for another server.
fn gh_hostname(base: &reqwest::Url) -> String {
    match base.host_str() {
        Some("api.github.com" | "www.github.com") | None => "github.com".to_string(),
        Some(host) => host.to_string(),
    }
}

/// Environment `gh` keeps: on Windows it finds its configuration and the
/// credential store through these folders, none of which is a secret.
fn gh_env_kept(key: &str) -> bool {
    key.starts_with("XDG_")
        || key.starts_with("LC_")
        || key.starts_with("DBUS_")
        || (cfg!(windows)
            && ["APPDATA", "LOCALAPPDATA", "USERPROFILE", "SYSTEMROOT"]
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name)))
}

/// Runs `gh auth token` with a cleared env (only HOME/XDG_/LC_/DBUS_ survive),
/// stdout and stderr captured SEPARATELY and capped, killed after a short
/// timeout. Keeping stdout alone means the token can never share a string with
/// error text. DBUS_ matters: gh builds that store the token in the OS keyring
/// reach the secret-service daemon over the session bus, and without its
/// address gh reports "no oauth token found" even though the user is logged
/// in (verified live 2026-12-08).
async fn gh_auth_token(hostname: &str) -> Result<String, String> {
    let home = home_dir();
    let mut command = tokio::process::Command::new("gh");
    #[cfg(windows)]
    command.creation_flags(crate::commands::exec::CREATE_NO_WINDOW);
    let mut child = command
        .args(["auth", "token", "--hostname", hostname])
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .envs(std::env::vars().filter(|(k, _)| gh_env_kept(k)))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|_| "the `gh` CLI was not found on PATH".to_string())?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // The timeout covers the reads too: a child that never exits holds the
    // pipes open, and dropping the future kills it (kill_on_drop).
    let (out, err) = tokio::time::timeout(GH_PROBE_TIMEOUT, async {
        let (o, e) = tokio::join!(
            read_capped_pipe(stdout, GH_OUTPUT_CAP),
            read_capped_pipe(stderr, 4096)
        );
        Ok::<_, String>((o?, e?))
    })
    .await
    .map_err(|_| {
        format!(
            "`gh auth token` did not finish within {}s and was killed",
            GH_PROBE_TIMEOUT.as_secs()
        )
    })??;
    let status = child
        .wait()
        .await
        .map_err(|e| format!("waiting for `gh` failed: {e}"))?;
    if !status.success() {
        // gh's error text carries no credential; the first line is enough.
        let first = err
            .lines()
            .next()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or("no detail from gh");
        return Err(format!(
            "`gh auth token` failed (exit {}): {first}",
            status.code().unwrap_or(-1)
        ));
    }
    Ok(out)
}

// -- commands ---------------------------------------------------------------

#[tauri::command]
pub async fn github_auth_status(app: tauri::AppHandle) -> Result<GithubAuthStatus, String> {
    let token_present = keys::key_present(app, TOKEN_PROVIDER.to_string()).await?;
    let gh_present = tokio::time::timeout(
        GH_PROBE_TIMEOUT,
        exec::run(&["gh".to_string(), "--version".to_string()], &home_dir()),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    Ok(GithubAuthStatus {
        token_present,
        gh_present,
    })
}

/// Verifies a token against `/user` and stores it. The check comes first: a
/// token GitHub rejects (401) is never stored, so a mistyped one cannot
/// replace — and then take down — the token that works. Network and other
/// failures store it as before: the token may be fine, the endpoint was not.
async fn verify_and_store(
    app: tauri::AppHandle,
    base: &reqwest::Url,
    token: String,
) -> Result<GithubUser, String> {
    match api_get(&token, base, "/user").await {
        Ok(v) => {
            let user = parse_user(&v)?;
            keys::key_save(app, TOKEN_PROVIDER.to_string(), token).await?;
            Ok(user)
        }
        Err(e) => {
            if e.status != Some(401) {
                keys::key_save(app, TOKEN_PROVIDER.to_string(), token).await?;
            }
            Err(e.msg)
        }
    }
}

/// Stores a pasted token once `/user` accepted it.
#[tauri::command]
pub async fn github_save_token(
    app: tauri::AppHandle,
    base_url: String,
    token: String,
) -> Result<GithubUser, String> {
    let base = validate_base_url(&base_url)?;
    let token = sanitize_token(&token)?;
    verify_and_store(app, &base, token).await
}

/// One-click import of the `gh` CLI credential: read here, stored here,
/// verified here — the token itself never crosses IPC.
#[tauri::command]
pub async fn gh_import_token(
    app: tauri::AppHandle,
    base_url: String,
) -> Result<GithubUser, String> {
    let base = validate_base_url(&base_url)?;
    let token = sanitize_token(&gh_auth_token(&gh_hostname(&base)).await?)?;
    verify_and_store(app, &base, token).await
}

#[tauri::command]
pub async fn github_disconnect(app: tauri::AppHandle) -> Result<(), String> {
    keys::key_delete(app, TOKEN_PROVIDER.to_string()).await
}

#[tauri::command]
pub async fn github_list_repos(
    app: tauri::AppHandle,
    base_url: String,
) -> Result<Vec<GithubRepo>, String> {
    let base = validate_base_url(&base_url)?;
    let token = keys::read_secret(&app, TOKEN_PROVIDER)
        .await?
        .ok_or_else(|| "no GitHub token is stored — connect first".to_string())?;
    let repos = api_get_pages(
        &token,
        &base,
        "/user/repos?sort=pushed",
        REPOS_PER_PAGE,
        MAX_LIST_REPOS,
        MAX_REPO_PAGE_BYTES,
        |_| true,
    )
    .await
    .map_err(|e| e.msg)?;
    serde_json::from_value(serde_json::Value::Array(repos))
        .map_err(|_| "the API returned an unexpected shape for the repository list".to_string())
}

/// What an ssh connection is offered on its n-th ask.
#[derive(Debug, PartialEq)]
enum SshOffer {
    Key,
    Agent,
    GiveUp,
}

/// The key file first when there is one (unchanged), the agent second —
/// it may hold the key the server knows, or the unlocked form of a key file
/// with a passphrase — and then an end instead of the same answer again.
fn ssh_offer(asked: u32, has_key: bool) -> SshOffer {
    match (asked, has_key) {
        (0, true) => SshOffer::Key,
        (0, false) | (1, true) => SshOffer::Agent,
        _ => SshOffer::GiveUp,
    }
}

/// Credential callbacks shared by clone, fetch and push: the vault token is
/// offered to libgit2 only for the exact https host named here; SSH URLs
/// authenticate through the user's ssh-agent. Anything else — a foreign URL,
/// a redirect, a file transport — clones anonymously.
pub fn token_callbacks(token: Option<&str>, allowed_host: &str) -> RemoteCallbacks<'static> {
    let owned = token.map(str::to_string);
    let host = allowed_host.to_string();
    let mut cbs = RemoteCallbacks::new();
    // libgit2 asks again after every refused ssh credential, for as long as
    // the server keeps the connection: each source is offered once.
    let mut ssh_asked = 0u32;
    cbs.credentials(move |req_url, username_from_url, cred_type| {
        // SSH transport (ssh://… or git@host:path): the user's identity key,
        // or the agent when no default key file exists — the same pair of
        // sources the command-line ssh falls back through. An empty agent
        // alone answers nothing usable, so libgit2 offers no key at all and
        // the remote drops the connection ("Failed getting response").
        let ssh = req_url.starts_with("ssh://")
            || (username_from_url.is_some() && !req_url.starts_with("http"));
        if ssh {
            let user = username_from_url.unwrap_or("git");
            // A URL without a user is first asked for the name alone.
            if cred_type.contains(git2::CredentialType::USERNAME)
                && !cred_type.contains(git2::CredentialType::SSH_KEY)
            {
                return Cred::username(user);
            }
            let key = default_identity_key();
            let offer = ssh_offer(ssh_asked, key.is_some());
            ssh_asked += 1;
            return match (offer, key) {
                (SshOffer::Key, Some(key)) => Cred::ssh_key(user, None, &key, None),
                (SshOffer::GiveUp, _) => Err(git2::Error::from_str(
                    "the server accepted neither the ssh key file nor a key of the ssh-agent \
                     — a key with a passphrase has to be loaded into a running ssh-agent",
                )),
                _ => Cred::ssh_key_from_agent(user),
            };
        }
        let token = owned.as_deref().unwrap_or("");
        let matches_host = reqwest::Url::parse(req_url)
            .map(|u| u.scheme() == "https" && u.host_str() == Some(host.as_str()))
            .unwrap_or(false);
        if token.is_empty() || !matches_host {
            // The callback only runs when the server wants a login. The
            // system's own logon (Negotiate/NTLM) is offered where the server
            // takes it; otherwise say plainly that there is no token for
            // this host, instead of libgit2's note about credential types.
            // The vault token never goes to a host that is not the
            // configured one.
            if cred_type.contains(git2::CredentialType::DEFAULT) {
                return Cred::default();
            }
            let asked = reqwest::Url::parse(req_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_else(|| "the server".to_string());
            return Err(git2::Error::from_str(&format!(
                "{asked} asks for a login and there is no token for it — the stored GitHub \
                 token is only sent to the GitHub address set in the settings"
            )));
        }
        let user = username_from_url.unwrap_or("x-access-token");
        Cred::userpass_plaintext(user, token)
    });
    cbs
}

/// The clone itself, blocking (libgit2): the token reaches libgit2 through the
/// credential callback only, and only for the exact https host of the clone
/// URL — a foreign or redirected URL clones anonymously. Error strings carry
/// libgit2's message, which quotes URLs but never credentials.
fn clone_blocking(token: Option<&str>, url: &str, target: &Path) -> Result<(), String> {
    let allowed_host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let cbs = token_callbacks(token, &allowed_host);
    let mut fetch_opts = FetchOptions::new();
    fetch_opts.remote_callbacks(cbs);
    RepoBuilder::new()
        .fetch_options(fetch_opts)
        .clone(url, target)
        .map(|_| ())
        .map_err(|e| e.message().to_string())
}

#[tauri::command]
pub async fn git_clone(
    app: tauri::AppHandle,
    base_url: String,
    url: String,
    target: String,
) -> Result<String, String> {
    let base = validate_base_url(&base_url)?;
    let clone = validate_clone_url(&url)?;
    let target_path = validate_target(&target)?;
    // The token is offered only when the clone URL names the configured host
    // over https; everything else clones anonymously.
    let host_match = clone.scheme() == "https" && clone.host_str() == base.host_str();
    let token = if host_match {
        keys::read_secret(&app, TOKEN_PROVIDER).await?
    } else {
        None
    };
    let t = target_path.clone();
    let out = target.clone();
    // The normalized URL: scp-style input travels as the ssh:// form libgit2
    // and the credential callback both understand.
    let clone_str = clone.as_str().to_string();
    tokio::task::spawn_blocking(move || clone_blocking(token.as_deref(), &clone_str, &t))
        .await
        .map_err(|e| format!("clone task failed: {e}"))??;
    Ok(out)
}

/// Create a repository on the configured host with the stored token — the
/// write-side counterpart of the list/clone path. The name goes through the
/// same charset gate as owner/repo slugs, so nothing can inject path
/// segments; the description is capped like every other text field.
#[tauri::command]
pub async fn github_repo_create(
    app: tauri::AppHandle,
    base_url: String,
    name: String,
    description: Option<String>,
    private: Option<bool>,
) -> Result<GithubRepo, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let name = validate_slug(&name, "repository").map_err(input_failure)?;
    let description = description
        .map(|d| d.chars().take(MAX_TITLE_CHARS).collect::<String>())
        .unwrap_or_default();
    let token = read_token(&app).await?;
    let body = serde_json::json!({
        "name": name,
        "description": description,
        "private": private.unwrap_or(false),
        "auto_init": false,
    });
    let v = api_request(&token, &base, "/user/repos", Some(&body), MAX_OBJECT_BYTES)
        .await
        .map_err(map_failure)?;
    serde_json::from_value(v).map_err(|_| {
        input_failure("the API returned an unexpected shape for the created repository".to_string())
    })
}
// -- Phase 2e: pull requests, issues, comments, rate limit ------------------

/// One page of a list endpoint; the ROADMAP caps every list at 50 rows and
/// every body read per endpoint, so a huge repo can never flood the IPC bus.
const MAX_LIST_ITEMS: usize = 50;
const MAX_LIST_BYTES: usize = 512 * 1024;
/// Pull request entries carry two whole repository objects each, issue
/// entries their full text: one page of 50 can pass MAX_LIST_BYTES.
const MAX_WIDE_LIST_BYTES: usize = 4 << 20;
/// Branch names are short, and a base branch that is not in the list cannot
/// be picked: read past the first page.
const MAX_BRANCHES: usize = 500;
const BRANCHES_PER_PAGE: usize = 100;
/// Pages read at most for one list.
const MAX_PAGES: usize = 6;
const MAX_OBJECT_BYTES: usize = 64 * 1024;
const MAX_RATE_BYTES: usize = 16 * 1024;
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 64 * 1024;
const MAX_COMMENT_DISPLAY_CHARS: usize = 2000;

/// Machine-readable failure for the REST commands: the UI maps the code to a
/// reconnect prompt (`auth`), a "not available" state (`rate`), or a plain
/// error — and never retries in a loop (ROADMAP 2e).
#[derive(serde::Serialize)]
pub struct GithubApiFailure {
    /// input | auth | rate | http | network
    pub code: &'static str,
    pub message: String,
}

fn map_failure(e: ApiError) -> GithubApiFailure {
    // 403 carries both meanings: a rate-limit message is a rate failure, any
    // other 403 is the token lacking scopes or rights.
    let code = match e.status {
        Some(401) => "auth",
        Some(403) if e.msg.to_ascii_lowercase().contains("rate limit") => "rate",
        Some(403) => "auth",
        Some(429) => "rate",
        Some(_) => "http",
        None => "network",
    };
    GithubApiFailure {
        code,
        message: e.msg,
    }
}

fn input_failure(msg: String) -> GithubApiFailure {
    GithubApiFailure {
        code: "input",
        message: msg,
    }
}

/// owner/repo go into the URL path: only the charset GitHub itself uses for
/// these names, so a crafted value can never inject path segments or queries.
fn validate_slug(raw: &str, what: &str) -> Result<String, String> {
    let ok = !raw.is_empty()
        && raw.len() <= 100
        // ".." and "." pass the charset but are path syntax, never names.
        && !raw.chars().all(|c| c == '.')
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'));
    if ok {
        Ok(raw.to_string())
    } else {
        Err(format!(
            "invalid {what} name — expected letters, digits, '-', '.' or '_'"
        ))
    }
}

/// Branch names (PR head/base) may contain slashes but nothing else exotic.
fn validate_branch(raw: &str) -> Result<String, String> {
    let b = raw.trim();
    let ok = !b.is_empty()
        && b.len() <= 200
        && !b.starts_with('/')
        && !b.ends_with('/')
        && !b.contains("..")
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '/' | '+'));
    if ok {
        Ok(b.to_string())
    } else {
        Err("invalid branch name".to_string())
    }
}

/// A PR head: a branch of the target repository, or `owner:branch` when the
/// branch lives in a fork.
fn validate_head(raw: &str) -> Result<String, String> {
    match raw.trim().split_once(':') {
        Some((owner, branch)) => Ok(format!(
            "{}:{}",
            validate_slug(owner, "owner")?,
            validate_branch(branch)?
        )),
        None => validate_branch(raw),
    }
}

fn validate_sha(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.len() != 40 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("`{s}` is not a full 40-hex commit sha"));
    }
    Ok(s.to_ascii_lowercase())
}

fn validate_text(raw: &str, max: usize, what: &str) -> Result<String, String> {
    if raw.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    Ok(raw.to_string())
}

async fn read_token(app: &tauri::AppHandle) -> Result<String, GithubApiFailure> {
    keys::read_secret(app, TOKEN_PROVIDER)
        .await
        .map_err(input_failure)?
        .ok_or_else(|| input_failure("no GitHub token is stored — connect first".to_string()))
}

#[derive(serde::Serialize)]
pub struct GithubPull {
    pub number: i64,
    pub title: String,
    /// open | closed
    pub state: String,
    pub author: String,
    pub head: String,
    pub base: String,
    pub html_url: String,
    /// Display-capped PR body; the row click opens it inline.
    pub body: String,
    pub created_at: String,
}

#[derive(serde::Serialize)]
pub struct GithubIssue {
    pub number: i64,
    pub title: String,
    pub state: String,
    pub author: String,
    pub comments: i64,
    /// Display-capped issue body; the row click opens it inline.
    pub body: String,
}

#[derive(serde::Serialize)]
pub struct GithubComment {
    pub id: i64,
    pub author: String,
    pub created_at: String,
    pub body: String,
}

#[derive(serde::Serialize)]
pub struct GithubRateLimit {
    pub limit: i64,
    pub remaining: i64,
    /// Unix seconds when the core quota resets.
    pub reset: i64,
}

fn jstr(v: &serde_json::Value, key: &str, max: usize) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .chars()
        .take(max)
        .collect()
}

fn parse_pull(v: &serde_json::Value) -> GithubPull {
    GithubPull {
        number: v.get("number").and_then(|n| n.as_i64()).unwrap_or(0),
        title: jstr(v, "title", MAX_TITLE_CHARS),
        state: jstr(v, "state", 16),
        author: jstr(v.get("user").unwrap_or(v), "login", 100),
        head: jstr(v.get("head").unwrap_or(v), "ref", 200),
        base: jstr(v.get("base").unwrap_or(v), "ref", 200),
        html_url: jstr(v, "html_url", 500),
        body: jstr(v, "body", MAX_COMMENT_DISPLAY_CHARS),
        created_at: jstr(v, "created_at", 40),
    }
}

fn parse_issue(v: &serde_json::Value) -> GithubIssue {
    GithubIssue {
        number: v.get("number").and_then(|n| n.as_i64()).unwrap_or(0),
        title: jstr(v, "title", MAX_TITLE_CHARS),
        state: jstr(v, "state", 16),
        author: jstr(v.get("user").unwrap_or(v), "login", 100),
        comments: v.get("comments").and_then(|n| n.as_i64()).unwrap_or(0),
        body: jstr(v, "body", MAX_COMMENT_DISPLAY_CHARS),
    }
}

fn parse_comment(v: &serde_json::Value) -> GithubComment {
    GithubComment {
        id: v.get("id").and_then(|n| n.as_i64()).unwrap_or(0),
        author: jstr(v.get("user").unwrap_or(v), "login", 100),
        created_at: jstr(v, "created_at", 40),
        body: jstr(v, "body", MAX_COMMENT_DISPLAY_CHARS),
    }
}

/// The issues endpoint also returns pull requests; the list is issues only.
fn is_issue(item: &serde_json::Value) -> bool {
    item.get("pull_request").is_none()
}

fn parse_list<T>(v: &serde_json::Value, parse: fn(&serde_json::Value) -> T) -> Vec<T> {
    v.as_array()
        .map(|arr| arr.iter().take(MAX_LIST_ITEMS).map(parse).collect())
        .unwrap_or_default()
}

/// The branches endpoint answers with objects carrying `name`; a PR head or
/// base must be an existing remote branch, so the create card offers only
/// these (a name the API did not return would fail with "head invalid").
fn parse_branch_names(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .take(MAX_BRANCHES)
                .filter_map(|b| b.get("name").and_then(|n| n.as_str()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_rate_limit(v: &serde_json::Value) -> GithubRateLimit {
    let core = v.get("resources").and_then(|r| r.get("core"));
    GithubRateLimit {
        limit: core
            .and_then(|c| c.get("limit"))
            .and_then(|n| n.as_i64())
            .unwrap_or(0),
        remaining: core
            .and_then(|c| c.get("remaining"))
            .and_then(|n| n.as_i64())
            .unwrap_or(0),
        reset: core
            .and_then(|c| c.get("reset"))
            .and_then(|n| n.as_i64())
            .unwrap_or(0),
    }
}

#[tauri::command]
pub async fn github_pr_list(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
) -> Result<Vec<GithubPull>, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let token = read_token(&app).await?;
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/pulls?state=open&per_page={MAX_LIST_ITEMS}"),
        None,
        MAX_WIDE_LIST_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_list(&v, parse_pull))
}

#[tauri::command]
pub async fn github_branch_list(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
) -> Result<Vec<String>, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let token = read_token(&app).await?;
    let branches = api_get_pages(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/branches"),
        BRANCHES_PER_PAGE,
        MAX_BRANCHES,
        MAX_LIST_BYTES,
        |_| true,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_branch_names(&serde_json::Value::Array(branches)))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn github_pr_create(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
    title: String,
    body: String,
    head: String,
    base_branch: String,
) -> Result<GithubPull, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let title = validate_text(&title, MAX_TITLE_CHARS, "the PR title").map_err(input_failure)?;
    if title.trim().is_empty() {
        return Err(input_failure("the PR title is empty".to_string()));
    }
    let body = validate_text(&body, MAX_BODY_CHARS, "the PR body").map_err(input_failure)?;
    let head = validate_head(&head).map_err(input_failure)?;
    let base_branch = validate_branch(&base_branch).map_err(input_failure)?;
    let token = read_token(&app).await?;
    let payload = serde_json::json!({
        "title": title,
        "body": body,
        "head": head,
        "base": base_branch,
    });
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/pulls"),
        Some(&payload),
        MAX_OBJECT_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_pull(&v))
}

#[tauri::command]
pub async fn github_issue_list(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
) -> Result<Vec<GithubIssue>, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let token = read_token(&app).await?;
    // Pull requests come mixed in and are dropped: a single page can hold
    // nothing but them (dependency bots), so the list reads on until it has
    // its issues.
    let issues = api_get_pages(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/issues?state=open"),
        MAX_LIST_ITEMS,
        MAX_LIST_ITEMS,
        MAX_WIDE_LIST_BYTES,
        is_issue,
    )
    .await
    .map_err(map_failure)?;
    Ok(issues.iter().map(parse_issue).collect())
}

#[tauri::command]
pub async fn github_issue_comment(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
    number: i64,
    body: String,
) -> Result<GithubComment, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    if number <= 0 {
        return Err(input_failure(
            "the issue number must be positive".to_string(),
        ));
    }
    let body = validate_text(&body, MAX_BODY_CHARS, "the comment").map_err(input_failure)?;
    if body.trim().is_empty() {
        return Err(input_failure("the comment is empty".to_string()));
    }
    let token = read_token(&app).await?;
    let payload = serde_json::json!({ "body": body });
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/issues/{number}/comments"),
        Some(&payload),
        MAX_OBJECT_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_comment(&v))
}

/// Post a review comment on one commit. Only meaningful for commits the
/// remote knows about; GitHub rejects the rest with its own 404, which
/// map_failure turns into the usual failure state.
#[tauri::command]
pub async fn github_commit_comment(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
    sha: String,
    body: String,
) -> Result<GithubComment, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let sha = validate_sha(&sha).map_err(input_failure)?;
    let body = validate_text(&body, MAX_BODY_CHARS, "the comment").map_err(input_failure)?;
    if body.trim().is_empty() {
        return Err(input_failure("the comment is empty".to_string()));
    }
    let token = read_token(&app).await?;
    let payload = serde_json::json!({ "body": body });
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/commits/{sha}/comments"),
        Some(&payload),
        MAX_OBJECT_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_comment(&v))
}

/// The comment list of one issue; the row detail shows body + comments.
#[tauri::command]
pub async fn github_issue_comments(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
    number: i64,
) -> Result<Vec<GithubComment>, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    if number <= 0 {
        return Err(input_failure(
            "the issue number must be positive".to_string(),
        ));
    }
    let token = read_token(&app).await?;
    let v = api_request(
        &token,
        &base,
        // Without it the API hands out 30, fewer than the list shows.
        &format!("/repos/{owner}/{repo}/issues/{number}/comments?per_page={MAX_LIST_ITEMS}"),
        None,
        MAX_WIDE_LIST_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_list(&v, parse_comment))
}

#[tauri::command]
pub async fn github_commit_comments(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
    sha: String,
) -> Result<Vec<GithubComment>, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let sha = validate_sha(&sha).map_err(input_failure)?;
    let token = read_token(&app).await?;
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}/commits/{sha}/comments?per_page={MAX_LIST_ITEMS}"),
        None,
        MAX_LIST_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_list(&v, parse_comment))
}

#[tauri::command]
pub async fn github_rate_limit(
    app: tauri::AppHandle,
    base_url: String,
) -> Result<GithubRateLimit, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let token = read_token(&app).await?;
    let v = api_request(&token, &base, "/rate_limit", None, MAX_RATE_BYTES)
        .await
        .map_err(map_failure)?;
    Ok(parse_rate_limit(&v))
}

/// The GitHub identity of the open workspace repository: origin's owner/repo,
/// parsed from https or ssh remote URLs. None when there is no origin or it
/// names no GitHub-style path — the graph then hides its GitHub extras.
///
/// With `base_url` the origin also has to live on that host: a GitLab or
/// Bitbucket origin is then None instead of an `owner/repo` the GitHub API
/// would be asked about.
#[tauri::command]
pub async fn github_repo_origin(
    path: String,
    base_url: Option<String>,
) -> Result<Option<String>, String> {
    let base = base_url.as_deref().map(validate_base_url).transpose()?;
    tokio::task::spawn_blocking(move || origin_blocking(&path, base.as_ref()))
        .await
        .map_err(|e| format!("origin task failed: {e}"))?
}

/// What a pull request needs to know about a repository.
#[derive(serde::Serialize)]
pub struct GithubRepoInfo {
    pub default_branch: String,
    /// `owner/repo` this one was forked from.
    pub parent: Option<String>,
    pub parent_default_branch: String,
}

fn parse_repo_info(v: &serde_json::Value) -> GithubRepoInfo {
    let parent = v.get("parent").filter(|p| p.is_object());
    GithubRepoInfo {
        default_branch: jstr(v, "default_branch", 200),
        parent: parent
            .map(|p| jstr(p, "full_name", 201))
            .filter(|s| !s.is_empty()),
        parent_default_branch: parent
            .map(|p| jstr(p, "default_branch", 200))
            .unwrap_or_default(),
    }
}

#[tauri::command]
pub async fn github_repo_info(
    app: tauri::AppHandle,
    base_url: String,
    owner: String,
    repo: String,
) -> Result<GithubRepoInfo, GithubApiFailure> {
    let base = validate_base_url(&base_url).map_err(input_failure)?;
    let owner = validate_slug(&owner, "owner").map_err(input_failure)?;
    let repo = validate_slug(&repo, "repository").map_err(input_failure)?;
    let token = read_token(&app).await?;
    let v = api_request(
        &token,
        &base,
        &format!("/repos/{owner}/{repo}"),
        None,
        MAX_OBJECT_BYTES,
    )
    .await
    .map_err(map_failure)?;
    Ok(parse_repo_info(&v))
}

/// A remote of the workspace repository on the configured host.
#[derive(serde::Serialize, Debug, PartialEq)]
pub struct GithubRemote {
    /// `owner/repo`
    pub slug: String,
    /// The current branch tracks this remote.
    pub tracked: bool,
}

#[tauri::command]
pub async fn github_repo_remotes(
    path: String,
    base_url: String,
) -> Result<Vec<GithubRemote>, String> {
    let base = validate_base_url(&base_url)?;
    tokio::task::spawn_blocking(move || remotes_blocking(&path, &base))
        .await
        .map_err(|e| format!("remotes task failed: {e}"))?
}

fn remotes_blocking(raw: &str, base: &reqwest::Url) -> Result<Vec<GithubRemote>, String> {
    let path = crate::commands::fs::validate_path(raw)?;
    let repo = match git2::Repository::discover(&path) {
        Ok(repo) => repo,
        Err(_) => return Ok(Vec::new()),
    };
    // Snapshot: libgit2 rejects string reads on a live config object.
    let config = repo.config().and_then(|mut c| c.snapshot()).ok();
    let tracked = repo
        .head()
        .ok()
        .and_then(|h| h.shorthand().ok().map(str::to_string))
        .and_then(|branch| config?.get_string(&format!("branch.{branch}.remote")).ok());
    let names = repo
        .remotes()
        .map_err(|e| format!("listing the remotes failed: {e}"))?;
    Ok(names
        .iter()
        .filter_map(|n| n.ok().flatten())
        .filter_map(|name| {
            let remote = repo.find_remote(name).ok()?;
            Some(GithubRemote {
                slug: slug_on_host(remote.url().ok()?, base)?,
                tracked: tracked.as_deref() == Some(name),
            })
        })
        .collect())
}

/// owner/repo of a remote URL (https, ssh:// or git@host:…) that points at
/// the configured host.
fn slug_on_host(url: &str, base: &reqwest::Url) -> Option<String> {
    let url = validate_clone_url(url).ok()?;
    let bare = |h: &str| h.trim_start_matches("www.").to_string();
    let host = bare(url.host_str()?);
    let wanted = match base.host_str()? {
        "api.github.com" => "github.com".to_string(),
        h => bare(h),
    };
    if host != wanted {
        return None;
    }
    parse_origin_owner_repo(&format!("https://{host}{}", url.path()))
}

fn origin_blocking(raw: &str, base: Option<&reqwest::Url>) -> Result<Option<String>, String> {
    let path = crate::commands::fs::validate_path(raw)?;
    let repo = match git2::Repository::discover(&path) {
        Ok(repo) => repo,
        Err(_) => return Ok(None),
    };
    let Ok(remote) = repo.find_remote("origin") else {
        return Ok(None);
    };
    let Ok(url) = remote.url() else {
        return Ok(None);
    };
    Ok(match base {
        Some(base) => slug_on_host(url, base),
        None => parse_origin_owner_repo(url),
    })
}

/// owner/repo from a remote URL: `https://host/owner/repo(.git)`,
/// `ssh://git@host/owner/repo(.git)`, `git@host:owner/repo(.git)` or a bare
/// `owner/repo`. Anything else — a foreign path, extra segments — is None
/// rather than a guess.
fn parse_origin_owner_repo(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    // The ssh:// form reads like the https one once user and port are gone.
    let ssh_as_https;
    let trimmed = if trimmed.starts_with("ssh://") {
        let parsed = reqwest::Url::parse(trimmed).ok()?;
        ssh_as_https = format!("https://{}{}", parsed.host_str()?, parsed.path());
        ssh_as_https.trim_end_matches('/')
    } else {
        trimmed
    };
    let path_part = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else if let Some((_, rest)) = trimmed.split_once(':') {
        // git@host:owner/repo — the colon before the first slash separates
        // host from path; anything later is not a plain path.
        rest
    } else {
        trimmed
    };
    // Drop the host for the https/http forms; the ssh form already did.
    let path = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        path_part.split_once('/')?.1
    } else {
        path_part
    };
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    // The same charset rule the API commands enforce, so a parsed value can
    // never smuggle path syntax into a later request.
    let ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            // ".." and "." pass the charset but are path syntax, never names.
            && !s.chars().all(|c| c == '.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    };
    if !ok(owner) || !ok(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_key_prefers_the_first_existing_default_file() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing yet: no key, the agent stays the fallback.
        assert!(default_identity_key_in(dir.path()).is_none());
        std::fs::create_dir(dir.path().join(".ssh")).unwrap();
        std::fs::write(dir.path().join(".ssh").join("id_ecdsa"), "").unwrap();
        assert!(
            default_identity_key_in(dir.path())
                .unwrap()
                .ends_with("id_ecdsa")
        );
        std::fs::write(dir.path().join(".ssh").join("id_ed25519"), "").unwrap();
        assert!(
            default_identity_key_in(dir.path())
                .unwrap()
                .ends_with("id_ed25519")
        );
    }

    #[test]
    fn sanitize_token_rejects_paste_accidents_without_echoing_it() {
        let secret = "ghp_NOT_A_REAL_TOKEN_VALUE";
        // Surrounding whitespace (a clipboard paste) is trimmed, not refused.
        assert_eq!(sanitize_token(&format!(" {secret} ")).unwrap(), secret);
        assert_eq!(sanitize_token(&format!("{secret}\n")).unwrap(), secret);
        let bad = [
            String::new(),
            "   ".to_string(),
            // Internal whitespace or a control character: a paste accident or
            // something aimed at the header.
            "ghp_ SECRET_WITH_SPACE".to_string(),
            format!("{secret}\u{1}"),
            "x".repeat(MAX_TOKEN_CHARS + 1),
        ];
        for input in bad {
            let err = sanitize_token(&input).unwrap_err();
            assert!(
                !err.contains(secret),
                "error must never echo the token: {err}"
            );
        }
    }

    #[test]
    fn base_url_must_be_http_s_and_bare() {
        assert!(validate_base_url("https://github.com").is_ok());
        // A LAN GHE over http is a real setup; the token crossing plaintext
        // there is the user's explicit choice for their own server.
        assert!(validate_base_url("http://gx10:8080").is_ok());
        assert!(validate_base_url("ftp://example.com").is_err());
        assert!(validate_base_url("https://u:p@example.com").is_err());
        assert!(validate_base_url("not a url").is_err());
    }

    #[test]
    fn clone_url_accepts_https_file_and_ssh() {
        assert!(validate_clone_url("https://github.com/me/repo.git").is_ok());
        assert!(validate_clone_url("file:///tmp/repo.git").is_ok());
        assert!(validate_clone_url("git@github.com:me/repo.git").is_ok());
        assert!(validate_clone_url("http://github.com/me/repo.git").is_err());
        assert!(validate_clone_url("https://tok@github.com/me/repo.git").is_err());
    }

    #[test]
    fn api_root_maps_github_and_enterprise() {
        let g = validate_base_url("https://github.com").unwrap();
        assert_eq!(api_root(&g), "https://api.github.com");
        let ghe = validate_base_url("https://git.example.com").unwrap();
        assert_eq!(api_root(&ghe), "https://git.example.com/api/v3");
        let explicit = validate_base_url("https://git.example.com/api/v3").unwrap();
        assert_eq!(api_root(&explicit), "https://git.example.com/api/v3");
        let trailing = validate_base_url("https://github.com/").unwrap();
        assert_eq!(api_root(&trailing), "https://api.github.com");
    }

    #[test]
    fn repo_list_takes_the_documented_fields_and_ignores_the_rest() {
        let json = serde_json::json!([{
            "name": "b",
            "full_name": "me/b",
            "private": true,
            "clone_url": "https://github.com/me/b.git",
            "default_branch": "main",
            "updated_at": "2026-12-08T00:00:00Z",
            "extra_field": "ignored"
        }]);
        let repos: Vec<GithubRepo> = serde_json::from_value(json).unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].full_name, "me/b");
        assert!(repos[0].private);
        assert_eq!(repos[0].default_branch.as_deref(), Some("main"));
    }

    #[test]
    fn target_must_be_absent_and_under_an_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(validate_target(&dir.path().join("clone").to_string_lossy()).is_ok());
        assert!(validate_target("relative/path").is_err());
        assert!(validate_target("/nope/parent/clone").is_err());
        std::fs::create_dir(dir.path().join("full")).unwrap();
        std::fs::write(dir.path().join("full/f"), "x").unwrap();
        assert!(validate_target(&dir.path().join("full").to_string_lossy()).is_err());
        std::fs::create_dir(dir.path().join("empty")).unwrap();
        assert!(validate_target(&dir.path().join("empty").to_string_lossy()).is_ok());
        // A symlink at the target is never cloned through, even pointing at
        // an empty directory.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("empty"), dir.path().join("linked"))
                .unwrap();
            assert!(validate_target(&dir.path().join("linked").to_string_lossy()).is_err());
        }
    }

    #[test]
    fn clone_from_a_local_repo_works_and_errors_never_carry_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let repo = git2::Repository::init(&source).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        std::fs::write(source.join("f.txt"), "hello\n").unwrap();
        let sig = git2::Signature::now("T", "t@example.com").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("f.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree_to(&repo).unwrap()).unwrap();
        repo.commit(Some("refs/heads/main"), &sig, &sig, "c", &tree, &[])
            .unwrap();
        // The tree and index borrow the repo; drop them before it leaves scope.
        drop(tree);
        drop(index);

        let fake = "ghp_NOT_A_REAL_TOKEN_VALUE";
        let target = dir.path().join("cloned");
        let url = url::Url::from_file_path(&source).unwrap().to_string();
        clone_blocking(Some(fake), &url, &target).unwrap();
        assert!(target.join("f.txt").is_file());

        // The credential must not surface in failures either: a missing
        // source is cloned with the same token in hand.
        let missing = dir.path().join("missing.git");
        let err = clone_blocking(
            Some(fake),
            url::Url::from_file_path(&missing).unwrap().as_str(),
            &dir.path().join("t2"),
        )
        .unwrap_err();
        assert!(!err.contains(fake), "error must not carry the token: {err}");
    }

    #[test]
    fn origin_owner_repo_parses_the_three_url_shapes() {
        assert_eq!(
            parse_origin_owner_repo("https://github.com/me/repo.git"),
            Some("me/repo".to_string())
        );
        // A self-hosted GHE behind a port still names owner/repo plainly.
        assert_eq!(
            parse_origin_owner_repo("https://gx10:8443/me/repo.git"),
            Some("me/repo".to_string())
        );
        assert_eq!(
            parse_origin_owner_repo("git@github.com:me/repo.git"),
            Some("me/repo".to_string())
        );
        assert_eq!(
            parse_origin_owner_repo("https://github.com/me/repo"),
            Some("me/repo".to_string())
        );
        assert_eq!(
            parse_origin_owner_repo("ssh://git@github.com/me/repo.git"),
            Some("me/repo".to_string())
        );
        assert_eq!(
            parse_origin_owner_repo("ssh://git@github.com:22/me/repo.git"),
            Some("me/repo".to_string())
        );
        assert_eq!(
            parse_origin_owner_repo("ssh://git@github.com/me/repo/extra"),
            None
        );
        assert_eq!(parse_origin_owner_repo("https://github.com/me"), None);
        assert_eq!(
            parse_origin_owner_repo("https://github.com/me/repo/extra"),
            None
        );
        assert_eq!(parse_origin_owner_repo("../escape"), None);
        assert_eq!(
            parse_origin_owner_repo("https://github.com/Owner Name/repo"),
            None
        );
    }

    #[test]
    fn origin_blocking_reads_the_origin_remote_of_a_real_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        // No origin yet: the graph hides its GitHub extras.
        assert_eq!(
            origin_blocking(&dir.path().to_string_lossy(), None).unwrap(),
            None
        );
        repo.remote("origin", "https://github.com/maik/nornstudio.git")
            .unwrap();
        assert_eq!(
            origin_blocking(&dir.path().to_string_lossy(), None).unwrap(),
            Some("maik/nornstudio".to_string())
        );
        // With the configured host given, an origin elsewhere is no GitHub
        // repository.
        let github = validate_base_url("https://github.com").unwrap();
        let other = validate_base_url("https://git.example.com").unwrap();
        let path = dir.path().to_string_lossy();
        assert!(origin_blocking(&path, Some(&github)).unwrap().is_some());
        assert_eq!(origin_blocking(&path, Some(&other)).unwrap(), None);
    }

    #[test]
    fn ssh_offers_each_source_once() {
        assert_eq!(ssh_offer(0, true), SshOffer::Key);
        assert_eq!(ssh_offer(1, true), SshOffer::Agent);
        assert_eq!(ssh_offer(2, true), SshOffer::GiveUp);
        assert_eq!(ssh_offer(0, false), SshOffer::Agent);
        assert_eq!(ssh_offer(1, false), SshOffer::GiveUp);
    }

    #[test]
    fn redirects_are_followed_on_the_same_origin_only() {
        let at = "https://api.github.com/repos/old/name/pulls?state=open";
        assert_eq!(
            same_origin_redirect(at, 301, Some("https://api.github.com/repositories/1/pulls"))
                .as_deref(),
            Some("https://api.github.com/repositories/1/pulls")
        );
        assert_eq!(
            same_origin_redirect(at, 307, Some("/repositories/1/pulls")).as_deref(),
            Some("https://api.github.com/repositories/1/pulls")
        );
        // Another host, scheme or port never gets the token.
        for elsewhere in [
            "https://example.com/repositories/1/pulls",
            "http://api.github.com/repositories/1/pulls",
            "https://api.github.com:8443/repositories/1/pulls",
            "https://user@api.github.com/x",
            "//example.com/x",
        ] {
            assert_eq!(same_origin_redirect(at, 301, Some(elsewhere)), None);
        }
        assert_eq!(same_origin_redirect(at, 200, Some("/x")), None);
        assert_eq!(same_origin_redirect(at, 301, None), None);
    }

    #[test]
    fn pages_are_read_until_the_list_is_full_or_ends() {
        let pr = |n: u32| serde_json::json!({"number": n, "pull_request": {"url": "x"}});
        let issue = |n: u32| serde_json::json!({"number": n});
        // A full page of pull requests only: nothing kept, more to read.
        let mut out = Vec::new();
        let prs = serde_json::Value::Array((0..3).map(pr).collect());
        assert!(take_page(&mut out, &prs, 3, 2, is_issue));
        assert!(out.is_empty());
        // The next page fills the list: no further page, nothing past the cap.
        let mixed = serde_json::json!([issue(7), pr(8), issue(9), issue(10)]);
        assert!(!take_page(&mut out, &mixed, 3, 2, is_issue));
        assert_eq!(out.len(), 2);
        assert_eq!(parse_issue(&out[1]).number, 9);
        // A short page is the last one; an answer that is no list ends it too.
        let mut out = Vec::new();
        assert!(!take_page(
            &mut out,
            &serde_json::json!([issue(1)]),
            3,
            5,
            is_issue
        ));
        assert_eq!(out.len(), 1);
        assert!(!take_page(
            &mut out,
            &serde_json::json!({"message": "x"}),
            3,
            5,
            is_issue
        ));
    }

    #[test]
    fn gh_is_asked_for_the_configured_host() {
        let host = |raw: &str| gh_hostname(&validate_base_url(raw).unwrap());
        assert_eq!(host("https://github.com"), "github.com");
        assert_eq!(host("https://api.github.com"), "github.com");
        assert_eq!(host("https://git.example.com/api/v3"), "git.example.com");
        assert!(gh_env_kept("XDG_CONFIG_HOME"));
        assert!(!gh_env_kept("GITHUB_TOKEN"));
        assert_eq!(gh_env_kept("AppData"), cfg!(windows));
    }

    #[test]
    fn fork_remotes_are_found_on_the_configured_host_only() {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        repo.remote("origin", "https://github.com/up/tool.git")
            .unwrap();
        repo.remote("fork", "git@github.com:me/tool.git").unwrap();
        repo.remote("mirror", "https://gitlab.com/me/tool.git")
            .unwrap();
        let base = validate_base_url("https://github.com").unwrap();
        let mut slugs: Vec<String> = remotes_blocking(&dir.path().to_string_lossy(), &base)
            .unwrap()
            .into_iter()
            .map(|r| r.slug)
            .collect();
        slugs.sort();
        assert_eq!(slugs, ["me/tool", "up/tool"]);
        assert_eq!(
            slug_on_host("ssh://git@github.com/a/b.git", &base),
            Some("a/b".to_string())
        );
    }

    #[test]
    fn pull_request_heads_accept_a_fork_owner() {
        assert_eq!(validate_head("feature/x").unwrap(), "feature/x");
        assert_eq!(validate_head("me:feature/x").unwrap(), "me:feature/x");
        assert!(validate_head("me:").is_err());
        assert!(validate_head("a/b:main").is_err());
        assert!(validate_head("a:b:c").is_err());

        let info = parse_repo_info(&serde_json::json!({
            "default_branch": "main",
            "parent": {"full_name": "up/tool", "default_branch": "develop"}
        }));
        assert_eq!(info.parent.as_deref(), Some("up/tool"));
        assert_eq!(info.parent_default_branch, "develop");
        let plain = parse_repo_info(&serde_json::json!({"default_branch": "main"}));
        assert!(plain.parent.is_none());
    }

    #[test]
    fn slugs_branches_and_shas_follow_their_charsets() {
        assert!(validate_slug("owner.name", "owner").is_ok());
        assert!(validate_slug("a/b", "owner").is_err());
        assert!(validate_slug("", "owner").is_err());
        assert!(validate_slug("..", "owner").is_err());
        assert!(validate_slug("x".repeat(101).as_str(), "owner").is_err());
        assert!(validate_branch("feature/x1").is_ok());
        assert!(validate_branch("main").is_ok());
        assert!(validate_branch("..").is_err());
        assert!(validate_branch("lead/").is_err());
        assert!(validate_sha(&"a".repeat(40)).is_ok());
        assert!(
            validate_sha(&"A".repeat(40))
                .unwrap()
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_hexdigit())
        );
        assert!(validate_sha("deadbeef").is_err());
        assert!(validate_sha(&format!("z{}", "a".repeat(39))).is_err());
        assert!(validate_text("ok", 10, "it").is_ok());
        assert!(validate_text("x".repeat(11).as_str(), 10, "it").is_err());
    }

    #[test]
    fn api_failures_carry_a_stable_code() {
        let cases = [
            (ApiError { status: Some(401), msg: String::new() }, "auth"),
            (ApiError { status: Some(403), msg: "the API rate limit is exhausted".into() }, "rate"),
            (ApiError { status: Some(403), msg: "the API refused the request (HTTP 403): Resource not accessible by integration".into() }, "auth"),
            (ApiError { status: Some(429), msg: String::new() }, "rate"),
            (ApiError { status: Some(404), msg: String::new() }, "http"),
            (ApiError { status: None, msg: String::new() }, "network"),
        ];
        for (err, code) in cases {
            assert_eq!(map_failure(err).code, code);
        }
    }

    #[test]
    fn rest_parsers_take_documented_fields_and_drop_pr_entries() {
        let pull = serde_json::json!({
            "number": 7, "title": "Add graph", "state": "open",
            "user": {"login": "maik"}, "head": {"ref": "feature/x"}, "base": {"ref": "main"},
            "html_url": "https://github.com/me/repo/pull/7",
            "body": "the body", "created_at": "2026-12-08T16:00:00Z"
        });
        let p = parse_pull(&pull);
        assert_eq!(
            (
                p.number,
                p.title.as_str(),
                p.author.as_str(),
                p.head.as_str(),
                p.base.as_str(),
                p.body.as_str(),
                p.created_at.as_str()
            ),
            (
                7,
                "Add graph",
                "maik",
                "feature/x",
                "main",
                "the body",
                "2026-12-08T16:00:00Z"
            )
        );

        // The issues endpoint also returns PRs; they must be dropped.
        let mixed = serde_json::json!([
            {"number": 1, "title": "issue", "state": "open", "user": {"login": "a"}, "comments": 0, "body": "the body"},
            {"number": 2, "title": "a PR", "state": "open", "user": {"login": "a"}, "comments": 0, "pull_request": {"url": "x"}}
        ]);
        let mut issues = Vec::new();
        take_page(
            &mut issues,
            &mixed,
            MAX_LIST_ITEMS,
            MAX_LIST_ITEMS,
            is_issue,
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(parse_issue(&issues[0]).number, 1);
        assert_eq!(parse_issue(&issues[0]).body.as_str(), "the body");

        let rate = serde_json::json!({"resources": {"core": {"limit": 5000, "remaining": 4999, "reset": 1765180800}}});
        let r = parse_rate_limit(&rate);
        assert_eq!((r.limit, r.remaining, r.reset), (5000, 4999, 1765180800));
        // A missing resources block must not panic or fabricate numbers.
        let empty = parse_rate_limit(&serde_json::json!({}));
        assert_eq!((empty.limit, empty.remaining, empty.reset), (0, 0, 0));

        // The branch list keeps only the documented `name` field and is
        // capped like every other list endpoint.
        let branches = parse_branch_names(&serde_json::json!([
            {"name": "main"}, {"name": "feature/x"}, {"nope": 1}, "stray"
        ]));
        assert_eq!(branches, vec!["main".to_string(), "feature/x".to_string()]);
        let many: Vec<serde_json::Value> = (0..MAX_BRANCHES + 5)
            .map(|i| serde_json::json!({"name": format!("b{i}")}))
            .collect();
        assert_eq!(
            parse_branch_names(&serde_json::json!(many)).len(),
            MAX_BRANCHES
        );
    }

    #[test]
    fn clone_urls_accept_ssh_forms_without_passwords() {
        let scp = validate_clone_url("git@github.com:Test0rMaik/NornStudio.git").unwrap();
        assert_eq!(scp.scheme(), "ssh");
        assert_eq!(scp.host_str(), Some("github.com"));
        let explicit =
            validate_clone_url("ssh://git@github.com/Test0rMaik/NornStudio.git").unwrap();
        assert_eq!(explicit, scp);
        assert!(validate_clone_url("https://github.com/a/b.git").is_ok());
        // A password anywhere is a credential leak in the URL itself.
        assert!(validate_clone_url("ssh://git:secret@github.com/a/b.git").is_err());
        assert!(validate_clone_url("http://github.com/a/b.git").is_err());
        // scp shape without a path, or with a password-ish user, is refused.
        assert!(validate_clone_url("git@github.com:").is_err());
        assert!(validate_clone_url("git user@github.com:a/b").is_err());
    }

    #[test]
    fn repo_names_follow_the_slug_charset() {
        assert!(validate_slug("norn-analytics", "repository").is_ok());
        assert!(validate_slug("a/b", "repository").is_err());
        assert!(validate_slug("", "repository").is_err());
        assert!(validate_slug("has space", "repository").is_err());
    }

    /// Live transport check (needs network and, for ssh, a key registered with
    /// GitHub): not run in CI.
    #[test]
    #[ignore]
    fn live_clone_over_ssh_and_https() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh");
        clone_blocking(None, "git@github.com:octocat/Hello-World.git", &ssh).unwrap();
        assert!(ssh.join(".git").is_dir());
        live_clone_over_https();
    }

    /// The https half alone, runnable without an ssh key: libgit2 needs
    /// its `https` feature for TLS (user report 2026-12-19).
    #[test]
    #[ignore]
    fn live_clone_over_https() {
        let dir = tempfile::tempdir().unwrap();
        let https = dir.path().join("https");
        clone_blocking(None, "https://github.com/octocat/Hello-World.git", &https).unwrap();
        assert!(https.join(".git").is_dir());
    }
}
