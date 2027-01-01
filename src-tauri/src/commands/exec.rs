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
//!   output stream. A program the command starts (`dotnet run`, a dev server)
//!   is left running instead when its time is up.

use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use crate::commands::terminal;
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
/// credentials). SSH_AUTH_SOCK IS passed (see below): every command can
/// therefore ask the user's ssh agent to sign with the keys it holds — the
/// price of git and ssh working without a prompt.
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
    // Into a pipe Python on Windows writes the ANSI code page, which reads
    // as garbled letters here: a model took them in a syntax error for the
    // fault and rewrote every umlaut and dash of the file.
    ("PYTHONIOENCODING", "utf-8"),
];

/// The tool offered to the model when command tooling is on and a workspace
/// is open.
pub fn tool_specs() -> Vec<ToolSpec> {
    let mut specs = vec![ToolSpec {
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
                      stdout/stderr come back with the exit code. A command that \
                      takes longer than the call waits is not ended: it runs on in \
                      the terminal and the result names its number for \
                      `command_output` and `stop_command`. Set `background` \
                      for a program that keeps running (a dev server, a watcher): \
                      it runs on in the terminal and the call returns after a few \
                      seconds with the output so far and the command's number. \
                      Start a program the user should see (a desktop app, a built \
                      .exe) the same way, directly with `background`, not through \
                      `start`, `Start-Process` or `open`: those return at once and \
                      hide a crash, while here a program that ends within those \
                      seconds comes back with its exit code and error output. \
                      Code you want to run (a check, a test, a helper) goes into \
                      a file in the project first, run by its path \
                      ([\"node\", \"check.js\"], [\"python\", \"check.py\"]): \
                      inline code (`node -e`, `python -c`, a script inside \
                      `cmd /c` or `powershell -Command`) asks the user every \
                      time and can never be allowed for good, while the \
                      project's own files run without a card once the user \
                      allows the project's commands. Wrap in `cmd /c` only what \
                      needs cmd (built-ins, npm, npx)."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "argv": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Command split into arguments, executable first"
                },
                "background": {
                    "type": "boolean",
                    "description": "Keep it running in the terminal (default false)"
                }
            },
            "required": ["argv"]
        }),
    }];
    let id_only = json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer", "description": "The command's number in the terminal" }
        },
        "required": ["id"]
    });
    specs.push(ToolSpec {
        name: "command_output".to_string(),
        description: "The latest output of a command that runs or ran in the terminal, \
                      and whether it still runs."
            .to_string(),
        input_schema: id_only.clone(),
    });
    specs.push(ToolSpec {
        name: "stop_command".to_string(),
        description: "End a command that still runs in the terminal, with everything \
                      it started."
            .to_string(),
        input_schema: id_only,
    });
    specs
}

