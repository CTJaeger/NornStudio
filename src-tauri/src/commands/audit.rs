//! In-app audit pipeline (Phase 3d).
//!
//! Stack-aware: the pipeline probes the workspace root for toolchain
//! markers and derives one fixed-argv stage per detected chain, so a Rust,
//! Node, Go or Python workspace all get the right gates without any
//! manual config — and a manifest-less folder (plain HTML/CSS/JS) degrades
//! to the optional review chain instead of refusing. The stage table lives
//! HERE: the wire carries stage ids only, never argv, so the pipeline
//! surface cannot be widened from the UI side (same principle as the 3c
//! workflow prompts). Deterministic stages run first, the optional chained
//! review runs the 3c workflows on the worktree diff, and the optional
//! findings file aggregates everything — never overwriting an existing
//! report without the user's append/fresh choice.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::State;

use crate::commands::agents::{AgentState, AuditStage, Finding, Severity, TaskStatus, now_ms};
use crate::commands::runner::{self, ChatState, TurnRequest};
use crate::providers::{ChatMessage, ProviderConfig};

/// Per-stream output cap: a chatty tool cannot grow the process heap
/// without bound; anything past this is lost from both the parse and the
/// disclosed tail.
const MAX_STREAM_BYTES: u64 = 512 * 1024;
/// Raw tail kept on the stage for the card's disclosure pane.
const TAIL_CHARS: usize = 4_000;
/// Findings per stage: a noisy gate must not flood the registry snapshot
/// (every change re-pushes the whole task map).
// Mirrors the runner's push-time cap so neither side can outgrow the other.
const MAX_FINDINGS_PER_STAGE: usize = crate::commands::agents::MAX_TASK_FINDINGS;
/// Cap for reading an existing report before appending to it.
const MAX_REPORT_BYTES: u64 = 1024 * 1024;
/// Build-class stages (clippy, vet, ruff) get the long budget.
const TIMEOUT_BUILD: Duration = Duration::from_secs(600);
/// Advisory databases get the shorter one.
const TIMEOUT_AUDIT: Duration = Duration::from_secs(300);
/// Chained reviews: one provider turn each, polled to terminal.
const REVIEW_POLL_CAP: Duration = Duration::from_secs(2700);

// -- stages ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseKind {
    Clippy,
    CargoAuditJson,
    NpmAuditJson,
    /// `path:line:col: message` lines (go vet, ruff).
    TextColons,
    Raw,
}

#[derive(Clone)]
struct StageDef {
    id: &'static str,
    label: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    parse: ParseKind,
    timeout: Duration,
}

/// The lockfile a package manager needs to audit against; None when the
/// workspace has package.json but no lockfile (the stage would fail).
const STAGES: &[StageDef] = &[
    StageDef {
        id: "cargo-clippy",
        label: "cargo clippy (-D warnings)",
        program: "cargo",
        args: &["clippy", "--all-targets", "--", "-D", "warnings"],
        parse: ParseKind::Clippy,
        timeout: TIMEOUT_BUILD,
    },
    StageDef {
        id: "cargo-audit",
        label: "cargo audit",
        program: "cargo",
        args: &["audit", "--json"],
        // cargo audit reads the workspace audit.toml natively — the
        // allow-list stays where it lives.
        parse: ParseKind::CargoAuditJson,
        timeout: TIMEOUT_AUDIT,
    },
    StageDef {
        id: "npm-audit",
        label: "npm audit",
        program: "npm",
        args: &["audit", "--audit-level=high", "--json"],
        parse: ParseKind::NpmAuditJson,
        timeout: TIMEOUT_AUDIT,
    },
    StageDef {
        id: "pnpm-audit",
        label: "pnpm audit",
        program: "pnpm",
        args: &["audit", "--json"],
        parse: ParseKind::NpmAuditJson,
        timeout: TIMEOUT_AUDIT,
    },
    StageDef {
        id: "yarn-audit",
        label: "yarn audit",
        program: "yarn",
        // yarn classic emits ndjson, not the npm schema — tail only.
        parse: ParseKind::Raw,
        args: &["audit", "--json"],
        timeout: TIMEOUT_AUDIT,
    },
    StageDef {
        id: "go-vet",
        label: "go vet",
        program: "go",
        args: &["vet", "./..."],
        parse: ParseKind::TextColons,
        timeout: TIMEOUT_BUILD,
    },
    StageDef {
        id: "govulncheck",
        label: "govulncheck",
        program: "govulncheck",
        args: &["./..."],
        parse: ParseKind::Raw,
        timeout: TIMEOUT_AUDIT,
    },
    StageDef {
        id: "ruff",
        label: "ruff check",
        program: "ruff",
        // The line format is pinned: newer ruff versions print a multi-line
        // "full" report by default, which the colon parser reads as nothing.
        args: &["check", ".", "--output-format=concise"],
        parse: ParseKind::TextColons,
        timeout: TIMEOUT_BUILD,
    },
    StageDef {
        id: "pip-audit",
        label: "pip-audit",
        program: "pip-audit",
        // Bare, pip-audit checks the Python environment it is installed in,
        // not the project; detect_stages points it at requirements.txt.
        args: &[],
        parse: ParseKind::Raw,
        timeout: TIMEOUT_AUDIT,
    },
];

/// The stage list a workspace gets: every marker present contributes its
/// chain, so polyglot repos run all of them. Node only when a lockfile
/// exists to audit against.
fn detect_stages(root: &str) -> Vec<StageDef> {
    let has = |name: &str| std::path::Path::new(root).join(name).exists();
    let mut out: Vec<StageDef> = Vec::new();
    let mut push = |id: &'static str| {
        if let Some(s) = STAGES.iter().find(|s| s.id == id) {
            out.push(s.clone());
        }
    };
    if has("Cargo.toml") {
        push("cargo-clippy");
        push("cargo-audit");
    }
    if has("package.json") {
        if has("package-lock.json") {
            push("npm-audit");
        } else if has("pnpm-lock.yaml") {
            push("pnpm-audit");
        } else if has("yarn.lock") {
            push("yarn-audit");
        }
    }
    if has("go.mod") {
        push("go-vet");
        push("govulncheck");
    }
    if has("pyproject.toml") || has("requirements.txt") {
        push("ruff");
        push("pip-audit");
    }
    if has("requirements.txt")
        && let Some(stage) = out.iter_mut().find(|s| s.id == "pip-audit")
    {
        stage.args = &["-r", "requirements.txt"];
    }
    out
}

