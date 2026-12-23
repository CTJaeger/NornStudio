//! Claude subscription connect: drives the installed `claude` CLI's
//! `setup-token` flow and stores the resulting OAuth token as a provider
//! secret, exactly like a manually pasted key.
//!
//! Why via the CLI: `setup-token` is Anthropic's supported path for handing a
//! subscription to a third-party app (browser authorize, long-lived token).
//! Reimplementing that OAuth dance in-app would depend on undocumented Claude
//! Code internals that can change without notice. The token itself never
//! crosses IPC: it is captured here in Rust and written straight to the
//! keyring/vault by [`keys::key_save`].

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::keys;

/// Upper bound for the whole browser-auth round trip. The CLI opens a browser
/// and waits for the human; anything longer means an abandoned dialog, and the
/// child is killed on timeout (`kill_on_drop`).
const SETUP_TIMEOUT: Duration = Duration::from_secs(300);

/// Subscription OAuth tokens carry the `sk-ant-oat…` prefix (API keys
/// `sk-ant-api…` never come out of this flow). The scan accepts any `sk-ant-`
/// run long enough to be a token, so reworded CLI output does not break the
/// connect button.
const TOKEN_MARK: &str = "sk-ant-";
const TOKEN_MIN_BODY: usize = 8;
/// How long a token at the end of the output may stay the last thing
/// printed before it counts as complete.
const TOKEN_SETTLE: Duration = Duration::from_secs(2);

/// First plausible token run in the CLI output, or None. Token characters are
/// alphanumeric plus `-`/`_`; anything shorter than a real token is ignored.
fn extract_token(text: &str) -> Option<String> {
    let mut from = 0;
    while let Some(rel) = text[from..].find(TOKEN_MARK) {
        let start = from + rel;
        let body_start = start + TOKEN_MARK.len();
        let body_end = text[body_start..]
            .char_indices()
            .find(|(_, c)| !(c.is_alphanumeric() || *c == '-' || *c == '_'))
            .map(|(i, _)| body_start + i)
            .unwrap_or(text.len());
        if body_end - body_start >= TOKEN_MIN_BODY {
            return Some(text[start..body_end].to_string());
        }
        from = body_start;
    }
    None
}