/// The terminal tools that need no approval: they read or end what the
/// model itself started.
pub fn terminal_tool(name: &str, arguments: &str) -> Result<String, String> {
    let value: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments JSON: {e}"))?;
    let id = value
        .get("id")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
        .ok_or_else(|| "missing `id`".to_string())?;
    match name {
        "command_output" => terminal::read_for_model(id),
        "stop_command" => {
            if terminal::stop(id) {
                Ok(format!("command {id} stopped"))
            } else {
                terminal::read_for_model(id).map(|state| format!("nothing to stop: {state}"))
            }
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Whether the model asked to keep the command running.
pub fn wants_background(arguments: &str) -> bool {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|v| v.get("background")?.as_bool())
        .unwrap_or(false)
}

/// The command as the panel names it.
fn shown_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.is_empty() || a.contains(char::is_whitespace) {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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
    if steps_of(argv).iter().any(|step| is_build(step)) {
        BUILD_TIMEOUT
    } else {
        COMMAND_TIMEOUT
    }
}

/// The commands behind an argv: itself, or those of a shell line.
fn steps_of(argv: &[String]) -> Vec<Vec<String>> {
    let shell_line = match (stem(argv).as_str(), argv.get(1).map(|f| f.to_lowercase())) {
        ("cmd", Some(flag)) if flag == "/c" => 2,
        ("bash" | "sh" | "zsh", Some(flag)) if flag == "-c" || flag == "-lc" => 2,
        ("powershell" | "pwsh", _) => argv
            .iter()
            .position(|a| a.eq_ignore_ascii_case("-command") || a.eq_ignore_ascii_case("-c"))
            .map_or(1, |p| p + 1),
        _ => return vec![argv.to_vec()],
    };
    argv[shell_line.min(argv.len())..]
        .join(" ")
        .split(['&', '|', ';'])
        .map(|step| {
            step.split_whitespace()
                .map(|w| w.trim_matches(['"', '\'']).to_string())
                .collect()
        })
        .collect()
}

/// The line behind `cmd /c`, as cmd reads it, and where `/c` stands. cmd does
/// not know the `\"` the standard argument quoting writes for a quote inside
/// an argument, so `cmd /c "dotnet build \"My App.sln\""` reached it broken.
/// The words go to it as given; a word with a blank and no quotes of its own
/// gets plain quotes.
#[cfg(any(windows, test))]
fn cmd_line(argv: &[String]) -> Option<(usize, String)> {
    if stem(argv) != "cmd" {
        return None;
    }
    let at = argv
        .iter()
        .skip(1)
        .take_while(|a| a.starts_with('/'))
        .position(|a| a.eq_ignore_ascii_case("/c"))?
        + 1;
    let words = &argv[at + 1..];
    let line = match words {
        [] => return None,
        [line] => line.clone(),
        _ => words
            .iter()
            .map(|w| {
                if w.contains([' ', '\t']) && !w.contains('"') {
                    format!("\"{w}\"")
                } else {
                    w.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    };
    Some((at, line))
}

/// The program's name without folder and extension.
fn stem(argv: &[String]) -> String {
    let name = argv.first().map_or("", String::as_str);
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    Path::new(name)
        .file_stem()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// A command that may start a program which stays open: the project's own, a
/// script or a dev server.
fn may_stay_open(argv: &[String]) -> bool {
    steps_of(argv).iter().any(|step| {
        let word = |i: usize| step.get(i).map(|w| w.to_lowercase()).unwrap_or_default();
        match stem(step).as_str() {
            "dotnet" | "cargo" | "go" => word(1) == "run",
            "npm" | "pnpm" | "yarn" | "bun" => {
                let script = if word(1) == "run" { word(2) } else { word(1) };
                ["start", "dev", "serve", "preview", "tauri"]
                    .iter()
                    .any(|s| script.starts_with(s))
            }
            "python" | "python3" | "py" | "node" => {
                !word(1).is_empty() && !word(1).starts_with('-')
            }
            // `./app`, `bin\\app.exe`: by its path, unlike a system tool.
            _ => {
                let program = word(0);
                !Path::new(&program).is_absolute()
                    && (program.contains(['/', '\\']) || program.ends_with(".exe"))
                    && !matches!(stem(step).as_str(), "cmd" | "gradlew" | "mvnw")
            }
        }
    })
}

fn is_build(argv: &[String]) -> bool {
    let exe = stem(argv);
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
            | "msbuild"
            | "gradlew"
            | "mvnw"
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
    // Running is not building: a window that stays open would hold the turn.
    (build_tool && sub != Some("run")) || (pkg_manager && pkg_subcommand)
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
/// streams — the model needs the stderr to fix its command. Not shown in the
/// terminal panel: for the app's own checks.
pub async fn run(argv: &[String], cwd: &Path) -> Result<String, String> {
    run_inner(argv, cwd, false, false, false).await
}

/// A command of the model: shown in the terminal panel, where the user can
/// end it. `background` returns after a few seconds and leaves it running.
/// `confined` holds it to reading (see the confine module).
pub async fn run_shown(
    argv: &[String],
    cwd: &Path,
    background: bool,
    confined: bool,
) -> Result<String, String> {
    run_inner(argv, cwd, true, background, confined).await
}

/// A shown command as it ran, so the user can run it again from the panel.
type Ran = (Vec<String>, std::path::PathBuf, bool, bool);
static RAN: LazyLock<Mutex<std::collections::HashMap<u64, Ran>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

fn remember(id: u64, argv: &[String], cwd: &Path, background: bool, confined: bool) {
    if let Ok(mut ran) = RAN.lock() {
        // The panel drops old commands; what it no longer lists goes too.
        let listed: std::collections::HashSet<u64> =
            terminal::list().iter().map(|info| info.id).collect();
        ran.retain(|known, _| listed.contains(known));
        ran.insert(id, (argv.to_vec(), cwd.to_path_buf(), background, confined));
    }
}

/// Runs a command of the panel again, as the model ran it. The user asks
/// for it; the output shows in the panel as a new command.
#[tauri::command]
pub fn terminal_rerun(id: u64) -> Result<(), String> {
    // Again as it ran: a confined command stays confined.
    let (argv, cwd, background, confined) =
        RAN.lock()
            .ok()
            .and_then(|ran| ran.get(&id).cloned())
            .ok_or_else(|| "this command is no longer known".to_string())?;
    tauri::async_runtime::spawn(async move {
        let result = run_shown(&argv, &cwd, background, confined).await;
        show_if_never_started(&argv, &cwd, &result);
    });
    Ok(())
}

/// Whether a run ended before the program was started: no such program, no
/// such folder. Such a run has no entry in the panel.
fn never_started(error: &str) -> bool {
    error.starts_with("could not start `")
        || error.starts_with("working directory is not a directory")
}

/// A command of the user that never started gets its entry in the panel
/// after all, with the reason: the reply to the click went out before the
/// start was tried, so nothing else would tell — and the panel would hand
/// the next command's output to the chat in its place.
fn show_if_never_started(argv: &[String], cwd: &Path, result: &Result<String, String>) {
    if let Err(error) = result
        && never_started(error)
    {
        terminal::failed(shown_line(argv), cwd.display().to_string(), error);
    }
}

/// The argv for a command line the user wants run: through the shell its
/// code block names, else the system's own.
fn user_argv(line: &str, shell: &str) -> Vec<String> {
    let powershell = matches!(shell, "powershell" | "pwsh" | "ps1" | "ps");
    let cmd = !powershell && cfg!(windows);
    let words: &[&str] = if powershell && cfg!(windows) {
        &["powershell", "-NoProfile", "-Command"]
    } else if powershell {
        // Off Windows PowerShell only exists under this name.
        &["pwsh", "-NoProfile", "-Command"]
    } else if cfg!(windows) {
        &["cmd", "/c"]
    } else {
        &["sh", "-c"]
    };
    // A block of several commands: one after the other, the notes left out.
    let steps: Vec<&str> = line
        .lines()
        .map(|l| l.trim().trim_start_matches("$ "))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        // The notes of a cmd block.
        .filter(|l| {
            let rem = l.eq_ignore_ascii_case("rem")
                || l.get(..4).is_some_and(|w| w.eq_ignore_ascii_case("rem "));
            !(cmd && (rem || l.starts_with("::")))
        })
        .collect();
    let joined = steps.join(if powershell {
        "; "
    } else if cfg!(windows) {
        " && "
    } else {
        "\n"
    });
    let mut argv: Vec<String> = words.iter().map(|w| (*w).to_string()).collect();
    argv.push(joined);
    argv
}

/// Runs a command line of the user: one typed into the terminal, or a
/// command of the chat the user chose to run. Shown in the panel like the
/// model's commands; it runs in the project's folder.
#[tauri::command]
pub fn terminal_run(line: String, shell: Option<String>, root: String) -> Result<(), String> {
    let line = line.trim().to_string();
    if line.is_empty() || line.chars().any(|c| c == '\0') {
        return Err("no command".to_string());
    }
    let cwd = std::path::PathBuf::from(root);
    if !cwd.is_dir() {
        return Err("no project folder is open".to_string());
    }
    let argv = user_argv(&line, shell.as_deref().unwrap_or_default());
    if argv.last().is_none_or(String::is_empty) {
        return Err("no command".to_string());
    }
    tauri::async_runtime::spawn(async move {
        let result = run_shown(&argv, &cwd, false, false).await;
        show_if_never_started(&argv, &cwd, &result);
    });
    Ok(())
}

/// How long a background command is watched before the call returns.
const BACKGROUND_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

enum Ended {
    Exit(std::io::Result<std::process::ExitStatus>),
    Time,
    Stop,
}

async fn stop_asked(rx: &mut Option<tokio::sync::oneshot::Receiver<()>>) {
    match rx {
        Some(rx) => {
            if rx.await.is_err() {
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending().await,
    }
}

async fn run_inner(
    argv: &[String],
    cwd: &Path,
    shown: bool,
    background: bool,
    confined: bool,
) -> Result<String, String> {
    let wait = if background {
        BACKGROUND_WAIT
    } else {
        timeout_for(argv)
    };
    run_timed(argv, cwd, shown, background, confined, wait).await
}

/// `timeout` is how long the call waits. A command in the terminal that
/// outlasts it runs on there and the model reads on with `command_output`;
/// one nobody could see or stop afterwards is ended.
async fn run_timed(
    argv: &[String],
    cwd: &Path,
    shown: bool,
    background: bool,
    confined: bool,
    timeout: std::time::Duration,
) -> Result<String, String> {
    // Never unconfined in its place.
    #[cfg(not(windows))]
    if confined {
        return Err(crate::commands::confine::UNAVAILABLE.to_string());
    }
    if !cwd.is_dir() {
        return Err(format!(
            "working directory is not a directory: {}",
            cwd.display()
        ));
    }
    let mut command = tokio::process::Command::new(&argv[0]);
    #[cfg(windows)]
    match cmd_line(argv) {
        // `/s` makes cmd drop exactly the outer quotes and read the rest as
        // written.
        Some((at, line)) => {
            command
                .args(&argv[1..at])
                .args(["/s", "/c"])
                .raw_arg(format!("\"{line}\""));
        }
        None => {
            command.args(&argv[1..]);
        }
    }
    #[cfg(not(windows))]
    command.args(&argv[1..]);
    command
        .current_dir(cwd)
        .env_clear()
        // vars_os: one variable that is not Unicode must not end the turn.
        .envs(std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(env_allowed)))
        .envs(NONINTERACTIVE_ENV.iter().copied())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The usual temp folder is closed to a confined command; Windows keeps
    // one it can use. npm writes its cache outside the project by default.
    #[cfg(windows)]
    if let Some(temp) = crate::commands::confine::low_temp().filter(|_| confined) {
        command
            .env("TEMP", &temp)
            .env("TMP", &temp)
            .env("npm_config_cache", temp.join("npm-cache"));
    }
    #[cfg(windows)]
    command.creation_flags(if confined {
        CREATE_NO_WINDOW | crate::commands::confine::CREATE_SUSPENDED
    } else {
        CREATE_NO_WINDOW
    });
    #[cfg(not(windows))]
    // The child leads its own process group: ending the group (stop, timeout,
    // app exit) ends everything it started, not just the direct child.
    // SAFETY: setsid is async-signal-safe; nothing else runs before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start `{}`: {e}", argv[0]))?;
    let mut tree = KillTree::of(&child);
    // It waits suspended until its level is set; if that fails it is ended
    // (the tree and kill_on_drop) without having run.
    #[cfg(windows)]
    if confined {
        let process = child
            .raw_handle()
            .ok_or("the confined command ended before it started")?;
        crate::commands::confine::lower_and_resume(process as isize)
            .map_err(|e| format!("the command was not run: {e}"))?;
    }
    let (term, mut stop_rx) = if shown {
        let (handle, rx) = terminal::open(shown_line(argv), cwd.display().to_string());
        remember(handle.id(), argv, cwd, background, confined);
        (Some(handle), Some(rx))
    } else {
        (None, None)
    };
    let term_id = term.as_ref().map(terminal::Handle::id);

    let out = Capture::of(child.stdout.take().expect("piped stdout"), term_id);
    let err = Capture::of(child.stderr.take().expect("piped stderr"), term_id);
    let ended = tokio::select! {
        status = child.wait() => Ended::Exit(status),
        () = tokio::time::sleep(timeout) => Ended::Time,
        () = stop_asked(&mut stop_rx) => Ended::Stop,
    };
    match ended {
        Ended::Exit(status) => {
            tree.release();
            let status = status.map_err(|e| format!("waiting for the command failed: {e}"))?;
            // The output ends with the command, unless a program it started
            // keeps the pipes open: that one is not waited for.
            let _ = tokio::time::timeout(PIPE_GRACE, async {
                out.ended().await;
                err.ended().await;
            })
            .await;
            let code = status.code().unwrap_or(-1);
            if let Some(term) = term {
                term.finish(terminal::Status::Exited, Some(code));
            }
            let body = format!("exit code: {code}\n{}", format_output(&out, &err));
            if status.success() {
                Ok(body)
            } else {
                Err(format!("command exited with code {code}\n{body}"))
            }
        }
        // A clone, a test run or a download that takes longer is not broken:
        // ending it threw the work away (and the model started it again).
        Ended::Time if term.is_some() || background || may_stay_open(argv) => {
            let pid = child.id().unwrap_or_default();
            let note = match &term {
                Some(term) => format!(
                    "It runs on in the terminal as command {}: read its output with \
                     command_output, end it with stop_command.",
                    term.id()
                ),
                None => "It has to be closed before its files can be built again.".to_string(),
            };
            let body = format!(
                "`{}` is still running after {}s and stays open (pid {pid}). {note}\n{}",
                argv[0],
                timeout.as_secs(),
                format_output(&out, &err)
            );
            let id = term.map(terminal::Handle::detach);
            // The task keeps the child: dropping it would kill the program.
            // The registry lets the app's exit end it too (Unix).
            #[cfg(not(windows))]
            live_register(pid);
            tokio::spawn(async move {
                let ended = tokio::select! {
                    status = child.wait() => Some(status),
                    () = stop_asked(&mut stop_rx) => None,
                };
                match ended {
                    Some(status) => {
                        tree.release();
                        let code = status.ok().and_then(|s| s.code());
                        if let Some(id) = id {
                            terminal::finish(id, terminal::Status::Exited, code);
                        }
                    }
                    None => {
                        tree.end();
                        let _ = child.kill().await;
                        if let Some(id) = id {
                            terminal::finish(id, terminal::Status::Stopped, None);
                        }
                    }
                }
                #[cfg(not(windows))]
                live_done(pid);
            });
            Ok(body)
        }
        Ended::Time => {
            tree.end();
            let _ = child.kill().await;
            Err(format!(
                "`{}` did not finish within {}s and was killed\n{}",
                argv[0],
                timeout.as_secs(),
                format_output(&out, &err)
            ))
        }
        Ended::Stop => {
            tree.end();
            let _ = child.kill().await;
            Err(format!(
                "the user stopped `{}` in the terminal\n{}",
                argv[0],
                format_output(&out, &err)
            ))
        }
    }
}

/// How long to wait for the rest of the output once the command has ended.
const PIPE_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Without it every command opens a console window for a moment.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Ends a command with everything it started, unless released: killing `cmd`
/// alone leaves the build it runs behind.
struct KillTree {
    /// The job object that holds the command, as an integer so the turn's
    /// future stays `Send`.
    #[cfg(windows)]
    job: Option<isize>,
    /// The child's pid elsewhere: it leads its own process group (setsid),
    /// so the group kill ends everything it started.
    #[cfg(not(windows))]
    pid: Option<u32>,
}

/// Ends a command's whole process group. Pid 0 would address the CALLER's
/// group, so it is never signalled.
#[cfg(not(windows))]
fn end_group(pid: u32) {
    if pid == 0 {
        return;
    }
    // SAFETY: the group belongs to this command and dies with it.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(windows))]
impl KillTree {
    fn of(child: &tokio::process::Child) -> Self {
        Self { pid: child.id() }
    }

    fn release(&mut self) {
        self.pid = None;
    }

    fn end(self) {
        drop(self);
    }
}

/// A turn that is cancelled drops the run where it stands: without this only
/// the direct child would die (kill_on_drop) and what it started — the
/// compiler behind `sh -c`, the tests behind `npm` — would run on unseen.
#[cfg(not(windows))]
impl Drop for KillTree {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            end_group(pid);
        }
    }
}

/// Live background programs, so the app's exit ends them: a dev server left
/// running holds its port past the app. Windows needs no registry — its job
/// carries KILL_ON_JOB_CLOSE, which the OS honours on quit AND on crash.
#[cfg(not(windows))]
static LIVE: LazyLock<Mutex<Vec<u32>>> = LazyLock::new(|| Mutex::new(Vec::new()));

#[cfg(not(windows))]
fn live_register(pid: u32) {
    if pid != 0
        && let Ok(mut live) = LIVE.lock()
    {
        live.push(pid);
    }
}

#[cfg(not(windows))]
fn live_done(pid: u32) {
    if let Ok(mut live) = LIVE.lock() {
        live.retain(|p| *p != pid);
    }
}

/// Ends every live background program; the window's exit hook calls this.
#[cfg(not(windows))]
pub fn shutdown_live() {
    let Ok(live) = LIVE.lock() else {
        return;
    };
    for pid in live.iter() {
        end_group(*pid);
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
    fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    fn TerminateJobObject(job: isize, exit_code: u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetInformationJobObject(
        job: isize,
        job_object_information_class: u32,
        job_object_info: *const u8,
        job_object_info_length: u32,
    ) -> i32;
}

/// KILL_ON_JOB_CLOSE: the OS ends the tree when the last handle closes —
/// which is what a quit OR a crash does — not only when Norn ends it on
/// purpose. Without it a background program holds its port past the app.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct BasicLimitInformation {
    per_process_user_time: i64,
    per_job_user_time: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

/// IO_COUNTERS: six counters. As one pointer-sized field the struct came out
/// 40 bytes short and Windows refused the whole call, so the limit was never
/// set.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct IoCounters {
    counts: [u64; 6],
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ExtendedLimitInformation {
    basic_limit_information: BasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

/// Whether the job ends its processes when its last handle closes; false
/// when Windows did not take the setting.
#[cfg(windows)]
fn set_kill_on_close(job: isize, on: bool) -> bool {
    let mut info = ExtendedLimitInformation::default();
    info.basic_limit_information.limit_flags = if on { 0x2000 } else { 0 }; // KILL_ON_JOB_CLOSE
    // SAFETY: the struct matches the documented layout; the handle is ours.
    unsafe {
        SetInformationJobObject(
            job,
            9, // JobObjectExtendedLimitInformation
            std::ptr::addr_of!(info) as *const u8,
            std::mem::size_of::<ExtendedLimitInformation>() as u32,
        ) != 0
    }
}

#[cfg(windows)]
impl KillTree {
    /// A job ends all its processes at once. Ending them one by one would let
    /// a shell go on to the next step of its line.
    fn of(child: &tokio::process::Child) -> Self {
        // SAFETY: no arguments to read; the result is checked below.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job == 0 {
            log::warn!("no job object: a stop may leave programs behind");
            return Self { job: None };
        }
        if !set_kill_on_close(job, true) {
            log::warn!("the job will not kill on close: a crash may leave programs behind");
        }
        let tree = Self { job: Some(job) };
        if let Some(process) = child.raw_handle() {
            // SAFETY: both handles are open, the child owns its own.
            if unsafe { AssignProcessToJobObject(job, process as isize) } == 0 {
                log::warn!("command not in its job: a stop may leave programs behind");
            }
        }
        tree
    }

    fn release(&mut self) {
        if let Some(job) = self.job.take() {
            // Released means "what it started may run on" (`start app.exe`,
            // a build server): with the limit still set, closing the handle
            // would end all of that.
            if !set_kill_on_close(job, false) {
                log::warn!("the job keeps its limit: closing it ends what the command started");
            }
            // SAFETY: open and ours; taken, so closed only once.
            unsafe { CloseHandle(job) };
        }
    }
}

#[cfg(windows)]
impl KillTree {
    /// Ends everything in the job; elsewhere killing the child is enough.
    fn end(self) {
        drop(self);
    }
}

#[cfg(windows)]
impl Drop for KillTree {
    fn drop(&mut self) {
        if let Some(job) = self.job {
            // SAFETY: open until `release` closes it.
            unsafe { TerminateJobObject(job, 1) };
        }
        self.release();
    }
}

/// The start and the end of a long output: a build names its errors last.
#[derive(Default)]
struct Kept {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
}

impl Kept {
    const HALF: usize = MAX_OUTPUT_BYTES / 2;

    fn push(&mut self, bytes: &[u8]) {
        let room = Self::HALF.saturating_sub(self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let over = self.tail.len().saturating_sub(Self::HALF);
        self.tail.drain(..over);
        self.dropped += over;
    }

    fn text(&self) -> String {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        if self.dropped == 0 {
            return decode(&[self.head.as_slice(), &tail].concat());
        }
        // The cut line goes: half a character would garble it.
        let from = tail.iter().position(|&b| b == b'\n').map_or(0, |p| p + 1);
        format!(
            "{}\n[… {} bytes left out …]\n{}",
            decode(&self.head),
            self.dropped + from,
            decode(&tail[from..])
        )
    }
}

/// One output stream, read to its end in the background so a program that is
/// left running never blocks on a full pipe.
struct Capture {
    kept: Arc<Mutex<Kept>>,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Capture {
    fn of<R>(mut pipe: R, shown: Option<u64>) -> Self
    where
        R: AsyncReadExt + Unpin + Send + 'static,
    {
        let kept = Arc::new(Mutex::new(Kept::default()));
        let sink = Arc::clone(&kept);
        let reader = tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                if let Some(id) = shown {
                    terminal::push(id, &chunk[..n]);
                }
                let Ok(mut kept) = sink.lock() else { return };
                kept.push(&chunk[..n]);
            }
        });
        Self {
            kept,
            reader: Mutex::new(Some(reader)),
        }
    }

    async fn ended(&self) {
        let reader = self.reader.lock().ok().and_then(|mut r| r.take());
        if let Some(reader) = reader {
            let _ = reader.await;
        }
    }

    fn text(&self) -> String {
        self.kept.lock().map(|kept| kept.text()).unwrap_or_default()
    }
}

/// Command output as text. Windows tools write the console's old code page
/// where others write UTF-8, sometimes both in one stream.
pub(crate) fn decode(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        bytes
            .split_inclusive(|&b| b == b'\n')
            .map(|line| match std::str::from_utf8(line) {
                Ok(text) => text.to_string(),
                // Only cut short by the cap: still UTF-8.
                Err(e) if e.error_len().is_none() => String::from_utf8_lossy(line).into_owned(),
                Err(_) => decode_oem(line),
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(windows)]
fn decode_oem(bytes: &[u8]) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            text: *const u8,
            text_len: i32,
            wide: *mut u16,
            wide_len: i32,
        ) -> i32;
    }
    const CP_OEMCP: u32 = 1;
    let len = bytes.len().min(MAX_OUTPUT_BYTES);
    // At most one UTF-16 unit per byte in every OEM code page.
    let mut wide = vec![0u16; len];
    // SAFETY: both pointers are valid for the lengths passed along.
    let written = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            len as i32,
            wide.as_mut_ptr(),
            len as i32,
        )
    };
    String::from_utf16_lossy(&wide[..written.max(0) as usize])
}

fn format_output(out: &Capture, err: &Capture) -> String {
    let mut text = format!("--- stdout ---\n{}", out.text());
    let err = err.text();
    if !err.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("--- stderr ---\n");
        text.push_str(&err);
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
        for build in [
            &["cmd", "/c", "dotnet", "build", "2>&1"][..],
            &["cmd", "/c", "cd app && dotnet build"],
            &["bash", "-c", "cargo test"],
        ] {
            assert_eq!(timeout_for(&argv(build)), BUILD_TIMEOUT, "{build:?}");
        }
        assert_eq!(timeout_for(&argv(&["cmd", "/c", "dir"])), COMMAND_TIMEOUT);
    }

    #[test]
    fn long_output_keeps_its_start_and_its_end() {
        let mut kept = Kept::default();
        kept.push("first\nkurz ü\n".as_bytes());
        assert_eq!(kept.text(), "first\nkurz ü\n");
        for i in 0..50_000 {
            kept.push(format!("line {i} ü\n").as_bytes());
        }
        kept.push(b"error: last\n");
        let text = kept.text();
        assert!(text.starts_with("first\n"));
        assert!(text.ends_with("line 49999 ü\nerror: last\n"));
        assert!(text.contains("bytes left out"));
        assert!(text.len() < MAX_OUTPUT_BYTES + 100);
    }

    #[test]
    fn only_started_programs_stay_open() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for open in [
            &["dotnet", "run"][..],
            &["cmd", "/c", "cd app && dotnet run"],
            &["npm", "run", "dev"],
            &["python", "game.py"],
            &["cmd", "/c", "bin\\game.exe"],
        ] {
            assert!(may_stay_open(&argv(open)), "{open:?}");
            assert_eq!(timeout_for(&argv(open)), COMMAND_TIMEOUT, "{open:?}");
        }
        for done in [
            &["dotnet", "build"][..],
            &["cmd", "/c", "dir"],
            &["python", "-c", "print(1)"],
            &["git", "status"],
        ] {
            assert!(!may_stay_open(&argv(done)), "{done:?}");
        }
    }

    #[test]
    fn a_block_of_the_user_runs_step_by_step() {
        let argv = user_argv("# build\n$ npm ci\n\nnpm test\n", "bash");
        let line = argv.last().unwrap();
        assert!(
            line == "npm ci && npm test" || line == "npm ci\nnpm test",
            "{line}"
        );
        let powershell = if cfg!(windows) { "powershell" } else { "pwsh" };
        assert_eq!(
            user_argv("dotnet build", "powershell"),
            [powershell, "-NoProfile", "-Command", "dotnet build"]
        );
        // The notes of a cmd block are no commands.
        if cfg!(windows) {
            assert_eq!(
                user_argv("REM build\n:: then\nrem\ndir\nremove.cmd", "cmd"),
                ["cmd", "/c", "dir && remove.cmd"]
            );
        }
    }

    #[tokio::test]
    async fn a_run_that_never_started_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let argv = ["norn-no-such-program".to_string()];
        let err = run(&argv, dir.path()).await.unwrap_err();
        assert!(never_started(&err), "{err}");
        let err = run(&argv, &dir.path().join("gone")).await.unwrap_err();
        assert!(never_started(&err), "{err}");
        assert!(!never_started("command exited with code 1\nexit code: 1"));
        // It gets its entry in the panel, with the reason.
        show_if_never_started(&argv, dir.path(), &Err(err));
        let shown = terminal::list()
            .into_iter()
            .rev()
            .find(|info| info.title == "norn-no-such-program")
            .expect("an entry in the panel");
        assert_eq!(shown.status, terminal::Status::Exited);
        assert!(terminal::terminal_output(shown.id).contains("not a directory"));
    }

    #[test]
    fn a_cmd_line_reaches_cmd_as_written() {
        let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            cmd_line(&argv(&["cmd", "/c", "dotnet build \"My App.sln\""])),
            Some((1, "dotnet build \"My App.sln\"".to_string()))
        );
        assert_eq!(
            cmd_line(&argv(&[
                "cmd.exe",
                "/d",
                "/C",
                "type",
                "my file.txt",
                "2>&1"
            ])),
            Some((2, "type \"my file.txt\" 2>&1".to_string()))
        );
        assert_eq!(cmd_line(&argv(&["cmd", "/k", "dir"])), None);
        assert_eq!(cmd_line(&argv(&["git", "/c", "status"])), None);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn quotes_inside_a_cmd_line_survive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("my file.txt"), "found").unwrap();
        let argv = ["cmd", "/c", "type \"my file.txt\""].map(String::from);
        let out = run(&argv, dir.path()).await.unwrap();
        assert!(out.contains("found"), "{out}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_started_program_does_not_hold_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let argv: Vec<String> = ["cmd", "/c", "start", "/b", "ping", "-n", "6", "127.0.0.1"]
            .map(String::from)
            .to_vec();
        run(&argv, dir.path()).await.unwrap();
        assert!(started.elapsed().as_secs() < 4);
    }

    /// The limit is set at all (Windows refuses a struct of the wrong size),
    /// and a job whose last handle closes — the app quit or crashed — takes
    /// its programs along.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_closed_job_ends_its_programs() {
        let mut child = tokio::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let mut tree = KillTree::of(&child);
        let job = tree.job.take().expect("a job");
        assert!(set_kill_on_close(job, true));
        // SAFETY: taken out of the tree, so closed only here.
        unsafe { CloseHandle(job) };
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;
        assert!(ended.is_ok(), "the program outlived its job");
    }

    /// The command is over, the program it started is not: closing the job
    /// must leave that program alone.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_started_program_outlives_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let argv: Vec<String> = [
            "cmd",
            "/c",
            "start /b cmd /c \"ping -n 3 127.0.0.1 >nul & echo x > mark.txt\"",
        ]
        .map(String::from)
        .to_vec();
        run(&argv, dir.path()).await.unwrap();
        assert!(!dir.path().join("mark.txt").exists());
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        assert!(dir.path().join("mark.txt").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_stop_ends_what_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        // The inner shell would leave its mark after about three seconds.
        let argv: Vec<String> = [
            "cmd",
            "/c",
            "cmd",
            "/c",
            "ping -n 4 127.0.0.1 >nul & echo x > mark.txt",
        ]
        .map(String::from)
        .to_vec();
        let stopped =
            tokio::time::timeout(std::time::Duration::from_secs(1), run(&argv, dir.path())).await;
        assert!(stopped.is_err());
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        assert!(!dir.path().join("mark.txt").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_confined_command_runs_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let wait = std::time::Duration::from_secs(20);
        let argv = |line: &str| vec!["cmd".to_string(), "/c".to_string(), line.to_string()];
        let said = run_timed(&argv("echo hello"), dir.path(), false, false, true, wait)
            .await
            .unwrap();
        assert!(said.contains("hello"), "{said}");
        let refused = run_timed(
            &argv("echo x> made.txt"),
            dir.path(),
            false,
            false,
            true,
            wait,
        )
        .await;
        assert!(refused.is_err());
        assert!(!dir.path().join("made.txt").exists());
        // The same line writes when it is not confined.
        run_timed(
            &argv("echo x> made.txt"),
            dir.path(),
            false,
            false,
            false,
            wait,
        )
        .await
        .unwrap();
        assert!(dir.path().join("made.txt").exists());
    }

    #[tokio::test]
    async fn a_command_that_outlasts_the_wait_runs_on_in_the_terminal() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let argv = ["cmd", "/c", "ping -n 3 127.0.0.1 >nul & echo x > mark.txt"];
        #[cfg(not(windows))]
        let argv = ["sh", "-c", "sleep 2; echo x > mark.txt"];
        let argv: Vec<String> = argv.map(String::from).to_vec();
        let wait = std::time::Duration::from_millis(500);
        let said = run_timed(&argv, dir.path(), true, false, false, wait)
            .await
            .unwrap();
        assert!(said.contains("still running"), "{said}");
        assert!(said.contains("command_output"), "{said}");
        assert!(!dir.path().join("mark.txt").exists());
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        assert!(dir.path().join("mark.txt").exists());

        // Without a terminal entry nobody could stop it later: it is ended.
        let hidden = run_timed(&argv, dir.path(), false, false, false, wait).await;
        assert!(hidden.unwrap_err().contains("was killed"));
    }

    #[cfg(windows)]
    #[test]
    fn umlauts_survive_the_console_code_page() {
        // 0x81 is no UTF-8; every Western OEM code page reads it as ü.
        assert_eq!(decode(b"f\x81r\n"), "für\n");
        assert_eq!(decode("für\n".as_bytes()), "für\n");
    }
}