/// One stage of a run: the tool, and the folder below the workspace root it
/// runs in ("" = the root itself).
#[derive(Clone)]
struct PlannedStage {
    def: StageDef,
    dir: String,
}

impl PlannedStage {
    /// The wire id: the stage id, plus the folder for a sub-folder stage.
    fn id(&self) -> String {
        if self.dir.is_empty() {
            self.def.id.to_string()
        } else {
            format!("{}@{}", self.def.id, self.dir)
        }
    }

    fn label(&self) -> String {
        if self.dir.is_empty() {
            self.def.label.to_string()
        } else {
            format!("{} ({})", self.def.label, self.dir)
        }
    }

    fn cwd(&self, root: &str) -> String {
        if self.dir.is_empty() {
            root.to_string()
        } else {
            std::path::Path::new(root)
                .join(&self.dir)
                .to_string_lossy()
                .into_owned()
        }
    }
}

/// Sub-folders never looked into for toolchain markers: dependency and
/// build trees carry manifests of their own that are not the project's.
const SUB_SKIP_DIRS: [&str; 5] = ["node_modules", "target", "dist", "build", "vendor"];
/// At most this many sub-folders contribute stages.
const MAX_SUB_DIRS: usize = 8;

/// The stages of a workspace: the root's chains, then those of its direct
/// sub-folders — a project with `package.json` on top and the Rust side in a
/// folder below would otherwise never get clippy or cargo audit. A
/// sub-folder adds only chains the root does not run itself (a workspace
/// manifest on top already covers its members). Symlinked folders are not
/// followed.
fn plan_stages(root: &str) -> Vec<PlannedStage> {
    let mut out: Vec<PlannedStage> = detect_stages(root)
        .into_iter()
        .map(|def| PlannedStage {
            def,
            dir: String::new(),
        })
        .collect();
    let root_ids: Vec<&'static str> = out.iter().map(|p| p.def.id).collect();
    let mut dirs: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|name| !name.starts_with('.') && !SUB_SKIP_DIRS.contains(&name.as_str()))
        .collect();
    dirs.sort();
    let mut used = 0usize;
    for dir in dirs {
        let sub = std::path::Path::new(root).join(&dir);
        let stages: Vec<StageDef> = detect_stages(&sub.to_string_lossy())
            .into_iter()
            .filter(|s| !root_ids.contains(&s.id))
            .collect();
        if stages.is_empty() {
            continue;
        }
        if used == MAX_SUB_DIRS {
            break;
        }
        used += 1;
        out.extend(stages.into_iter().map(|def| PlannedStage {
            def,
            dir: dir.clone(),
        }));
    }
    out
}

/// One stage as the launch form lists it.
#[derive(serde::Serialize)]
pub struct AuditStageInfo {
    pub id: String,
    pub label: String,
}

#[derive(serde::Serialize)]
pub struct AuditPlan {
    pub stages: Vec<AuditStageInfo>,
    /// Whether `audit-findings.md` already sits in the workspace root —
    /// the launch form asks append/fresh only when it does.
    pub report_exists: bool,
}

#[tauri::command]
pub fn audit_plan(root: Option<String>) -> AuditPlan {
    let root = root.unwrap_or_default();
    if root.is_empty() {
        return AuditPlan {
            stages: Vec::new(),
            report_exists: false,
        };
    }
    AuditPlan {
        stages: plan_stages(&root)
            .into_iter()
            .map(|s| AuditStageInfo {
                id: s.id(),
                label: s.label(),
            })
            .collect(),
        report_exists: std::path::Path::new(&root)
            .join("audit-findings.md")
            .exists(),
    }
}

// -- stage runner ------------------------------------------------------------

enum StageOutcome {
    /// Spawned and exited; the caller maps the exit code.
    Ran,
    /// The binary is missing (or unspawnable): a skip, never a failure.
    Skipped(String),
    TimedOut,
    /// The user stopped the audit while the stage was running.
    Stopped,
}

struct StageRun {
    outcome: StageOutcome,
    /// Exit status once the child exited; None on skip/timeout.
    code: Option<i32>,
    findings: Vec<Finding>,
    tail: String,
}

/// Reads a pipe into a capped buffer on its own thread and hands the bytes
/// back; the pipe closes when the child dies, so the thread ends with it.
fn read_capped_stream<R: std::io::Read + Send + 'static>(reader: R) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut limited = reader.take(MAX_STREAM_BYTES);
        let mut buf = Vec::new();
        let _ = limited.read_to_end(&mut buf);
        // At the cap, keep draining into a sink so the read end stays open
        // until the child dies: a closed pipe would kill it with EPIPE and
        // a verbose tool would get a bogus crash instead of its real result.
        if buf.len() as u64 >= MAX_STREAM_BYTES {
            let _ = std::io::copy(&mut limited, &mut std::io::sink());
        }
        let _ = tx.send(buf);
    });
    rx
}

