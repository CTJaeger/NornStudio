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
/// One page of repos, most recently pushed first — the picker shows this.
const MAX_LIST_REPOS: usize = 100;
/// The repo list is the largest body read here; a broken or hostile response
/// must not force a large allocation before the cap fires.
const MAX_BODY_BYTES: usize = 1 << 20;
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
    pub default_branch: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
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
    let url =
        reqwest::Url::parse(trimmed).map_err(|_| format!("`{trimmed}` is not a valid URL"))?;
    match url.scheme() {
        // http is refused: the token would cross in plaintext. ssh/git schemes
        // are refused until key handling lands (2c+).
        "https" | "file" => {}
        other => {
            return Err(format!(
                "clone URL scheme `{other}` is not supported — use https (token) or file (local)"
            ));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the clone URL must not embed credentials".to_string());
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
    let url = format!("{}{}", api_root(base), path_query);
    let resp = client()
        .map_err(|e| ApiError {
            status: None,
            msg: e,
        })?
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| ApiError {
            status: None,
            // The URL carries no credential (bearer is a header), so quoting
            // the failing request is safe.
            msg: format!("the request to {url} failed: {e}"),
        })?;
    let status = resp.status().as_u16();
    let body = read_body_capped(resp, MAX_BODY_BYTES)
        .await
        .map_err(|e| ApiError {
            status: None,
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
        403 | 429 => Err(ApiError {
            status: Some(status),
            msg: "the API rate limit is exhausted — wait for the reset and try again".to_string(),
        }),
        other => Err(ApiError {
            status: Some(other),
            msg: format!("the API returned HTTP {other}"),
        }),
    }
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
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Runs `gh auth token` with a cleared env (only HOME/XDG_/LC_/DBUS_ survive),
/// stdout and stderr captured SEPARATELY and capped, killed after a short
/// timeout. Keeping stdout alone means the token can never share a string with
/// error text. DBUS_ matters: gh builds that store the token in the OS keyring
/// reach the secret-service daemon over the session bus, and without its
/// address gh reports "no oauth token found" even though the user is logged
/// in (verified live 2026-12-08).
async fn gh_auth_token() -> Result<String, String> {
    let home = home_dir();
    let mut child = tokio::process::Command::new("gh")
        .args(["auth", "token"])
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .envs(std::env::vars().filter(|(k, _)| {
            k.starts_with("XDG_") || k.starts_with("LC_") || k.starts_with("DBUS_")
        }))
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

/// Stores a pasted token and verifies it against `/user`. A 401 deletes the
/// stored token (a dead token must not show "connected" forever); network and
/// other failures keep it — the token may be fine, the endpoint was not.
#[tauri::command]
pub async fn github_save_token(
    app: tauri::AppHandle,
    base_url: String,
    token: String,
) -> Result<GithubUser, String> {
    let base = validate_base_url(&base_url)?;
    let token = sanitize_token(&token)?;
    keys::key_save(app.clone(), TOKEN_PROVIDER.to_string(), token.clone()).await?;
    match api_get(&token, &base, "/user").await {
        Ok(v) => parse_user(&v),
        Err(e) => {
            if e.status == Some(401) {
                let _ = keys::key_delete(app, TOKEN_PROVIDER.to_string()).await;
            }
            Err(e.msg)
        }
    }
}

/// One-click import of the `gh` CLI credential: read here, stored here,
/// verified here — the token itself never crosses IPC.
#[tauri::command]
pub async fn gh_import_token(
    app: tauri::AppHandle,
    base_url: String,
) -> Result<GithubUser, String> {
    let base = validate_base_url(&base_url)?;
    let token = sanitize_token(&gh_auth_token().await?)?;
    keys::key_save(app.clone(), TOKEN_PROVIDER.to_string(), token.clone()).await?;
    match api_get(&token, &base, "/user").await {
        Ok(v) => parse_user(&v),
        Err(e) => {
            if e.status == Some(401) {
                let _ = keys::key_delete(app, TOKEN_PROVIDER.to_string()).await;
            }
            Err(e.msg)
        }
    }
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
    let v = api_get(
        &token,
        &base,
        &format!("/user/repos?per_page={MAX_LIST_REPOS}&sort=pushed"),
    )
    .await
    .map_err(|e| e.msg)?;
    serde_json::from_value(v)
        .map_err(|_| "the API returned an unexpected shape for the repository list".to_string())
}

/// Credential callbacks shared by clone, fetch and push: the vault token is
/// offered to libgit2 only for the exact https host named here. Anything
/// else — a foreign URL, a redirect, a file transport — clones anonymously.
pub fn token_callbacks(token: Option<&str>, allowed_host: &str) -> RemoteCallbacks<'static> {
    let owned = token.map(str::to_string);
    let host = allowed_host.to_string();
    let mut cbs = RemoteCallbacks::new();
    cbs.credentials(move |req_url, username_from_url, _cred_type| {
        let token = owned.as_deref().unwrap_or("");
        let matches_host = reqwest::Url::parse(req_url)
            .map(|u| u.scheme() == "https" && u.host_str() == Some(host.as_str()))
            .unwrap_or(false);
        if token.is_empty() || !matches_host {
            // Anonymous for anything but the configured host: public clones
            // still work, private ones fail with a clear auth error.
            return Cred::default();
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
    tokio::task::spawn_blocking(move || clone_blocking(token.as_deref(), &url, &t))
        .await
        .map_err(|e| format!("clone task failed: {e}"))??;
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;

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
    fn clone_url_allows_https_and_file_only() {
        assert!(validate_clone_url("https://github.com/me/repo.git").is_ok());
        assert!(validate_clone_url("file:///tmp/repo.git").is_ok());
        assert!(validate_clone_url("http://github.com/me/repo.git").is_err());
        assert!(validate_clone_url("git@github.com:me/repo.git").is_err());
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
        let url = format!("file://{}", source.to_string_lossy());
        clone_blocking(Some(fake), &url, &target).unwrap();
        assert!(target.join("f.txt").is_file());

        // The credential must not surface in failures either: a missing
        // source is cloned with the same token in hand.
        let missing = dir.path().join("missing.git");
        let err = clone_blocking(
            Some(fake),
            &format!("file://{}", missing.to_string_lossy()),
            &dir.path().join("t2"),
        )
        .unwrap_err();
        assert!(!err.contains(fake), "error must not carry the token: {err}");
    }
}
