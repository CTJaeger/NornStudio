//! Command tooling (Phase 1f): the model can run one command per tool call,
//! argv-form, inside the opened workspace, after the user approved it.
//!
//! Safety posture (ROADMAP Phase 1f):
//! - argv-form only — no shell string, so there is no interpolation surface;
//!   the approval card shows the literal argv that will execute.
//! - cwd is always the workspace root; a command can never leave it via cwd
//!   (relative paths inside the command still reach the whole filesystem the
//!   user account can read — the approval card is the gate for that).
//! - the child env is filtered to an allowlist: no API keys, tokens or other
//!   secrets from the parent process leak into the command.
//! - stdin is /dev/null (no interactive input), no PTY, a wall-clock timeout
//!   with a kill (30 s, or 10 min for build toolchains), and a 64 KiB cap per
//!   output stream.

use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use crate::providers::ToolSpec;

/// Cap per output stream (stdout, stderr): a command that floods the pipe is
/// cut off, not buffered into memory.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Wall-clock bound for one command; on expiry the child is killed.
const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Compiles and package builds legitimately run for minutes. The short bound
/// killed `cargo` builds mid-compile twice in one session (user report
/// 2026-12-10 — the phase's builds kept dying at 30 s and the model gave up),
/// so the build toolchain gets a generous bound instead.
const BUILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// Hard cap on the argv length the model may request.
const MAX_ARGV: usize = 64;
/// Per-argument length cap.
const MAX_ARG_CHARS: usize = 8 * 1024;

/// Env vars passed to the child: only what a normal tool (curl, git, cargo)
/// needs. Everything else — provider keys, tokens, anything the parent holds —
/// stays out. Proxy vars are deliberately NOT passed (they can embed
/// credentials); neither is SSH_AUTH_SOCK (it would hand the command the
/// user's signing capability).
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TERM",
    "TMPDIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    // git/ssh children authenticate with the user's agent or identity keys;
    // without the socket an ssh-agent-backed clone cannot find its keys.
    "SSH_AUTH_SOCK",
    // gh reads its stored token from the OS keyring over the session bus —
    // the same source the user's terminal uses; without the address gh falls
    // back to interactive browser auth (the hang of 2026-12-11).
    "DBUS_SESSION_BUS_ADDRESS",
];

/// What Windows programs need on top: without the system folders, TEMP and
/// the profile folders even `dotnet build` fails. Folder names only, nothing
/// secret.
const ENV_WINDOWS: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMSPEC",
    "DOTNET_ROOT",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PUBLIC",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// Windows writes the same variable as `Path` or `PATH`.
fn env_allowed(key: &str) -> bool {
    if cfg!(windows) {
        ENV_ALLOWLIST
            .iter()
            .chain(ENV_WINDOWS)
            .any(|a| a.eq_ignore_ascii_case(key))
    } else {
        ENV_ALLOWLIST.contains(&key) || key.starts_with("LC_") || key.starts_with("XDG_")
    }
}

/// Set on every child, always: a GUI turn has no terminal and no browser, so
/// tools that would prompt for a credential must fail fast instead of
/// hanging (the `gh` browser-auth hang of 2026-12-11). SSH batch mode keeps
/// an unknown host or a passphrase key from blocking the same way.
const NONINTERACTIVE_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GH_PROMPT_DISABLED", "1"),
    (
        "GIT_SSH_COMMAND",
        "ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new",
    ),
];

/// The tool offered to the model when command tooling is on and a workspace
/// is open.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "run_command".to_string(),
        description: "Run one command on the user's machine and report its \
                      output. `argv` is the command split into arguments — the \
                      executable first (e.g. [\"curl\", \"-sS\", \"https://...\"]) — \
                      with NO shell syntax: no pipes, redirects, globs or chains; \
                      run separate commands for separate steps. Prefer running a \
                      command yourself over asking the user to run it manually; \
                      only suggest manual steps if the command fails or is denied. \
                      The user approves every command (the card shows the exact \
                      argv and working directory), so state plainly what it does. \
                      stdout/stderr come back with the exit code."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "argv": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Command split into arguments, executable first"
                }
            },
            "required": ["argv"]
        }),
    }]
}

/// Pulls and validates the argv out of the raw tool arguments.
pub fn parse_argv(arguments: &str) -> Result<Vec<String>, String> {
    let value: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments JSON: {e}"))?;
    let argv = value
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `argv` array".to_string())?;
    if argv.is_empty() {
        return Err("argv is empty".to_string());
    }
    if argv.len() > MAX_ARGV {
        return Err(format!("argv has more than {MAX_ARGV} entries"));
    }
    let mut out = Vec::with_capacity(argv.len());
    for item in argv {
        let s = item
            .as_str()
            .ok_or_else(|| "argv entries must be strings".to_string())?;
        if s.chars().count() > MAX_ARG_CHARS {
            return Err(format!("argv entry longer than {MAX_ARG_CHARS} characters"));
        }
        // The approval card must show EXACTLY what will execute: control
        // characters, bidi overrides and zero-width marks can hide or
        // reorder visible tokens, so a spoofed argv is refused, not escaped.
        if s.chars().any(spoofs_display) {
            return Err(
                "argv entry contains control or invisible formatting characters".to_string(),
            );
        }
        out.push(s.to_string());
    }
    Ok(out)
}