fn run_stage(stage: &StageDef, cwd: &str, stopped: &dyn Fn() -> bool) -> StageRun {
    // On Windows npm, pnpm and yarn are .cmd scripts: resolve them by their
    // full name on PATH, the way the MCP servers are started. Not found, the
    // bare name stays and the spawn reports the tool as missing.
    #[cfg(windows)]
    let mut cmd = Command::new(crate::commands::mcp::resolve(stage.program));
    #[cfg(not(windows))]
    let mut cmd = Command::new(stage.program);
    cmd.args(stage.args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::commands::exec::CREATE_NO_WINDOW);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let detail = if e.kind() == std::io::ErrorKind::NotFound {
                format!("{}: tool not installed", stage.program)
            } else {
                format!("{}: {e}", stage.program)
            };
            return StageRun {
                outcome: StageOutcome::Skipped(detail),
                code: None,
                findings: Vec::new(),
                tail: String::new(),
            };
        }
    };
    let out_rx = read_capped_stream(child.stdout.take().unwrap());
    let err_rx = read_capped_stream(child.stderr.take().unwrap());

    let start = Instant::now();
    let mut code: Option<i32> = None;
    // A stop click must kill the child within one poll tick, not at the
    // stage timeout: a 10-minute build would otherwise outlive the user's
    // intent and keep the card (and its timer) live.
    enum WaitEnd {
        Exited,
        TimedOut,
        Stopped,
    }
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                code = status.code();
                break WaitEnd::Exited;
            }
            Ok(None) => {
                if stopped() {
                    let _ = child.kill();
                    let _ = child.wait();
                    break WaitEnd::Stopped;
                }
                if start.elapsed() >= stage.timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break WaitEnd::TimedOut;
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(_) => break WaitEnd::TimedOut,
        }
    };
    // The pipes close once the child (and any grandchild holding them) is
    // dead; the short timeout keeps a stuck holder from wedging the stage.
    let stdout = out_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_default();
    let stderr = err_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();

    let findings = if matches!(end, WaitEnd::Exited) {
        parse_findings(stage.parse, &stdout, &stderr)
    } else {
        Vec::new()
    };
    let tail_src = if stderr.is_empty() { &stdout } else { &stderr };
    let tail: String = tail_src
        .chars()
        .skip(tail_src.chars().count().saturating_sub(TAIL_CHARS))
        .collect();
    StageRun {
        outcome: match end {
            WaitEnd::Exited => StageOutcome::Ran,
            WaitEnd::TimedOut => StageOutcome::TimedOut,
            WaitEnd::Stopped => StageOutcome::Stopped,
        },
        code,
        findings,
        tail,
    }
}

/// The line of a failed stage's output that says the tool itself is not
/// there: `cargo audit` without cargo-audit installed and `cargo clippy`
/// without the component both start fine (cargo is there) and then exit
/// non-zero. Deliberately narrow — only these two wordings count, so a real
/// failure is never read as "not installed".
fn missing_tool_line(tail: &str) -> Option<&str> {
    tail.lines().map(str::trim).find(|line| {
        let lower = line.to_lowercase();
        lower.contains("no such command") || lower.contains("is not installed for the toolchain")
    })
}

/// Maps a finished stage to the wire status + one-line detail.
fn finalize(run: &StageRun) -> (&'static str, String) {
    match &run.outcome {
        StageOutcome::Skipped(d) => ("skipped", d.clone()),
        StageOutcome::TimedOut => ("timeout", "killed: the stage outlived its timeout".into()),
        StageOutcome::Stopped => ("skipped", "stopped by user".into()),
        StageOutcome::Ran if run.code == Some(0) => {
            if run.findings.is_empty() {
                ("ok", "exit 0".to_string())
            } else {
                ("warn", format!("exit 0, {} finding(s)", run.findings.len()))
            }
        }
        // A missing tool is a skip, like a missing binary — not a failed
        // check the report would count as a failing stage.
        StageOutcome::Ran if run.findings.is_empty() && missing_tool_line(&run.tail).is_some() => {
            let line = missing_tool_line(&run.tail).unwrap_or_default();
            (
                "skipped",
                format!("tool not installed: {}", clip_desc(line)),
            )
        }
        StageOutcome::Ran => (
            "fail",
            match run.code {
                Some(c) => format!("exit {c}, {} finding(s)", run.findings.len()),
                None => format!("{} finding(s)", run.findings.len()),
            },
        ),
    }
}

// -- parsers -----------------------------------------------------------------

fn parse_findings(kind: ParseKind, stdout: &str, stderr: &str) -> Vec<Finding> {
    let text = format!("{stdout}\n{stderr}");
    match kind {
        ParseKind::Clippy => parse_clippy(&text),
        ParseKind::CargoAuditJson => parse_cargo_audit_json(stdout),
        ParseKind::NpmAuditJson => parse_npm_audit_json(stdout),
        ParseKind::TextColons => parse_text_colons(&text),
        ParseKind::Raw => Vec::new(),
    }
}

/// Clippy diagnostics: `error:`/`warning:` line, then ` --> path:line:col`.
/// With `-D warnings` everything arrives as `error:`, so error maps to
/// warning and warning to note — the gate already failed the stage either
/// way; the findings are the detail.
fn parse_clippy(text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut pending: Option<(Severity, String)> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("error:") {
            pending = Some((Severity::Warning, rest.trim().to_string()));
        } else if let Some(rest) = line.strip_prefix("warning:") {
            pending = Some((Severity::Note, rest.trim().to_string()));
        } else if let Some(idx) = line.find("--> ") {
            let Some((sev, msg)) = pending.take() else {
                continue;
            };
            let loc = line[idx + 4..].trim();
            let parts: Vec<&str> = loc.split(':').collect();
            if parts.len() < 2 {
                continue;
            }
            let file = parts[0].to_string();
            let line_no = parts[1].parse::<u32>().unwrap_or(0);
            out.push(Finding {
                severity: sev,
                file,
                line: line_no,
                description: clip_desc(&msg),
                suggestion: String::new(),
            });
            if out.len() >= MAX_FINDINGS_PER_STAGE {
                break;
            }
        }
    }
    out
}

