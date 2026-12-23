//! Agent task registry (Phase 3b): one live tree of what the agents are
//! doing, so the status strip and the follow view can show progress without
//! each surface re-deriving it from chat events.
//!
//! The registry is the single source: the turn runner (runner.rs) registers
//! a task per turn and updates it as the turn streams (tool log, approval
//! waits, outcome); workflow runs (Phase 3c/3d) register their own tasks
//! through the same helpers. Every change pushes the WHOLE snapshot as one
//! `agent://tasks` event — the task count is small (capped below), and a
//! full snapshot can never miss an update the way per-task deltas could.
//! Because each event carries everything, a task's step log is capped and
//! pushes are spaced (PUSH_INTERVAL): a long turn would otherwise send its
//! whole growing log twice per tool call.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// Where a task sits in its lifecycle. `WaitingApproval` is the parked state
/// of an approval card; `Stopped` means the user aborted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
// snake_case keeps `WaitingApproval` on the wire as `waiting_approval`, the
// spelling the frontend union and locale keys use.
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    WaitingApproval,
    Done,
    Failed,
    Stopped,
}

/// One tool step inside a task: the detail view's step/tool log.
#[derive(Debug, Clone, Serialize)]
pub struct TaskTool {
    pub name: String,
    /// One-line target (path, pattern or argv) — what the bubble's log shows.
    pub target: String,
    /// `None` while the tool is still running; the outcome once it finished.
    pub ok: Option<bool>,
}

/// How loud a review finding is (Phase 3c). The wire vocabulary is
/// lowercase so the model's `report_finding` arguments and the UI chips
/// share one spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    Warning,
    Note,
}

impl Severity {
    /// Human label for tool acks and log lines.
    pub fn label(self) -> &'static str {
        match self {
            Severity::Critical => "critical",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

/// Cap on the findings one task may accumulate. Every registry update pushes
/// a full snapshot, so an uncapped findings list would inflate every event a
/// chatty turn produces; the audit stage cap mirrors this value.
pub const MAX_TASK_FINDINGS: usize = 200;

/// One structured review finding, reported by a workflow turn through the
/// `report_finding` tool. Lenient on the descriptive fields: a missing line
/// or suggestion degrades to 0/"" instead of failing the call — the model
/// gets the error text back only for a malformed severity/file.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    #[serde(default)]
    pub line: u32,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub suggestion: String,
}

/// One deterministic (or chained-review) stage of an audit run, Phase 3d.
/// The AgentsView Audit tab renders these as per-tool cards; the status
/// vocabulary doubles as the wire spelling.
#[derive(Debug, Clone, Serialize)]
pub struct AuditStage {
    pub id: String,
    pub label: String,
    /// running | ok | warn | fail | skipped | timeout
    pub status: &'static str,
    /// One-line outcome: exit code, skip reason, timeout.
    pub detail: String,
    pub findings: Vec<Finding>,
    /// Capped raw tail for the card's disclosure pane.
    pub tail: String,
}

/// One agent task: a chat turn today, a workflow run from Phase 3c on.
#[derive(Debug, Clone, Serialize)]
pub struct AgentTask {
    pub id: String,
    /// Parent task id (a workflow step under its run); None at top level.
    pub parent: Option<String>,
    /// The conversation this task belongs to, when it came from one.
    pub conversation: Option<String>,
    /// Task family: "chat" today; review/audit runs register their own kind.
    pub kind: String,
    /// Human label — the model id for chat turns.
    pub label: String,
    pub status: TaskStatus,
    /// Live one-liner: the current tool target, or the approval target.
    pub detail: String,
    /// Stream channel whose join handle can abort this task, when it can.
    pub cancel_channel: Option<String>,
    /// Start time in ms since the epoch; the view computes elapsed.
    pub started_ms: u64,
    /// Tool calls in order, each closing when its result lands.
    pub tools: Vec<TaskTool>,
    /// Review findings reported during a workflow turn (Phase 3c).
    pub findings: Vec<Finding>,
    /// Audit pipeline stages (Phase 3d); empty for chat and plain reviews.
    pub audit_stages: Vec<AuditStage>,
}

/// Steps one task keeps for the follow view: the newest. A turn of several
/// hundred calls made every snapshot hundreds of KB, twice per call.
pub const MAX_TASK_TOOLS: usize = 200;

impl AgentTask {
    /// Adds a step; beyond the cap the oldest goes.
    pub fn push_tool(&mut self, tool: TaskTool) {
        if self.tools.len() >= MAX_TASK_TOOLS {
            let over = self.tools.len() + 1 - MAX_TASK_TOOLS;
            self.tools.drain(..over);
        }
        self.tools.push(tool);
    }