/// Locates the `claude` CLI. Desktop-launched sessions often lack `~/.local/bin`
/// on PATH, so the per-user install dir wins when it exists; otherwise rely on
/// PATH (which also covers Windows installs).
fn claude_bin() -> std::path::PathBuf {
    if let Some(home) = crate::paths::home_dir() {
        let candidate = home.join(".local/bin/claude");
        if candidate.is_file() {
            return candidate;
        }
    }
    std::path::PathBuf::from("claude")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The setup-token wizard is an interactive TUI, not a print-and-exit command:
/// with piped stdio it renders almost nothing (observed 2026-12-06 — 1 byte of
/// output versus ~2 KB of ANSI TUI under a terminal), so on unix it runs behind
/// `script(1)` to give it a PTY; the wizard's prompts are then answered by the
/// newline drips in [`subscription_connect`].
#[cfg(unix)]
fn wizard_command(bin: &std::path::Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("script");
    cmd.args(script_args(
        &bin.to_string_lossy(),
        cfg!(target_os = "macos"),
    ));
    cmd
}

/// The arguments for `script(1)`. The Linux one takes the command line
/// behind `-c`, the file last; the BSD one of macOS knows no `-c` and takes
/// the file first, then the command and its arguments.
#[cfg_attr(not(unix), allow(dead_code))]
fn script_args(bin: &str, bsd: bool) -> Vec<String> {
    // `stty cols 500` keeps the TUI from wrapping a ~110-char token at the
    // default 80 columns (a wrapped token could not be reassembled reliably).
    let line = format!(
        "stty cols 500 2>/dev/null; {} setup-token",
        shell_quote(bin)
    );
    let args: Vec<&str> = if bsd {
        vec!["-q", "/dev/null", "sh", "-c", &line]
    } else {
        vec!["-qec", &line, "/dev/null"]
    };
    args.into_iter().map(str::to_string).collect()
}

/// What may be shown of CLI output in an error: everything from the first
/// thing that looks like the start of a key is cut. A token the scan could
/// not use (wrapped, reshaped) must not reach the UI through the message.
fn without_secrets(text: &str) -> String {
    match text.find("sk-") {
        Some(at) => format!("{}[removed]", &text[..at]),
        None => text.to_string(),
    }
}

/// Set while a connect is running: a second click must not start a second
/// wizard (and a second browser hand-off) next to the first.
static CONNECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct ConnectGuard;

impl ConnectGuard {
    fn take() -> Option<Self> {
        use std::sync::atomic::Ordering;
        CONNECTING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            .then_some(Self)
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        CONNECTING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(not(unix))]
fn wizard_command(bin: &std::path::Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("setup-token");
    cmd
}

/// Strips ANSI escape sequences and carriage returns from terminal output but
/// keeps line breaks: they terminate token runs, so text following a token on
/// the next line can never bleed into it. Inline styling (color codes splitting
/// the token characters) disappears, leaving the token contiguous. Wrapping is
/// prevented at the source instead — [`wizard_command`] gives the PTY a wide
/// column count — because joining wrapped lines would be indistinguishable
/// from normal line boundaries.
fn visible_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                // CSI/OSC/DCS-style: skip until the terminating alphabetic byte.
                Some('[') | Some(']') | Some('P') | Some('X') | Some('^') | Some('_') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
                // Simple two-byte escapes (e.g. ESC =): skip the next byte.
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// Runs `claude setup-token`, captures the subscription token from its output
/// and stores it under `provider_id`. Fails (without leaking the token) when
/// the CLI is missing, the browser auth is abandoned, or no token is printed.
///
/// stdout is read as it arrives instead of collected after exit: the CLI
/// can print the token and then linger, and a wait-for-exit version would
/// time out with the token already on the pipe (user run 2026-12-06 — the
/// browser auth succeeded but the process stayed alive). The moment a token
/// appears we stop the CLI and store what we have.
#[tauri::command]
pub async fn subscription_connect(
    app: tauri::AppHandle,
    provider_id: String,
) -> Result<(), String> {
    let _running = ConnectGuard::take()
        .ok_or("a subscription connect is already running; finish it in the browser first")?;
    let mut child = wizard_command(&claude_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            format!("claude CLI not reachable ({e}); install it or paste a token manually")
        })?;

    // Answer the wizard's prompts: it waits for Enter between steps (browser
    // hand-off, token reveal). Drips are harmless while the browser auth is
    // pending and stop on their own once the child is gone.
    if let Some(mut stdin) = child.stdin.take() {
        tokio::spawn(async move {
            for _ in 0..120 {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
            }
        });
    }

    let mut stdout = child
        .stdout
        .take()
        .ok_or("could not capture claude setup-token output")?;
    let deadline = tokio::time::Instant::now() + SETUP_TIMEOUT;
    // Read in pieces, not lines: a token on a last line without a line end
    // would otherwise only be seen when the CLI exits, or never.
    let mut raw: Vec<u8> = Vec::new();
    let mut piece = [0u8; 4096];
    // A token at the very end of what arrived may still be growing: it
    // counts once something follows it, or nothing more comes for a moment.
    let mut at_end: Option<String> = None;
    let token = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break at_end;
        }
        let wait = if at_end.is_some() {
            remaining.min(TOKEN_SETTLE)
        } else {
            remaining
        };
        match tokio::time::timeout(wait, stdout.read(&mut piece)).await {
            Ok(Ok(0)) => break at_end, // CLI exited
            Ok(Ok(n)) => {
                raw.extend_from_slice(&piece[..n]);
                let seen = visible_text(&String::from_utf8_lossy(&raw));
                match extract_token(&seen) {
                    Some(found) if !seen.ends_with(&found) => break Some(found),
                    found => at_end = found,
                }
            }
            Ok(Err(e)) => return Err(format!("reading claude output failed: {e}")),
            // Browser auth abandoned, the deadline passed, or the token at
            // the end is complete.
            Err(_) => break at_end,
        }
    };
    let buffer = String::from_utf8_lossy(&raw).into_owned();
    // The CLI may keep running after printing (or while we give up); stop it
    // so no orphan lingers on the browser session.
    let _ = child.kill().await;
    let _ = child.wait().await;
    let mut err_text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), stderr.read_to_string(&mut err_text))
            .await;
    }

    let token = token.ok_or_else(|| {
        let visible = visible_text(&buffer);
        let chars: Vec<char> = visible.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(240)..].iter().collect();
        let tail = without_secrets(&tail);
        let err_tail: String = err_text.chars().take(240).collect();
        let err_tail = without_secrets(&err_tail);
        format!(
            "claude setup-token printed no subscription token; run it in a terminal and paste the token instead (last output: {tail} stderr: {err_tail})"
        )
    })?;
    keys::key_save(app, provider_id, token).await
}