/// `cargo audit --json` (schema verified live 2026-12-09): real
/// advisories under `vulnerabilities.list`, informational ones grouped by
/// kind under `warnings`.
fn parse_cargo_audit_json(stdout: &str) -> Vec<Finding> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |sev: Severity, entry: &serde_json::Value| {
        if out.len() >= MAX_FINDINGS_PER_STAGE {
            return;
        }
        let advisory = entry.get("advisory").unwrap_or(entry);
        let id = advisory
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("RUSTSEC-unknown");
        let pkg = entry.get("package");
        let name = pkg
            .and_then(|p| p.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let version = pkg
            .and_then(|p| p.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let title = advisory
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("advisory");
        out.push(Finding {
            severity: sev,
            file: "Cargo.lock".into(),
            line: 0,
            description: clip_desc(&format!("[{id}] {name} {version}: {title}")),
            suggestion: String::new(),
        });
    };
    if let Some(list) = v
        .pointer("/vulnerabilities/list")
        .and_then(|l| l.as_array())
    {
        for entry in list {
            push(Severity::Warning, entry);
        }
    }
    if let Some(warnings) = v.get("warnings").and_then(|w| w.as_object()) {
        for (kind, entries) in warnings {
            let sev = if kind == "unsound" {
                Severity::Warning
            } else {
                Severity::Note
            };
            if let Some(list) = entries.as_array() {
                for entry in list {
                    push(sev, entry);
                }
            }
        }
    }
    out
}

/// `npm audit --json` v2: `vulnerabilities` is a dict keyed by package
/// name; severity drives the chip, everything else is lenient (a missing
/// field degrades, never fails).
fn parse_npm_audit_json(stdout: &str) -> Vec<Finding> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let Some(entries) = v.get("vulnerabilities").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, entry) in entries {
        if out.len() >= MAX_FINDINGS_PER_STAGE {
            break;
        }
        let sev = match entry.get("severity").and_then(|s| s.as_str()) {
            Some("critical") => Severity::Critical,
            Some("high") => Severity::Warning,
            Some("moderate") | Some("low") => Severity::Note,
            _ => continue,
        };
        let range = entry.get("range").and_then(|r| r.as_str()).unwrap_or("?");
        let mut desc = format!("{name} {range} ({})", sev.label());
        if let Some(via) = entry.get("via").and_then(|v| v.as_array()) {
            let titles: Vec<&str> = via
                .iter()
                .filter_map(|x| x.get("title").and_then(|t| t.as_str()))
                .collect();
            if !titles.is_empty() {
                desc.push_str(&format!(" — via {}", titles.join(", ")));
            }
        }
        out.push(Finding {
            severity: sev,
            file: "package-lock.json".into(),
            line: 0,
            description: clip_desc(&desc),
            suggestion: String::new(),
        });
    }
    out
}

/// `path:line:col: message` lines (go vet, ruff check). Lines that do not
/// start with a colon-bearing path are ignored.
fn parse_text_colons(text: &str) -> Vec<Finding> {
    let mut out = Vec::new();
    for line in text.lines() {
        if out.len() >= MAX_FINDINGS_PER_STAGE {
            break;
        }
        let Some(first) = line.find(':') else {
            continue;
        };
        let Some(second) = line[first + 1..].find(':').map(|i| i + first + 1) else {
            continue;
        };
        let file = &line[..first];
        if file.is_empty() || file.contains(' ') || file.starts_with(char::is_whitespace) {
            continue;
        }
        let line_no = line[first + 1..second].parse::<u32>().unwrap_or(0);
        // go vet / ruff use `path:line:col: msg`; two-colon tools use
        // `path:line: msg`. Skip the column only when it is numeric, so a
        // message starting with a number-less word stays intact.
        let rest = &line[second + 1..];
        let msg = match rest.find(':') {
            Some(c) if rest[..c].chars().all(|ch| ch.is_ascii_digit()) && !rest[..c].is_empty() => {
                rest[c + 1..].trim()
            }
            _ => rest.trim(),
        };
        if msg.is_empty() || !line_no_is_reasonable(line_no) {
            continue;
        }
        out.push(Finding {
            severity: Severity::Warning,
            file: file.to_string(),
            line: line_no,
            description: clip_desc(msg),
            suggestion: String::new(),
        });
    }
    out
}

fn line_no_is_reasonable(n: u32) -> bool {
    (1..=10_000_000).contains(&n)
}

fn clip_desc(msg: &str) -> String {
    let mut clipped: String = msg.chars().take(240).collect();
    if msg.chars().count() > 240 {
        clipped.push('…');
    }
    clipped
}

// -- report file -------------------------------------------------------------

/// UTC civil date from days since the epoch (Howard Hinnant's algorithm);
/// no chrono in the dep tree for one timestamp.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// (file suffix, header line) for one run, e.g. ("20261209-1504",
/// "2026-12-09 15:04 UTC").
pub(crate) fn utc_stamp() -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        format!(
            "{y:04}{m:02}{d:02}-{:02}{:02}",
            tod / 3600,
            (tod % 3600) / 60
        ),
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
            tod / 3600,
            (tod % 3600) / 60
        ),
    )
}

/// The markdown section for one run: findings per stage that produced any,
/// a one-line-per-stage status list for the rest, and the summary counts.
/// Raw tails stay in the UI, out of the file.
fn build_report_section(task: &crate::commands::agents::AgentTask) -> String {
    let (_, header) = utc_stamp();
    let mut out = String::new();
    out.push_str(&format!("## Run {header}\n\n"));
    let mut counts = [0usize; 3];
    for stage in &task.audit_stages {
        if stage.findings.is_empty() {
            continue;
        }
        out.push_str(&format!("### {} — {}\n\n", stage.label, stage.status));
        for f in &stage.findings {
            counts[sev_idx(f.severity)] += 1;
            out.push_str(&format!(
                "- {} · {}:{} — {}\n",
                f.severity.label(),
                f.file,
                f.line,
                f.description
            ));
            if !f.suggestion.is_empty() {
                out.push_str(&format!("  - fix: {}\n", f.suggestion));
            }
        }
        out.push('\n');
    }
    let quiet: Vec<&AuditStage> = task
        .audit_stages
        .iter()
        .filter(|s| s.findings.is_empty())
        .collect();
    if !quiet.is_empty() {
        out.push_str("### Stages without findings\n\n");
        for s in quiet {
            out.push_str(&format!("- {} — {}: {}\n", s.label, s.status, s.detail));
        }
        out.push('\n');
    }
    let failed = task
        .audit_stages
        .iter()
        .filter(|s| s.status == "fail")
        .count();
    out.push_str(&format!(
        "Summary: {} critical / {} warning / {} note findings, {failed} failing stage(s).\n",
        counts[0], counts[1], counts[2]
    ));
    out
}

fn sev_idx(s: Severity) -> usize {
    match s {
        Severity::Critical => 0,
        Severity::Warning => 1,
        Severity::Note => 2,
    }
}

/// A timestamped sibling name for fresh runs and same-second reruns, so an
/// existing report is never overwritten silently.
fn fresh_report_path(root: &str) -> std::path::PathBuf {
    let (suffix, _) = utc_stamp();
    let mut path = std::path::Path::new(root).join(format!("audit-findings-{suffix}.md"));
    let mut n = 2;
    while occupied(&path) {
        path = std::path::Path::new(root).join(format!("audit-findings-{suffix}-{n}.md"));
        n += 1;
    }
    path
}

