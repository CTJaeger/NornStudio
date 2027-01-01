//! Built-in specialist review workflows (Phase 3c).
//!
//! Each workflow is a fixed prompt template plus the `report_finding` tool:
//! a run starts a normal turn on any user-picked provider, the reviewer
//! reports findings as tool calls (schema-validated by the wire, so the
//! model gets its arguments back on a malformed call), and the turn ends
//! when it answers in plain text. The prompts are model-facing English and
//! live HERE — the frontend only ever sends a workflow id, never prompt
//! text, so the review surface cannot be widened from the UI side.

use std::io::Read as _;
use std::sync::Arc;

use tauri::State;

use crate::commands::agents::AgentState;
use crate::commands::runner::{self, ChatState, TurnRequest};
use crate::providers::{ProviderConfig, ToolSpec};

/// Cap for the assembled review material (diff or file), in characters.
/// A diff bigger than this is truncated with a visible marker — the reviewer
/// sees that it missed the tail instead of silently getting a short view.
const MAX_MATERIAL_CHARS: usize = 200_000;
/// Per-file cap inside a multi-file diff, so one generated file cannot eat
/// the whole budget.
const MAX_PER_FILE_CHARS: usize = 40_000;
/// Raw bytes read from one file before truncation: the read itself is
/// bounded so a huge file never lands whole in memory. A character takes at
/// most four bytes, so this always covers the per-file cap.
const MAX_RAW_FILE_BYTES: u64 = 4 * MAX_PER_FILE_CHARS as u64;
/// A NUL byte this early marks a file as binary, the way git tells them.
const BINARY_PROBE_BYTES: usize = 8 * 1024;
/// Share of the model's context window the material may fill, in percent.
/// The prompt, the reporting rules, the findings and the verdict need the
/// rest, and the turn stops at 85 % (runner: CONTEXT_PAUSE_PER_MILLE).
const MATERIAL_WINDOW_PERCENT: usize = 60;

/// One built-in workflow, as the launch form lists it.
#[derive(serde::Serialize)]
pub struct WorkflowInfo {
    pub id: String,
    pub name: String,
    pub description: String,
}

pub(crate) struct WorkflowDef {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    description: &'static str,
    prompt: &'static str,
}

/// `pub(crate)`: the Phase 3d audit pipeline chains the four workflows on
/// the worktree diff after its deterministic stages.
pub(crate) fn review_workflows() -> &'static [WorkflowDef] {
    WORKFLOWS
}

/// The full first-message body for one review run: prompt + material + the
/// shared reporting rules, in one place so the audit chain and the launch
/// form cannot drift.
pub(crate) fn review_message(def: &WorkflowDef, material: &str) -> String {
    format!(
        "{}--- REVIEW MATERIAL ---\n{}\n\n{}",
        def.prompt, material, REPORT_RULES
    )
}

/// `pub(crate)`: the audit chain reviews the worktree diff.
pub(crate) fn review_material(root: &str) -> Result<String, String> {
    assemble_material(
        root,
        &ReviewTarget {
            kind: "diff".into(),
            path: None,
        },
    )
}

/// The shared tail: how findings travel and how the turn closes. Kept out
/// of the per-workflow prompts so the four stay parallel by construction.
const REPORT_RULES: &str = "Report each concrete issue with the report_finding tool: severity is critical (exploitable or data-losing), warning (real defect or serious perf hazard) or note (smaller but actionable); file is the repo-relative path; line is the 1-based line in that file; description says what is wrong; suggestion says the concrete fix. Only report what you are at least fairly confident about — a short list of real findings beats a long list of maybes. When you are done, answer in plain text with a one-paragraph verdict.";