    /// Closes every step still open as failed: a stopped turn's future is
    /// dropped mid-call and never writes the outcome itself.
    pub fn close_open_tools(&mut self) {
        for tool in self.tools.iter_mut().filter(|t| t.ok.is_none()) {
            tool.ok = Some(false);
        }
    }
}

/// Finished tasks kept around for the follow view; past this cap the oldest
/// finished one is dropped so a long session cannot grow the map unbounded.
const MAX_TASKS: usize = 100;

/// Least time between two snapshot events. Changes inside it are sent as
/// one event at its end, so the newest state always arrives.
const PUSH_INTERVAL: Duration = Duration::from_millis(100);

/// What to do with one request to push.
#[derive(Debug, PartialEq, Eq)]
enum Push {
    Now,
    /// Send once, after this long.
    Later(Duration),
    /// A later send is on its way and will carry this change too.
    Covered,
}

#[derive(Default)]
struct PushGate {
    last: Option<Instant>,
    scheduled: bool,
}

impl PushGate {
    fn admit(&mut self, now: Instant) -> Push {
        if self.scheduled {
            return Push::Covered;
        }
        let since = self.last.map(|last| now.saturating_duration_since(last));
        match since {
            Some(since) if since < PUSH_INTERVAL => {
                self.scheduled = true;
                Push::Later(PUSH_INTERVAL - since)
            }
            _ => {
                self.last = Some(now);
                Push::Now
            }
        }
    }

    /// The later send goes out now.
    fn sent_later(&mut self, now: Instant) {
        self.scheduled = false;
        self.last = Some(now);
    }
}

/// The registry itself: one mutex-guarded map, pushed as snapshots. Clone
/// hands the SAME map to the turn runner and the approval machinery.
#[derive(Clone, Default)]
pub struct AgentState {
    tasks: Arc<Mutex<HashMap<String, AgentTask>>>,
    gate: Arc<Mutex<PushGate>>,
}

impl AgentState {
    /// The whole registry, oldest first — the event and IPC payload.
    pub fn snapshot(&self) -> Vec<AgentTask> {
        let map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<AgentTask> = map.values().cloned().collect();
        out.sort_by(|a, b| a.started_ms.cmp(&b.started_ms).then(a.id.cmp(&b.id)));
        out
    }

    /// Insert a new task and push the snapshot (making room past the cap).
    pub fn register(&self, app: &tauri::AppHandle, task: AgentTask) {
        {
            let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            evict_past_cap(&mut map);
            map.insert(task.id.clone(), task);
        }
        self.push(app);
    }

    /// Apply one mutation to a task and push the snapshot. Unknown ids (a
    /// task already evicted) are ignored: a late update must not resurrect
    /// anything.
    pub fn update(&self, app: &tauri::AppHandle, id: &str, f: impl FnOnce(&mut AgentTask)) {
        {
            let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            match map.get_mut(id) {
                Some(task) => f(task),
                None => return,
            }
        }
        self.push(app);
    }

    /// Mutation without a push: tests mutate through here, pushes would need
    /// an app handle they don't have.
    #[cfg(test)]
    pub(crate) fn update_no_push(&self, id: &str, f: impl FnOnce(&mut AgentTask)) {
        let mut map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = map.get_mut(id) {
            f(task);
        }
    }