/// Whether anything sits at `path` — a dangling symlink included, which
/// `exists()` reports as free.
fn occupied(path: &std::path::Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn is_symlink(path: &std::path::Path) -> bool {
    path.symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Writes the report through a temp file in the same folder and a rename:
/// a crash or a full disk mid-write leaves the old report whole instead of
/// a truncated one.
fn write_report_atomic(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let (suffix, _) = utc_stamp();
    let temp = dir.join(format!(
        ".audit-findings-{suffix}-{}.tmp",
        std::process::id()
    ));
    let written = (|| {
        // create_new: never writes through something already sitting there.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// Writes (or appends) the report. Append keeps the old runs as dated
/// sections in one file; fresh starts a timestamped file. Never overwrites
/// `audit-findings.md` silently: append is the only path that touches it
/// beyond a brand-new file.
fn write_findings_file(
    root: &str,
    mode: Option<&str>,
    task: &crate::commands::agents::AgentTask,
) -> Result<String, String> {
    let section = build_report_section(task);
    let base = std::path::Path::new(root).join("audit-findings.md");
    // First run lands on the plain name; "fresh" with the base already
    // there (or a same-second rerun) gets a timestamped sibling, so an
    // existing report is never overwritten silently.
    // A symlink at the report's name is never read or written through (a
    // repository can ship one pointing outside the project): the run goes
    // to a fresh file instead.
    let mut path = if (matches!(mode, Some("append")) || !occupied(&base)) && !is_symlink(&base) {
        base.clone()
    } else {
        fresh_report_path(root)
    };
    // Bounded read: the size is checked BEFORE reading, so a planted or
    // runaway report never spikes memory; an oversized existing report is
    // never truncated silently — the run diverts to a fresh file instead.
    let oversized = std::fs::metadata(&path)
        .map(|m| m.len() > MAX_REPORT_BYTES)
        .unwrap_or(false);
    let existing = if oversized {
        path = fresh_report_path(root);
        String::new()
    } else {
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            // There, but not readable as text (another encoding, locked):
            // treating that as "empty" would replace every earlier run with
            // this one. Divert like an oversized report.
            Err(_) => {
                path = fresh_report_path(root);
                String::new()
            }
            Ok(s) if s.len() as u64 <= MAX_REPORT_BYTES => s,
            // Grew between the check and the read: divert the same way.
            Ok(_) => {
                path = fresh_report_path(root);
                String::new()
            }
        }
    };
    let content = if existing.is_empty() {
        format!("# Norn Studio audit report\n\n{section}")
    } else {
        format!("{existing}\n{section}")
    };
    write_report_atomic(&path, &content).map_err(|e| format!("writing the report failed: {e}"))?;
    Ok(path.display().to_string())
}

// -- the run ----------------------------------------------------------------

fn task_stopped(agents: &AgentState, id: &str) -> bool {
    matches!(agents.get(id).map(|t| t.status), Some(TaskStatus::Stopped))
}

fn push_stage(agents: &AgentState, app: &tauri::AppHandle, task_id: &str, stage: AuditStage) {
    agents.update(app, task_id, |t| t.audit_stages.push(stage));
}

fn close_stage(
    agents: &AgentState,
    app: &tauri::AppHandle,
    task_id: &str,
    id: &str,
    result: AuditStage,
) {
    agents.update(app, task_id, |t| {
        if let Some(slot) = t.audit_stages.iter_mut().find(|s| s.id == id) {
            *slot = result;
        }
    });
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn audit_start(
    app: tauri::AppHandle,
    chat: State<'_, ChatState>,
    agents: State<'_, AgentState>,
    channel: String,
    workspace_root: String,
    stage_ids: Vec<String>,
    run_reviews: bool,
    write_report: bool,
    report_mode: Option<String>,
    config: Option<ProviderConfig>,
    conversation: Option<String>,
) -> Result<(), String> {
    let root = workspace_root;
    if !std::path::Path::new(&root).is_dir() {
        return Err("no workspace open".into());
    }
    let detected = plan_stages(&root);
    // stage_ids is the user's explicit selection: empty means "no deterministic
    // stages" (a reviews-only run), never "all detected". Duplicates are
    // collapsed so a stage is never run twice from one selection.
    let mut stages: Vec<PlannedStage> = Vec::new();
    for id in &stage_ids {
        let stage = detected
            .iter()
            .find(|s| s.id() == *id)
            .cloned()
            .ok_or_else(|| format!("unknown stage: {id}"))?;
        if !stages.iter().any(|s| s.id() == stage.id()) {
            stages.push(stage);
        }
    }
    if stages.is_empty() && !run_reviews {
        return Err("nothing to run: no stages selected".into());
    }
    if run_reviews && config.is_none() {
        return Err("chained reviews need a provider".into());
    }

    let agents = agents.inner().clone();
    agents.register(
        &app,
        crate::commands::agents::AgentTask {
            id: channel.clone(),
            parent: None,
            conversation: conversation.clone(),
            kind: "audit".into(),
            label: "Audit pipeline".into(),
            status: TaskStatus::Running,
            detail: format!("{} stage(s), reviews {run_reviews}", stages.len()),
            cancel_channel: Some(channel.clone()),
            started_ms: now_ms(),
            tools: Vec::new(),
            findings: Vec::new(),
            audit_stages: Vec::new(),
        },
    );

    // Any error after registration must still close the card: a zombie
    // "running" task would tick forever in the strip and the follow view.
    let mut report_detail: Option<String> = None;
    let body: Result<(), String> = async {
        for stage in &stages {
            if task_stopped(&agents, &channel) {
                break;
            }
            let stage_id = stage.id();
            let stage_label = stage.label();
            push_stage(
                &agents,
                &app,
                &channel,
                AuditStage {
                    id: stage_id.clone(),
                    label: stage_label.clone(),
                    status: "running",
                    detail: format!("{} {}", stage.def.program, stage.def.args.join(" ")),
                    findings: Vec::new(),
                    tail: String::new(),
                },
            );
            let stage_def = stage.def.clone();
            let root_for_run = stage.cwd(&root);
            let agents_for_stop = agents.clone();
            let channel_for_stop = channel.clone();
            let mut run = tokio::task::spawn_blocking(move || {
                run_stage(&stage_def, &root_for_run, &move || {
                    task_stopped(&agents_for_stop, &channel_for_stop)
                })
            })
            .await
            .map_err(|e| e.to_string())?;
            let (status, detail) = finalize(&run);
            let findings = std::mem::take(&mut run.findings);
            let tail = std::mem::take(&mut run.tail);
            close_stage(
                &agents,
                &app,
                &channel,
                &stage_id,
                AuditStage {
                    id: stage_id.clone(),
                    label: stage_label,
                    status,
                    detail,
                    findings,
                    tail,
                },
            );
        }

        if run_reviews && !task_stopped(&agents, &channel) {
            // The guard above rejected a missing provider; unwrap is total here.
            let cfg = config.clone().ok_or("chained reviews need a provider")?;
            let root_for_mat = root.clone();
            let material = tokio::task::spawn_blocking(move || {
                crate::commands::workflows::review_material(&root_for_mat)
            })
            .await
            .map_err(|e| e.to_string())?;
            // One clone for all reviewers: the material is up to ~200 KB and a
            // per-workflow clone would copy it once per review stage.
            let (material_ok, material_err) = match material {
                Ok(m) => (Some(m), None),
                Err(e) => (None, Some(e)),
            };
            for def in crate::commands::workflows::review_workflows() {
                if task_stopped(&agents, &channel) {
                    break;
                }
                let stage_id = format!("review-{}", def.id);
                let Some(material_ok) = &material_ok else {
                    push_stage(
                        &agents,
                        &app,
                        &channel,
                        AuditStage {
                            id: stage_id.clone(),
                            label: def.name.into(),
                            status: "skipped",
                            detail: format!(
                                "material: {}",
                                material_err.as_deref().unwrap_or("unavailable")
                            ),
                            findings: Vec::new(),
                            tail: String::new(),
                        },
                    );
                    continue;
                };
                let child_channel = format!("{channel}/review/{}", def.id);
                push_stage(
                    &agents,
                    &app,
                    &channel,
                    AuditStage {
                        id: stage_id.clone(),
                        label: def.name.into(),
                        status: "running",
                        detail: "reviewer turn running".to_string(),
                        findings: Vec::new(),
                        tail: String::new(),
                    },
                );
                let message = crate::commands::workflows::review_message(def, material_ok);
                if let Err(e) = runner::start_turn(
                    app.clone(),
                    &chat,
                    agents.clone(),
                    child_channel.clone(),
                    TurnRequest {
                        config: cfg.clone(),
                        messages: vec![ChatMessage {
                            role: "user".into(),
                            content: message,
                            tool_calls: None,
                            tool_call_id: None,
                            attachments: None,
                        }],
                        rules: None,
                        workspace_root: None,
                        skill_names: None,
                        web_tools: Some(false),
                        exec_tools: Some(false),
                        exec_scope: Some(conversation.clone().unwrap_or_else(|| channel.clone())),
                        auto_approve: false,
                        command_auto: false,
                        command_confined: false,
                        kind: "review".into(),
                        label: format!("{} (audit)", def.name),
                        report_finding: true,
                        local_tools: None,
                        ui_language: None,
                        answer_symbols: true,
                        ssh_targets: false,
                        plan_mode: false,
                    },
                ) {
                    close_stage(
                        &agents,
                        &app,
                        &channel,
                        &stage_id,
                        AuditStage {
                            id: stage_id.clone(),
                            label: def.name.into(),
                            status: "skipped",
                            detail: format!("turn could not start: {e}"),
                            findings: Vec::new(),
                            tail: String::new(),
                        },
                    );
                    continue;
                }
                wait_review(&agents, &app, &chat, &channel, &child_channel).await;
                let child = agents.get(&child_channel);
                // A runaway reviewer must not bloat the snapshot events or the
                // report: the same per-stage cap the parsers use applies here.
                let capped = |t: &crate::commands::agents::AgentTask| -> Vec<Finding> {
                    t.findings
                        .iter()
                        .take(MAX_FINDINGS_PER_STAGE)
                        .cloned()
                        .collect()
                };
                let (status, findings) = match &child {
                    Some(t) if t.status == TaskStatus::Done => {
                        if t.findings.is_empty() {
                            ("ok", Vec::new())
                        } else {
                            ("warn", capped(t))
                        }
                    }
                    Some(t) if t.status == TaskStatus::Failed => ("fail", capped(t)),
                    // A cancelled reviewer (audit stop or poll cap) may still hold
                    // partial findings; keep them so the report shows what was
                    // found before the cut instead of dropping it.
                    Some(t) if t.status == TaskStatus::Stopped => ("skipped", capped(t)),
                    _ => ("skipped", Vec::new()),
                };
                let detail = child
                    .as_ref()
                    .map(|t| t.detail.clone())
                    .unwrap_or_else(|| "review task vanished".to_string());
                close_stage(
                    &agents,
                    &app,
                    &channel,
                    &stage_id,
                    AuditStage {
                        id: stage_id.clone(),
                        label: def.name.into(),
                        status,
                        detail,
                        findings,
                        tail: String::new(),
                    },
                );
            }
        }

        if write_report {
            // A stopped audit still writes its report on purpose: stage
            // children are cooperative (they run to their cap), and the partial
            // results are the useful part of a stop.
            let task = agents.get(&channel);
            if let Some(task) = &task {
                let root_for_report = root.clone();
                let mode = report_mode.clone();
                let task_for_write = task.clone();
                let written = tokio::task::spawn_blocking(move || {
                    write_findings_file(&root_for_report, mode.as_deref(), &task_for_write)
                })
                .await
                .map_err(|e| e.to_string())?;
                let detail = match written {
                    Ok(path) => format!("report: {path}"),
                    Err(e) => format!("report failed: {e}"),
                };
                report_detail = Some(detail.clone());
                agents.update(&app, &channel, move |t| {
                    t.detail = detail;
                });
            }
        }

        Ok(())
    }
    .await;
    if let Err(e) = &body {
        let msg = e.clone();
        agents.update(&app, &channel, move |t| {
            if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                // A stage that was mid-run when the body errored would
                // otherwise strand its card at "running" forever.
                for s in &mut t.audit_stages {
                    if s.status == "running" {
                        s.status = "skipped";
                        s.detail = format!("audit stopped early: {msg}");
                    }
                }
                t.status = TaskStatus::Failed;
                t.detail = msg;
            }
        });
        return Err(e.clone());
    }
    agents.update(&app, &channel, |t| {
        if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
            let done = t.audit_stages.iter().filter(|s| s.status == "ok").count();
            t.status = TaskStatus::Done;
            // Keep the report outcome visible instead of clobbering it with
            // the stage count.
            t.detail = match report_detail.as_deref() {
                Some(r) => format!("{r} · {done} of {} stages ok", t.audit_stages.len()),
                None => format!("{} of {} stages ok", done, t.audit_stages.len()),
            };
        }
    });
    Ok(())
}

/// Waits for one chained review child to reach a terminal state, or gives
/// up at the poll cap; an audit stop cancels the child first.
async fn wait_review(
    agents: &AgentState,
    app: &tauri::AppHandle,
    chat: &ChatState,
    audit_channel: &str,
    child_channel: &str,
) {
    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let terminal = match agents.get(child_channel) {
            None => true,
            Some(t) => matches!(
                t.status,
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Stopped
            ),
        };
        if terminal {
            return;
        }
        // Cap expiry must not leave an orphan: a child still streaming
        // holds its governor slot and would survive every stop path, so
        // cancel it before returning.
        if start.elapsed() >= REVIEW_POLL_CAP {
            let _ = runner::cancel_turn(app, chat, agents, child_channel);
            return;
        }
        if task_stopped(agents, audit_channel) {
            let _ = runner::cancel_turn(app, chat, agents, child_channel);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn finding(sev: Severity, file: &str, line: u32) -> Finding {
        Finding {
            severity: sev,
            file: file.into(),
            line,
            description: String::new(),
            suggestion: String::new(),
        }
    }

    #[test]
    fn civil_dates_match_known_epoch_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(1), (1970, 1, 2));
        assert_eq!(civil_from_days(10957), (2000, 1, 1));
        assert_eq!(civil_from_days(19723), (2024, 1, 1));
        assert_eq!(civil_from_days(19782), (2024, 2, 29));
        assert_eq!(civil_from_days(20796), (2026, 12, 9));
    }

    #[test]
    fn clippy_parser_maps_error_and_warning() {
        let text = "error: unused variable: `x`\n --> src/lib.rs:12:9\n   |\nwarning: something\n --> src/other.rs:3:1\n";
        let f = parse_clippy(text);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].severity, Severity::Warning);
        assert_eq!(f[0].file, "src/lib.rs");
        assert_eq!(f[0].line, 12);
        assert_eq!(f[1].severity, Severity::Note);
        assert_eq!((f[1].file.as_str(), f[1].line), ("src/other.rs", 3));
    }

    #[test]
    fn clippy_parser_ignores_stray_arrows() {
        // A "-->" line with no preceding diagnostic must not panic or invent.
        assert!(parse_clippy("some --> src/x.rs:1:2 output").is_empty());
    }

    #[test]
    fn cargo_audit_json_splits_real_and_informational() {
        let json = r#"{
            "vulnerabilities": {"found": true, "count": 1, "list": [
                {"advisory": {"id": "RUSTSEC-1", "title": "bad"}, "package": {"name": "crate-a", "version": "1.0.0"}}
            ]},
            "warnings": {"unmaintained": [
                {"advisory": {"id": "RUSTSEC-2", "title": "gone"}, "package": {"name": "crate-b", "version": "0.1.0"}}
            ]}
        }"#;
        let f = parse_cargo_audit_json(json);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].severity, Severity::Warning);
        assert!(f[0].description.contains("RUSTSEC-1"));
        assert_eq!(f[1].severity, Severity::Note);
        assert_eq!(f[1].file, "Cargo.lock");
    }

    #[test]
    fn npm_audit_json_maps_severities_and_skips_info() {
        let json = r#"{
            "auditReportVersion": 2,
            "vulnerabilities": {
                "pkg-a": {"name": "pkg-a", "severity": "high", "range": "<2.0.0",
                          "via": [{"title": "xss in pkg-a"}]},
                "pkg-b": {"name": "pkg-b", "severity": "critical", "range": "*"},
                "pkg-c": {"name": "pkg-c", "severity": "info", "range": "*"}
            }
        }"#;
        let f = parse_npm_audit_json(json);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].severity, Severity::Warning);
        assert!(f[0].description.contains("via xss in pkg-a"));
        assert_eq!(f[1].severity, Severity::Critical);
    }

    #[test]
    fn text_colons_parser_reads_vet_style_lines() {
        let text = "./cmd/x.go:10:2: printf argument mismatch\nok  1\nnot a location\n";
        let f = parse_text_colons(text);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].file, "./cmd/x.go");
        assert_eq!(f[0].line, 10);
        // The column segment must not leak into the message.
        assert_eq!(f[0].description, "printf argument mismatch");
    }

    /// npm, pnpm and yarn are .cmd scripts on Windows: a stage must start
    /// them instead of reporting the tool as missing.
    #[cfg(windows)]
    #[test]
    fn a_cmd_script_runs_as_a_stage() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool.cmd"), "@echo ran %1\r\n").unwrap();
        let program: &'static str = Box::leak(
            dir.path()
                .join("tool")
                .to_string_lossy()
                .into_owned()
                .into_boxed_str(),
        );
        let stage = StageDef {
            id: "tool",
            label: "tool",
            program,
            args: &["audit"],
            parse: ParseKind::Raw,
            timeout: Duration::from_secs(30),
        };
        let run = run_stage(&stage, &dir.path().to_string_lossy(), &|| false);
        assert_eq!(run.code, Some(0));
        assert!(run.tail.contains("ran audit"), "{}", run.tail);
    }

    #[test]
    fn detection_follows_markers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        assert!(detect_stages(root).is_empty());
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("go.mod"), "").unwrap();
        std::fs::write(dir.path().join("package.json"), "").unwrap();
        let ids: Vec<&str> = detect_stages(root).iter().map(|s| s.id).collect();
        // node chain stays out until a lockfile names the package manager
        assert_eq!(
            ids,
            vec!["cargo-clippy", "cargo-audit", "go-vet", "govulncheck"]
        );
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        let ids: Vec<&str> = detect_stages(root).iter().map(|s| s.id).collect();
        assert!(ids.contains(&"pnpm-audit"));
    }

    #[test]
    fn report_append_keeps_old_runs_and_fresh_starts_new() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let mut task = crate::commands::agents::AgentTask {
            id: "t".into(),
            parent: None,
            conversation: None,
            kind: "audit".into(),
            label: "Audit pipeline".into(),
            status: TaskStatus::Done,
            detail: String::new(),
            cancel_channel: None,
            started_ms: 0,
            tools: Vec::new(),
            findings: Vec::new(),
            audit_stages: vec![AuditStage {
                id: "cargo-clippy".into(),
                label: "cargo clippy".into(),
                status: "warn",
                detail: "exit 0, 1 finding(s)".into(),
                findings: vec![finding(Severity::Warning, "src/lib.rs", 12)],
                tail: String::new(),
            }],
        };
        // First run (no base file) lands on the plain name.
        let p1 = write_findings_file(root, None, &task).unwrap();
        assert_eq!(
            std::path::Path::new(&p1),
            dir.path().join("audit-findings.md")
        );
        task.audit_stages[0].findings = vec![finding(Severity::Note, "src/x.rs", 1)];
        let p2 = write_findings_file(root, Some("append"), &task).unwrap();
        assert_eq!(p2, p1);
        let first = std::fs::read_to_string(&p2).unwrap();
        let p3 = write_findings_file(root, Some("append"), &task).unwrap();
        let second = std::fs::read_to_string(&p3).unwrap();
        assert!(second.starts_with(&first[..60]));
        assert!(second.matches("## Run ").count() >= 2);
        // "fresh" with the base existing never touches it.
        let before_fresh = std::fs::read_to_string(&p1).unwrap();
        let p4 = write_findings_file(root, Some("fresh"), &task).unwrap();
        assert_ne!(p4, p1);
        assert!(std::fs::read_to_string(&p4).unwrap().contains("## Run "));
        assert_eq!(std::fs::read_to_string(&p1).unwrap(), before_fresh);
    }

    fn audit_task(stages: Vec<AuditStage>) -> crate::commands::agents::AgentTask {
        crate::commands::agents::AgentTask {
            id: "t".into(),
            parent: None,
            conversation: None,
            kind: "audit".into(),
            label: "Audit pipeline".into(),
            status: TaskStatus::Done,
            detail: String::new(),
            cancel_channel: None,
            started_ms: 0,
            tools: Vec::new(),
            findings: Vec::new(),
            audit_stages: stages,
        }
    }

    fn ran(code: i32, tail: &str) -> StageRun {
        StageRun {
            outcome: StageOutcome::Ran,
            code: Some(code),
            findings: Vec::new(),
            tail: tail.into(),
        }
    }

    #[test]
    fn missing_subcommand_is_a_skip_not_a_failed_check() {
        let (status, detail) = finalize(&ran(
            101,
            "error: no such command: `audit`\n\n\tView all installed commands with `cargo --list`\n",
        ));
        assert_eq!(status, "skipped");
        assert!(detail.contains("no such command"));
        let (status, _) = finalize(&ran(
            1,
            "error: 'cargo-clippy' is not installed for the toolchain 'stable'\n",
        ));
        assert_eq!(status, "skipped");
        // A real failure stays one.
        let (status, _) = finalize(&ran(101, "error: could not compile `demo`\n"));
        assert_eq!(status, "fail");
        // And findings always win over the wording of the tail.
        let mut with_findings = ran(101, "error: no such command: `x`\n");
        with_findings.findings = vec![finding(Severity::Warning, "src/lib.rs", 1)];
        assert_eq!(finalize(&with_findings).0, "fail");
    }

    #[test]
    fn pip_audit_checks_the_projects_requirements() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();
        let args = |root: &str| {
            detect_stages(root)
                .into_iter()
                .find(|s| s.id == "pip-audit")
                .unwrap()
                .args
                .to_vec()
        };
        assert!(args(root).is_empty());
        std::fs::write(dir.path().join("requirements.txt"), "").unwrap();
        assert_eq!(args(root), vec!["-r", "requirements.txt"]);
    }

    #[test]
    fn sub_folder_chains_join_the_plan_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        std::fs::write(dir.path().join("package.json"), "").unwrap();
        std::fs::write(dir.path().join("package-lock.json"), "").unwrap();
        for sub in ["backend", "node_modules", ".hidden", "web"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("backend").join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("node_modules").join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join(".hidden").join("Cargo.toml"), "").unwrap();
        // The root already runs npm audit: the sub-folder does not repeat it.
        std::fs::write(dir.path().join("web").join("package.json"), "").unwrap();
        std::fs::write(dir.path().join("web").join("package-lock.json"), "").unwrap();
        let plan = plan_stages(root);
        let ids: Vec<String> = plan.iter().map(PlannedStage::id).collect();
        assert_eq!(
            ids,
            vec!["npm-audit", "cargo-clippy@backend", "cargo-audit@backend"]
        );
        assert_eq!(plan[1].label(), "cargo clippy (-D warnings) (backend)");
        assert_eq!(plan[0].cwd(root), root);
        assert_eq!(
            std::path::Path::new(&plan[1].cwd(root)),
            dir.path().join("backend")
        );
    }

    #[test]
    fn append_never_replaces_a_report_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let base = dir.path().join("audit-findings.md");
        // Not UTF-8 (saved by hand in another encoding).
        let old: &[u8] = &[0xff, 0xfe, b'o', 0, b'l', 0, b'd', 0];
        std::fs::write(&base, old).unwrap();
        let task = audit_task(Vec::new());
        let written = write_findings_file(root, Some("append"), &task).unwrap();
        assert_ne!(std::path::Path::new(&written), base);
        assert_eq!(std::fs::read(&base).unwrap(), old);
        assert!(
            std::fs::read_to_string(&written)
                .unwrap()
                .contains("## Run ")
        );
        // No temp file is left behind.
        let leftovers = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[cfg(unix)]
    #[test]
    fn report_is_not_written_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let target = outside.path().join("elsewhere.md");
        std::fs::write(&target, "untouched").unwrap();
        let base = dir.path().join("audit-findings.md");
        std::os::unix::fs::symlink(&target, &base).unwrap();
        let task = audit_task(Vec::new());
        for mode in [Some("append"), None] {
            let written = write_findings_file(root, mode, &task).unwrap();
            assert_ne!(std::path::Path::new(&written), base);
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
        assert!(is_symlink(&base));
    }
}