const WORKFLOWS: &[WorkflowDef] = &[
    WorkflowDef {
        id: "security",
        name: "Security review",
        description: "Exploitable weaknesses: injection, authz gaps, secrets, unsafe deserialization, path traversal.",
        prompt: "You are a senior security engineer reviewing a change. Look for weaknesses an attacker could exploit: injection (SQL, command, template), authorization gaps, secrets or tokens in code, unsafe deserialization, path traversal, insecure crypto, and anything that turns untrusted input into code or file access. Ignore theoretical hardening and style. Verify each suspicion against the material before reporting it.\n\n",
    },
    WorkflowDef {
        id: "performance",
        name: "Performance review",
        description: "Hot-path waste: quadratic walks, unbounded buffers, needless copies and I/O.",
        prompt: "You are a performance engineer reviewing a change. Look for work that scales badly or repeats needlessly on a hot path: quadratic loops over data, unbounded buffers or caches, needless clones/allocations, blocking I/O on async paths, and re-computation inside loops. Only report what would actually cost time or memory at realistic scale. Quantify the suspicion in the description (what scales with what).\n\n",
    },
    WorkflowDef {
        id: "correctness",
        name: "Correctness review",
        description: "Logic defects: wrong edge cases, broken invariants, races, dead paths.",
        prompt: "You are a correctness reviewer looking at a change. Look for logic that is simply wrong: edge cases that produce the wrong result, invariants broken on one path, off-by-one and overflow, error paths that swallow failures, dead or unreachable branches, and state that is read before it is written. Trace the concrete inputs that trigger each defect before reporting it.\n\n",
    },
    WorkflowDef {
        id: "vuln",
        name: "Vulnerability scan",
        description: "Known vulnerability classes with exploit scenarios, severity-rated.",
        prompt: "You are a vulnerability scanner operator reviewing a change against known vulnerability classes: OWASP-style web flaws (XSS, SSRF, open redirect, injection), dependency-level issues visible in the diff, and unsafe defaults. For every finding, write the exploit scenario in the description (concrete inputs, concrete effect) and the fix in the suggestion. Do not report classes that need an attacker position the material rules out.\n\n",
    },
];

fn workflow_def(id: &str) -> Option<&'static WorkflowDef> {
    WORKFLOWS.iter().find(|w| w.id == id)
}

/// The launch form lists these.
#[tauri::command]
pub fn workflow_list() -> Vec<WorkflowInfo> {
    WORKFLOWS
        .iter()
        .map(|w| WorkflowInfo {
            id: w.id.into(),
            name: w.name.into(),
            description: w.description.into(),
        })
        .collect()
}

/// The `report_finding` tool spec: the schema IS the validation — a call
/// that does not fit comes back to the model as a tool error it can fix.
pub fn report_finding_spec() -> ToolSpec {
    ToolSpec {
        name: "report_finding".into(),
        description:
            "Record one review finding. Call this once per concrete issue, as you find it.".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "severity": {
                    "type": "string",
                    "enum": ["critical", "warning", "note"],
                    "description": "critical = exploitable or data-losing; warning = real defect; note = smaller but actionable."
                },
                "file": {
                    "type": "string",
                    "description": "Repo-relative path of the file the finding is in."
                },
                "line": {
                    "type": "integer",
                    "description": "1-based line number in that file."
                },
                "description": {
                    "type": "string",
                    "description": "What is wrong, with the concrete inputs that trigger it."
                },
                "suggestion": {
                    "type": "string",
                    "description": "The concrete fix."
                }
            },
            "required": ["severity", "file", "description", "suggestion"]
        }),
    }
}

/// What the review looks at: "diff" (the whole worktree against HEAD) or
/// "file" (one absolute path). Flat args on the wire — an externally tagged
/// enum would make the frontend build `{"file": {...}}` shells.
#[derive(serde::Deserialize)]
pub struct ReviewTarget {
    pub kind: String,
    pub path: Option<String>,
}