    /// Push the current snapshot to every view, at most once per
    /// PUSH_INTERVAL; the snapshot is taken when the event goes out.
    pub fn push(&self, app: &tauri::AppHandle) {
        use tauri::Emitter as _;
        let verdict = self
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(Instant::now());
        match verdict {
            Push::Now => {
                let _ = app.emit("agent://tasks", self.snapshot());
            }
            Push::Later(wait) => {
                let (state, app) = (self.clone(), app.clone());
                // Not tokio::spawn: the stop command pushes from outside
                // the runtime.
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(wait).await;
                    state
                        .gate
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .sent_later(Instant::now());
                    let _ = app.emit("agent://tasks", state.snapshot());
                });
            }
            Push::Covered => {}
        }
    }

    /// Look up one task (the stop command needs its cancel channel).
    pub fn get(&self, id: &str) -> Option<AgentTask> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
}

/// Make room for ONE more task: drop finished tasks oldest-first so the map
/// never exceeds the cap. Called before the insert; live tasks never evict.
fn evict_past_cap(map: &mut HashMap<String, AgentTask>) {
    if map.len() < MAX_TASKS {
        return;
    }
    let mut ids: Vec<(String, u64)> = map
        .iter()
        .filter(|(_, t)| !matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval))
        .map(|(id, t)| (id.clone(), t.started_ms))
        .collect();
    ids.sort_by_key(|(_, ms)| *ms);
    for (id, _) in ids.iter().take(map.len() + 1 - MAX_TASKS) {
        map.remove(id);
    }
}

/// Wall-clock ms since the epoch, saturating to 0 on a clock before 1970.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One-line target for the tool log, mirroring the bubble's `toolTarget`:
/// pattern first (search), then path (file tools), then the joined argv.
pub(crate) fn tool_target(arguments: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return String::new();
    };
    if let Some(s) = v.get("pattern").and_then(|p| p.as_str()) {
        return s.to_string();
    }
    if let Some(s) = v.get("path").and_then(|p| p.as_str()) {
        return s.to_string();
    }
    if let Some(arr) = v.get("argv").and_then(|a| a.as_array()) {
        return arr
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" ");
    }
    String::new()
}

/// Late attach: the frontend asks for the current tree when it (re)mounts.
#[tauri::command]
pub fn agent_tasks_snapshot(state: tauri::State<'_, AgentState>) -> Vec<AgentTask> {
    state.snapshot()
}