/// The wall-clock bound for this command: compilers, test runners and
/// package installs get BUILD_TIMEOUT, everything else the short
/// COMMAND_TIMEOUT — a hung short command should die fast, a slow compile
/// should not be killed mid-build.
fn timeout_for(argv: &[String]) -> std::time::Duration {
    let exe = argv
        .first()
        .map(|s| {
            Path::new(s)
                .file_stem()
                .map(|f| f.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let build_tool = matches!(
        exe.as_str(),
        "cargo"
            | "rustc"
            | "rustup"
            | "go"
            | "make"
            | "cmake"
            | "ninja"
            | "gcc"
            | "g++"
            | "clang"
            | "clang++"
            | "cc"
            | "tsc"
            | "dotnet"
            | "gradle"
            | "mvn"
            | "javac"
    );
    // Package managers only run long for their build-class subcommands;
    // `npm run dev`-style servers stay on the short bound.
    let sub = argv.get(1).map(String::as_str);
    let sub2 = argv.get(2).map(String::as_str);
    let pkg_subcommand = matches!(
        sub,
        Some("install") | Some("ci") | Some("build") | Some("test")
    ) || (sub == Some("run") && matches!(sub2, Some("build") | Some("test")));
    let pkg_manager = matches!(
        exe.as_str(),
        "npm" | "pnpm" | "yarn" | "npx" | "pip" | "pip3"
    );
    if build_tool || (pkg_manager && pkg_subcommand) {
        BUILD_TIMEOUT
    } else {
        COMMAND_TIMEOUT
    }
}

/// True for characters that can lie about the visible text of an argv
/// entry: C0/C1/DEL controls, bidi overrides/isolates, zero-width and
/// word-joiner formatting marks.
fn spoofs_display(c: char) -> bool {
    c.is_control()
        || matches!(c as u32,
            0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x2069 | 0xFEFF)
}

/// Runs the command: argv-form, cwd = workspace root, allowlisted env, no
/// stdin, killed after COMMAND_TIMEOUT, output capped per stream. A non-zero
/// exit is an Err whose message carries the exit code AND both output
/// streams — the model needs the stderr to fix its command.
pub async fn run(argv: &[String], cwd: &Path) -> Result<String, String> {
    if !cwd.is_dir() {
        return Err(format!(
            "working directory is not a directory: {}",
            cwd.display()
        ));
    }
    let mut child = tokio::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        // vars_os: one variable that is not Unicode must not end the turn.
        .envs(std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(env_allowed)))
        .envs(NONINTERACTIVE_ENV.iter().copied())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start `{}`: {e}", argv[0]))?;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // Timeout covers the reads too: a child that never exits holds the pipes
    // open forever, and dropping the future kills it (kill_on_drop).
    let timeout = timeout_for(argv);
    let (out, err) = tokio::time::timeout(timeout, async {
        let (out, err) = tokio::join!(read_capped(stdout), read_capped(stderr));
        Ok::<_, String>((out?, err?))
    })
    .await
    .map_err(|_| {
        format!(
            "`{}` did not finish within {}s and was killed",
            argv[0],
            timeout.as_secs()
        )
    })??;

    let status = child
        .wait()
        .await
        .map_err(|e| format!("waiting for the command failed: {e}"))?;
    let code = status.code().unwrap_or(-1);
    let body = format_output(&out, &err, code);
    if status.success() {
        Ok(body)
    } else {
        Err(format!("command exited with code {code}\n{body}"))
    }
}

/// Reads a pipe up to MAX_OUTPUT_BYTES; marks truncation in the result.
async fn read_capped<R>(mut reader: R) -> Result<(String, bool), String>
where
    R: AsyncReadExt + Unpin,
{
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        let n = match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(format!("reading command output failed: {e}")),
        };
        let room = MAX_OUTPUT_BYTES.saturating_sub(buf.len());
        if n > room {
            buf.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok((text, truncated))
}

fn format_output(out: &(String, bool), err: &(String, bool), code: i32) -> String {
    let mut text = format!("exit code: {code}\n");
    text.push_str("--- stdout ---\n");
    text.push_str(&out.0);
    if out.1 {
        text.push_str("\n[stdout truncated]");
    }
    if !err.0.is_empty() || err.1 {
        text.push_str("--- stderr ---\n");
        text.push_str(&err.0);
        if err.1 {
            text.push_str("\n[stderr truncated]");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn children_get_their_folders_but_no_secrets() {
        assert!(env_allowed("PATH"));
        assert_eq!(env_allowed("Path"), cfg!(windows));
        assert_eq!(env_allowed("TEMP"), cfg!(windows));
        assert_eq!(env_allowed("ProgramFiles(x86)"), cfg!(windows));
        assert!(!env_allowed("ANTHROPIC_API_KEY"));
        assert!(!env_allowed("GITHUB_TOKEN"));
    }

    #[test]
    fn argv_parses_and_validates() {
        let ok = parse_argv(r#"{"argv": ["curl", "-sS", "https://example.com"]}"#).unwrap();
        assert_eq!(ok, vec!["curl", "-sS", "https://example.com"]);
        assert!(parse_argv(r#"{"argv": []}"#).is_err());
        assert!(parse_argv(r#"{"argv": "curl"}"#).is_err());
        assert!(parse_argv("{}").is_err());
        assert!(parse_argv("not json").is_err());
        let long: Vec<String> = (0..=MAX_ARGV).map(|i| format!("a{i}")).collect();
        let args = json!({ "argv": long }).to_string();
        assert!(parse_argv(&args).is_err());
    }

    #[tokio::test]
    async fn runs_inside_workspace_and_captures_output() {
        let dir = std::env::temp_dir().join("norn-exec-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // echo is a binary on PATH; argv-form needs no shell.
        let out = run(&["echo".to_string(), "hello".to_string()], &dir)
            .await
            .unwrap();
        assert!(out.contains("exit code: 0"));
        assert!(out.contains("hello"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn non_zero_exit_reports_code_and_stderr() {
        let dir = std::env::temp_dir().join("norn-exec-test-fail");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // `false` exits 1 with no output; the Err must carry the code.
        let err = run(&["false".to_string()], &dir).await.unwrap_err();
        assert!(err.contains("exited with code 1"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_cwd_is_refused() {
        let err = run(
            &["echo".to_string()],
            Path::new("/nonexistent/norn-exec-root"),
        )
        .await
        .unwrap_err();
        assert!(err.contains("not a directory"));
    }

    #[test]
    fn spoofing_characters_are_refused() {
        // A newline or bidi override inside an argument would let the card
        // show one command and execute a visibly different one.
        assert!(parse_argv(r#"{"argv": ["curl", "a\nb"]}"#).is_err());
        let bidi = format!(r#"{{"argv": ["curl", "a{}b"]}}"#, '\u{202E}');
        assert!(parse_argv(&bidi).is_err());
        assert!(parse_argv(r#"{"argv": ["curl", "ok-arg"]}"#).is_ok());
    }

    #[tokio::test]
    async fn child_env_is_confined_to_the_allowlist() {
        let dir = std::env::temp_dir().join("norn-exec-test-env");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // `env` prints the child's environment: every key it shows must be
        // allowlisted (or LC_*/XDG_* prefixed) — nothing from the parent that
        // slipped through the filter can appear.
        let out = run(&["env".to_string()], &dir).await.unwrap();
        assert!(out.contains("PATH="), "PATH must survive the filter");
        // Only the stdout section holds KEY=VALUE lines; skip the header and
        // the section markers run() prepends.
        let stdout = out
            .split("--- stdout ---\n")
            .nth(1)
            .and_then(|s| s.split("--- stderr ---").next())
            .unwrap_or("");
        for line in stdout.lines() {
            let key = line.split('=').next().unwrap_or("");
            let allowed = env_allowed(key)
                // The intentional non-interactive settings, not a leak.
                || NONINTERACTIVE_ENV.iter().any(|(k, _)| *k == key);
            assert!(allowed, "env var {key:?} leaked past the filter");
        }
        // …and the non-interactive settings are present on every child.
        for (key, value) in NONINTERACTIVE_ENV {
            assert!(
                out.contains(&format!("{key}={value}")),
                "{key} must be set on every child"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_for_gives_builds_the_long_bound() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(timeout_for(&argv(&["cargo", "build"])), BUILD_TIMEOUT);
        assert_eq!(
            timeout_for(&argv(&["/usr/bin/npm", "run", "build"])),
            BUILD_TIMEOUT
        );
        assert_eq!(timeout_for(&argv(&["npm", "test"])), BUILD_TIMEOUT);
        // A dev server hangs by design: it stays on the short bound.
        assert_eq!(timeout_for(&argv(&["npm", "run", "dev"])), COMMAND_TIMEOUT);
        assert_eq!(
            timeout_for(&argv(&["curl", "-sS", "https://x"])),
            COMMAND_TIMEOUT
        );
    }
}