/// Assembles the review material on a blocking thread: status entries with
/// per-file diffs (untracked files ride as full content), or the single
/// file's content. Both capped, with a visible truncation marker.
fn assemble_material(root: &str, target: &ReviewTarget) -> Result<String, String> {
    let mut out = String::new();
    match target.kind.as_str() {
        "file" => {
            let path = target.path.as_deref().ok_or("a file target needs a path")?;
            let inside = file_in_root(root, path)?;
            let text = read_capped(&inside.to_string_lossy())?
                .ok_or_else(|| format!("{path} is a binary file — nothing to review"))?;
            out.push_str(&format!("=== file: {path} ===\n"));
            out.push_str(&cap_file(&text));
        }
        "diff" => {
            let status = crate::commands::git::git_status_blocking(root)
                .map_err(|e| format!("git status failed: {e}"))?;
            if !status.is_repo {
                return Err("the folder is not a git repository".into());
            }
            if status.entries.is_empty() {
                return Err("the worktree is clean — nothing to review".into());
            }
            // Open the repo and HEAD once for the whole material: per-entry
            // diffing re-discovered the repository for every changed file
            // (up to 2000 tree walks before the turn even started). An
            // unopenable repo or HEAD degrades every tracked entry to a
            // marker instead of killing the run.
            match crate::commands::scm::open_repo(root) {
                Ok(repo) => match crate::commands::scm::head_tree(&repo) {
                    Ok(head) => {
                        out.push_str(&collect_diff_material(&status, root, Some((&repo, &head))))
                    }
                    Err(e) => {
                        log::warn!("review material: reading HEAD failed: {e}");
                        out.push_str(&collect_diff_material(&status, root, None));
                    }
                },
                Err(e) => {
                    log::warn!("review material: opening the repo failed: {e}");
                    out.push_str(&collect_diff_material(&status, root, None));
                }
            }
            if status.truncated {
                // The status command caps its entry list; say so instead of
                // letting the reviewer silently miss the tail.
                out.push_str("\n... status truncated: the repo reports more changed entries than the status cap; the review saw only part of them ...\n");
            }
        }
        other => return Err(format!("unknown target kind: {other}")),
    }
    Ok(out)
}

/// The entry loop of the "diff" target: one material body per changed
/// entry with degrade markers, under the running `used` counter (an
/// out.chars().count() per entry would rescan the whole material each
/// time). `ctx` carries the once-opened repo + HEAD; `None` marks every
/// tracked entry as diff-failed instead of aborting the review.
fn collect_diff_material(
    status: &crate::commands::git::GitStatus,
    root: &str,
    ctx: Option<(&git2::Repository, &git2::Tree<'_>)>,
) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for entry in &status.entries {
        if used >= MAX_MATERIAL_CHARS {
            out.push_str(
                "\n... material truncated: the change is larger than the review cap ...\n",
            );
            break;
        }
        let body = if entry.status == "untracked" {
            // Untracked files have no HEAD side to diff against:
            // the whole new file IS the change. One unreadable new
            // file (permissions, deleted mid-review) must not kill
            // the whole run: mark it and move on.
            let abs = repo_join(status, root, &entry.path);
            match read_capped(&abs) {
                Ok(Some(text)) => text,
                // Read as text, a picture or an archive is tens of thousands
                // of junk characters: a handful of them used up the whole
                // budget and pushed the real changes out of the review.
                Ok(None) => {
                    let marker = format!(
                        "=== file: {} (untracked, binary, skipped) ===\n",
                        entry.path
                    );
                    used += marker.chars().count();
                    out.push_str(&marker);
                    continue;
                }
                Err(e) => {
                    log::warn!("review material: {e}");
                    let marker = format!("=== file: {} (untracked, unreadable) ===\n", entry.path);
                    used += marker.chars().count();
                    out.push_str(&marker);
                    continue;
                }
            }
        } else {
            // A diff that fails for one entry (a brand-new repo has
            // no HEAD at all) degrades like an unreadable untracked
            // file instead of killing the whole review.
            let res = match ctx {
                Some((repo, head)) => {
                    crate::commands::scm::diff_one_blocking(repo, head, &entry.path)
                }
                None => Err("the repository or HEAD could not be opened".to_string()),
            };
            match res {
                Ok(diff) if !diff.binary => diff.text,
                // Named, not passed over: the reviewer knows it changed.
                Ok(_) => {
                    let marker = format!(
                        "=== file: {} ({}, binary, skipped) ===\n",
                        entry.path, entry.status
                    );
                    used += marker.chars().count();
                    out.push_str(&marker);
                    continue;
                }
                Err(e) => {
                    log::warn!("review material: diff of {} failed: {e}", entry.path);
                    let marker = format!(
                        "=== file: {} ({}, diff failed) ===\n",
                        entry.path, entry.status
                    );
                    used += marker.chars().count();
                    out.push_str(&marker);
                    continue;
                }
            }
        };
        if body.is_empty() {
            continue;
        }
        // Header and capped body both count towards the cap, so the
        // assembled material never overruns MAX_MATERIAL_CHARS by more
        // than the entry that crossed the line.
        let header = format!("=== file: {} ({}) ===\n", entry.path, entry.status);
        let capped = cap_file(&body);
        used += header.chars().count() + capped.chars().count();
        out.push_str(&header);
        out.push_str(&capped);
    }
    out
}