/// Abort one cancellable task from the follow view: the same path as the
/// chat strip's Stop (runner::cancel_turn), so stop semantics cannot drift
/// between the two entry points.
#[tauri::command]
pub fn agent_stop_task(
    app: tauri::AppHandle,
    agents: tauri::State<'_, AgentState>,
    chat: tauri::State<'_, crate::commands::runner::ChatState>,
    id: String,
) -> Result<(), String> {
    let task = agents.get(&id).ok_or("unknown task")?;
    let channel = task.cancel_channel.ok_or("task is not cancellable")?;
    let had_handle = crate::commands::runner::cancel_turn(&app, &chat, agents.inner(), &channel)?;
    // Audit runs (Phase 3d) have no inflight join handle — the engine
    // cooperatively polls its own task status — so a stop with no handle
    // still has to park the task as Stopped for the engine to see.
    if !had_handle {
        agents.update(&app, &channel, |t| {
            if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                t.status = TaskStatus::Stopped;
                t.detail = "stopped by the user".to_string();
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, ms: u64, status: TaskStatus) -> AgentTask {
        AgentTask {
            id: id.into(),
            parent: None,
            conversation: None,
            kind: "chat".into(),
            label: "m".into(),
            status,
            detail: String::new(),
            cancel_channel: None,
            started_ms: ms,
            tools: Vec::new(),
            findings: Vec::new(),
            audit_stages: Vec::new(),
        }
    }

    /// Snapshots come back oldest-first; update mutates in place and unknown
    /// ids are ignored rather than resurrected.
    #[test]
    fn update_mutates_and_snapshots_sort_by_start() {
        let state = AgentState::default();
        state
            .tasks
            .lock()
            .unwrap()
            .insert("b".into(), task("b", 20, TaskStatus::Running));
        state
            .tasks
            .lock()
            .unwrap()
            .insert("a".into(), task("a", 10, TaskStatus::Running));
        state.update_no_push("a", |t| {
            t.status = TaskStatus::Done;
            t.detail = "answered".into();
        });
        let snap = state.snapshot();
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].id, "a");
        assert_eq!(snap[0].status, TaskStatus::Done);
        state.update_no_push("missing", |_| unreachable!());
        assert_eq!(state.snapshot().len(), 2);
    }

    /// Past the cap the oldest FINISHED task goes; live ones stay. Mirrors
    /// register's order: evict first, then insert.
    #[test]
    fn eviction_prefers_finished_tasks() {
        let mut map = HashMap::new();
        for i in 0..MAX_TASKS {
            let status = if i % 2 == 0 {
                TaskStatus::Done
            } else {
                TaskStatus::Running
            };
            map.insert(format!("t{i}"), task(&format!("t{i}"), i as u64, status));
        }
        evict_past_cap(&mut map);
        map.insert("new".into(), task("new", 999, TaskStatus::Running));
        assert!(map.contains_key("new"));
        assert!(!map.contains_key("t0"));
        assert!(map.contains_key("t1"));
        assert_eq!(map.len(), MAX_TASKS);
    }

    /// The step log keeps the newest steps, and a stop closes the open ones.
    #[test]
    fn the_step_log_is_capped_and_closed_on_stop() {
        let mut t = task("a", 1, TaskStatus::Running);
        for i in 0..MAX_TASK_TOOLS + 5 {
            t.push_tool(TaskTool {
                name: "read_file".into(),
                target: format!("f{i}"),
                ok: Some(true),
            });
        }
        assert_eq!(t.tools.len(), MAX_TASK_TOOLS);
        assert_eq!(t.tools[0].target, "f5");
        t.push_tool(TaskTool {
            name: "run_command".into(),
            target: "build".into(),
            ok: None,
        });
        t.close_open_tools();
        assert_eq!(t.tools.len(), MAX_TASK_TOOLS);
        assert_eq!(t.tools.last().unwrap().ok, Some(false));
        assert_eq!(t.tools[0].ok, Some(true));
    }

    /// A burst of changes is one event now and one at the end of the
    /// interval, never one per change.
    #[test]
    fn pushes_inside_the_interval_are_sent_as_one() {
        let mut gate = PushGate::default();
        let start = Instant::now();
        assert_eq!(gate.admit(start), Push::Now);
        let soon = start + Duration::from_millis(30);
        assert_eq!(
            gate.admit(soon),
            Push::Later(PUSH_INTERVAL - Duration::from_millis(30))
        );
        assert_eq!(gate.admit(soon), Push::Covered);
        let fired = start + PUSH_INTERVAL;
        gate.sent_later(fired);
        // Right after the later send the next change waits again.
        assert_eq!(gate.admit(fired), Push::Later(PUSH_INTERVAL));
        gate.sent_later(fired + PUSH_INTERVAL);
        assert_eq!(gate.admit(fired + PUSH_INTERVAL * 3), Push::Now);
    }

    /// The tool-log target mirrors the bubble: pattern beats path, argv last.
    #[test]
    fn tool_target_picks_the_informative_field() {
        assert_eq!(tool_target(r#"{"pattern":"let x","path":"src"}"#), "let x");
        assert_eq!(tool_target(r#"{"path":"src/a.rs"}"#), "src/a.rs");
        assert_eq!(tool_target(r#"{"argv":["cargo","test"]}"#), "cargo test");
        assert_eq!(tool_target("not json"), "");
    }
}