#[cfg(test)]
mod tests {
    use super::{extract_token, script_args, visible_text, without_secrets};

    #[test]
    fn script_arguments_follow_the_platform() {
        let linux = script_args("/opt/it's/claude", false);
        assert_eq!(linux.len(), 3);
        assert_eq!(linux[0], "-qec");
        assert!(linux[1].ends_with("'/opt/it'\\''s/claude' setup-token"));
        assert_eq!(linux[2], "/dev/null");
        let mac = script_args("claude", true);
        assert_eq!(mac[..4], ["-q", "/dev/null", "sh", "-c"]);
        assert_eq!(
            mac[4],
            linux[1].replace("'/opt/it'\\''s/claude'", "'claude'")
        );
    }

    /// Nothing from the start of a key on reaches an error message, also
    /// when the token is too oddly shaped for the scan.
    #[test]
    fn error_output_is_cut_at_a_key() {
        assert_eq!(without_secrets("all fine"), "all fine");
        assert_eq!(
            without_secrets("Token: sk-ant-oat01-Ab\nCdEf1234 done"),
            "Token: [removed]"
        );
    }

    #[test]
    fn only_one_connect_runs_at_a_time() {
        let first = super::ConnectGuard::take();
        assert!(first.is_some());
        assert!(super::ConnectGuard::take().is_none());
        drop(first);
        assert!(super::ConnectGuard::take().is_some());
    }

    #[test]
    fn finds_token_amid_surrounding_output() {
        let text =
            "Opening browser…\nAuthorized!\nYour token: sk-ant-oat01-AbCdEf1234567890xy\nAll done.";
        assert_eq!(
            extract_token(text),
            Some("sk-ant-oat01-AbCdEf1234567890xy".to_string())
        );
    }

    #[test]
    fn ignores_short_or_absent_runs() {
        assert_eq!(extract_token("no token here"), None);
        assert_eq!(extract_token("sk-ant-short"), None);
    }

    /// The TUI paints inline color codes and cursor-position escapes around
    /// and inside the token; the stripped view must leave it contiguous. Line
    /// breaks stay (they terminate token runs, so text following the token
    /// cannot bleed into it) — wrapping is prevented at the source by
    /// `stty cols 500` in [`super::wizard_command`], not by rejoining lines.
    #[test]
    fn visible_text_recovers_token_despite_inline_styling() {
        let styled =
            "\x1b[32m\x1b[1msk-ant-oat01-AbCdEf\x1b[0m1234\x1b[K\x1b[36m567890xy\x1b[0m\x1b[?25l";
        assert_eq!(
            extract_token(&visible_text(styled)),
            Some("sk-ant-oat01-AbCdEf1234567890xy".to_string())
        );
    }

    /// Regression for the compaction flaw: a whitespace-free view glued the
    /// next line's words onto the token. Line breaks must terminate the run.
    #[test]
    fn following_line_text_does_not_bleed_into_token() {
        let styled = "\x1b[32msk-ant-oat01-AbCdEf1234567890xy\x1b[0m\r\nnext line here\x1b[?25l";
        assert_eq!(
            extract_token(&visible_text(styled)),
            Some("sk-ant-oat01-AbCdEf1234567890xy".to_string())
        );
    }
}