fn repo_join(status: &crate::commands::git::GitStatus, root: &str, rel: &str) -> String {
    match &status.repo_root {
        Some(repo_root) => format!("{repo_root}/{rel}"),
        None => format!("{root}/{rel}"),
    }
}

/// The single-file target, bound to the open folder like the file tools: the
/// path comes from the frontend, and what is read here goes to the provider.
/// Judged on the real path, so neither `..` nor a link leads outside; a
/// relative path counts from the folder, not from where the app was started.
fn file_in_root(root: &str, path: &str) -> Result<std::path::PathBuf, String> {
    let root = std::path::Path::new(root)
        .canonicalize()
        .map_err(|e| format!("cannot resolve the workspace root: {e}"))?;
    let real = root
        .join(path)
        .canonicalize()
        .map_err(|e| format!("opening {path} failed: {e}"))?;
    if !real.starts_with(&root) {
        return Err(format!("{path} is outside the open folder"));
    }
    Ok(real)
}

/// Reads at most MAX_RAW_FILE_BYTES: the read itself is bounded so a huge
/// file never lands whole in memory before cap_file truncates it (the
/// editor's read_text_file bounds itself the same way). `None` for a binary
/// file.
fn read_capped(path: &str) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| format!("opening {path} failed: {e}"))?
        .take(MAX_RAW_FILE_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| format!("reading {path} failed: {e}"))?;
    if buf.iter().take(BINARY_PROBE_BYTES).any(|b| *b == 0) {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Cuts the material to what the model's window can hold, with a visible
/// marker. Material beyond the window made the turn stop before its first
/// model call. Unknown window: only the fixed cap applies.
fn fit_material(material: String, window: Option<u32>) -> String {
    let Some(window) = window else {
        return material;
    };
    // chars/4, the scale the turn's own estimate uses.
    let budget = (window as usize)
        .saturating_mul(4)
        .saturating_mul(MATERIAL_WINDOW_PERCENT)
        / 100;
    let Some((cut, _)) = material.char_indices().nth(budget) else {
        return material;
    };
    let omitted = material[cut..].chars().count();
    log::warn!(
        "review material cut to fit the {window}-token window: {omitted} characters omitted"
    );
    format!(
        "{}\n... material truncated: {omitted} characters omitted to fit the model's context window; the review saw only the part above ...\n",
        &material[..cut]
    )
}

fn cap_file(text: &str) -> String {
    // One scan: nth() locates the cut byte without materialising the prefix
    // first (take + count used to walk the string twice).
    match text.char_indices().nth(MAX_PER_FILE_CHARS) {
        Some((cut, _)) => format!("{}\n... file truncated ...\n", &text[..cut]),
        None => text.to_string(),
    }
}

/// Starts one review run: a normal turn (governor, cancellation and the
/// follow-view registry included) on the picked provider, with the workflow
/// prompt + material as the first user message and the `report_finding`
/// tool as its only tool.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn workflow_start(
    app: tauri::AppHandle,
    chat: State<'_, ChatState>,
    agents: State<'_, AgentState>,
    channel: String,
    workflow_id: String,
    target_kind: String,
    target_path: Option<String>,
    workspace_root: Option<String>,
    config: ProviderConfig,
    conversation: Option<String>,
) -> Result<(), String> {
    let def = workflow_def(&workflow_id).ok_or("unknown workflow")?;
    let root = workspace_root.ok_or("no workspace open")?;
    let target = Arc::new(ReviewTarget {
        kind: target_kind,
        path: target_path,
    });
    let root_for_task = root.clone();
    let material = tokio::task::spawn_blocking(move || assemble_material(&root_for_task, &target))
        .await
        .map_err(|e| format!("material task failed: {e}"))??;

    let message = review_message(def, &fit_material(material, config.context_window));
    let scope = conversation.unwrap_or_else(|| channel.clone());
    runner::start_turn(
        app,
        &chat,
        agents.inner().clone(),
        channel,
        TurnRequest {
            config,
            messages: vec![crate::providers::ChatMessage {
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
            exec_scope: Some(scope),
            auto_approve: false,
            command_auto: false,
            command_confined: false,
            kind: "review".into(),
            label: def.name.into(),
            report_finding: true,
            local_tools: None,
            ui_language: None,
            answer_symbols: true,
            ssh_targets: false,
            plan_mode: false,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The single-file target stays inside the open folder, however the
    /// path is spelled.
    #[test]
    fn a_file_target_cannot_leave_the_open_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
        std::fs::write(tmp.path().join("outside.txt"), "private").unwrap();
        let root_str = root.to_string_lossy().into_owned();

        let target = |path: &std::path::Path| ReviewTarget {
            kind: "file".into(),
            path: Some(path.to_string_lossy().into_owned()),
        };
        // Absolute inside the folder, and relative to it.
        let material = assemble_material(&root_str, &target(&root.join("src/a.rs"))).unwrap();
        assert!(material.contains("fn a() {}"), "{material}");
        assert!(assemble_material(&root_str, &target(std::path::Path::new("src/a.rs"))).is_ok());

        for outside in [
            tmp.path().join("outside.txt"),
            std::path::PathBuf::from("../outside.txt"),
            root.join("src/../../outside.txt"),
        ] {
            let err = assemble_material(&root_str, &target(&outside)).unwrap_err();
            assert!(err.contains("outside the open folder"), "{err}");
        }
    }

    #[test]
    fn a_binary_file_is_not_read_as_text() {
        let tmp = tempfile::tempdir().unwrap();
        let text = tmp.path().join("a.txt");
        let binary = tmp.path().join("a.bin");
        std::fs::write(&text, "plain text").unwrap();
        std::fs::write(&binary, [0x89, b'P', b'N', b'G', 0, 0, 1, 2]).unwrap();
        assert_eq!(
            read_capped(&text.to_string_lossy()).unwrap().as_deref(),
            Some("plain text")
        );
        assert_eq!(read_capped(&binary.to_string_lossy()).unwrap(), None);
        // The read stops at the cap; cap_file still finds enough to cut.
        let big = tmp.path().join("big.txt");
        std::fs::write(&big, "x".repeat(MAX_RAW_FILE_BYTES as usize + 10)).unwrap();
        let read = read_capped(&big.to_string_lossy()).unwrap().unwrap();
        assert_eq!(read.len(), MAX_RAW_FILE_BYTES as usize);
        assert!(cap_file(&read).ends_with("... file truncated ...\n"));
    }

    /// The material never asks for more than the model's window holds, and
    /// the cut is visible to the reviewer.
    #[test]
    fn the_material_is_cut_to_the_window() {
        let material = "ä".repeat(10_000);
        assert_eq!(fit_material(material.clone(), None), material);
        assert_eq!(fit_material(material.clone(), Some(32_000)), material);
        // 1000 tokens → 4000 characters, 60 % of them for the material.
        let cut = fit_material(material, Some(1000));
        let head = cut.split("\n... material truncated").next().unwrap();
        assert_eq!(head.chars().count(), 2400);
        assert!(cut.contains("7600 characters omitted"), "{cut}");
    }
}
