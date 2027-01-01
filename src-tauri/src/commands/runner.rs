//! The chat turn runner (Phase 3b, stage 2 — extracted from chat.rs).
//!
//! One place owns a whole turn: slot booking, key read, rules/skills
//! assembly, the tool loop, approval parking, registry updates and every
//! exit path (Done, Failed, stop, abort cleanup). The chat IPC command in
//! chat.rs is a thin front door; Phase 3c workflows and the follow view's
//! stop reuse `start_turn` unchanged, so governor, approval parking and
//! cancellation cannot drift between callers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::Emitter;
use tokio::sync::oneshot;

use crate::commands::agents::{self, AgentState, AgentTask, TaskStatus, TaskTool};
use crate::commands::confine;
use crate::commands::exec;
use crate::commands::file_tools;
use crate::commands::keys;
use crate::commands::mcp;
use crate::commands::preview;
use crate::commands::rules::{self, ChatRulesRequest};
use crate::commands::search;
use crate::commands::skills;
use crate::commands::ssh_targets;
use crate::commands::web;
use crate::commands::workflows;
use crate::commands::{changes, command_guard, file_backups, journal, write_access};
use crate::providers::{self, ActionClass, ChatEvent, ChatMessage, ProviderConfig, ToolSpec};
use serde_json::json;

/// Tool-loop bound per segment: a segment that keeps requesting tools after
/// this many rounds pauses and continues by itself (see
/// AUTO_CONTINUE_PAUSE_SECS), so a big task finishes without a manual
/// "continue". The ceiling only paces the loop; full stops belong to errors,
/// tool-less turns and Stop clicks. The governor still caps concurrency.
pub const MAX_TOOL_ROUNDS: u32 = 96;

/// Pause (seconds) between a reached round limit and the automatic
/// continuation segment: long enough to see the notice and click Stop,
/// short enough that long tasks flow without user input. The sleep is an
/// await, so a Stop click (task abort) cancels it mid-pause.
const AUTO_CONTINUE_PAUSE_SECS: u64 = 3;
/// Mid-turn context pause threshold, per mille of the window (850 = 0.85):
/// deliberately ABOVE the frontend compaction trigger (~0.7,
/// COMPACT_TRIGGER_RATIO in the chat store), so a trigger-fired compaction
/// turn — carrying history UNDER 0.7 — is never paused. A pause-FIRED
/// compaction is different: it carries the history that just hit 0.85, so
/// its first summary attempt is EXPECTED to pause here; the frontend retries
/// it once with only the replaceable (older-than-keep-budget) portion, which
/// sits back under this threshold. The old 0.8/0.8 collision livelocked
/// compaction: the pause killed the very turn that was supposed to free
/// space.
const CONTEXT_PAUSE_PER_MILLE: u64 = 850;
/// How often one turn may be held instead of ending while its tool results
/// are still failing: the model tries to wrap up with a summary after a
/// crashed build (user report 2026-12-10 — the phase stopped mid-work with
/// failing commands), so a failing tail gets a retry nudge instead of a
/// silent stop. Bounded: beyond that the model's word stands.
const MAX_END_NUDGES: u32 = 2;
/// How often one turn may be held when the model tries to end with ZERO tool
/// rounds while tools ARE available: a fabricated turn (user report
/// 2026-12-13 — "Let me inspect… Found it…" with no tool call at all) gets
/// one nudge to do the real thing or state plainly that it used no tools.
/// Bounded at 1: a genuine Q&A turn must not pay for a retry loop.
const MAX_ZERO_ROUND_NUDGES: u32 = 1;
/// Words with which an answer reports work done or under way. Only such an
/// answer without a single tool call is held by the fabrication guard: a
/// plain reply ("thanks", a question answered from knowledge) ends as it is,
/// without a second round and without a "no tools" statement.
const WORK_CLAIMS: &[&str] = &[
    "let me ",
    "i'll check",
    "i will check",
    "i checked",
    "i've checked",
    "i have checked",
    "i found",
    "found it",
    "i fixed",
    "i've fixed",
    "i changed",
    "i've changed",
    "i ran ",
    "i started",
    "i created",
    "i updated",
    "i installed",
    "i deleted",
    "i tested",
    "i verified",
    "i looked",
    "i've verified",
    "i have verified",
    "is fixed",
    "has been fixed",
    "now running",
    "ich prüfe",
    "ich schaue",
    "ich sehe nach",
    "ich teste",
    "ich starte",
];

/// German reports of finished work are participles ("geprüft", "erstellt"),
/// and the same words fill ordinary explanations ("die Datei wird beim Start
/// erstellt"). They only count in a sentence the model says about itself.
const FIRST_PERSON_DE: &[&str] = &["ich habe", "habe ich", "ich hab ", "hab ich"];
const DONE_WORDS_DE: &[&str] = &[
    "gefunden",
    "geprüft",
    "geändert",
    "behoben",
    "gestartet",
    "erstellt",
    "angelegt",
    "aktualisiert",
    "installiert",
    "gelöscht",
    "getestet",
    "ausgeführt",
    "nachgesehen",
    "überprüft",
];

/// Whether `text` holds `phrase` at the start of a word: "i ran " must not
/// match inside "wifi ran ".
fn has_phrase(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(at, _)| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
    })
}

/// Whether an answer reports work (see WORK_CLAIMS).
fn claims_work(answer: &str) -> bool {
    // "Let me know if …" closes a plain reply; it announces no work.
    let text = answer.to_lowercase().replace("let me know", "");
    WORK_CLAIMS.iter().any(|claim| has_phrase(&text, claim))
        || text.split(['.', '!', '?', '\n']).any(|sentence| {
            FIRST_PERSON_DE.iter().any(|me| has_phrase(sentence, me))
                && DONE_WORDS_DE.iter().any(|done| sentence.contains(done))
        })
}

/// A failed result that is a decision, not a defect: the user denied the
/// card, or the guard refused the command. There is nothing for the model
/// to fix and retry, so it must not be pushed to.
fn is_refusal(error: &str) -> bool {
    [
        "the user denied this",
        "Norn Studio blocked this command",
        "Norn Studio did not run this command",
    ]
    .iter()
    .any(|start| error.starts_with(start))
}

/// What a tool result looked like, for telling "the same again" from
/// progress: length and hash of the WHOLE text. The shortened display line
/// hid every change behind its cut (a growing log read as "no progress").
fn result_print(text: &str) -> (usize, u64) {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    (text.len(), hasher.finish())
}

/// Identical consecutive tool rounds that mean "stuck": a degraded model
/// repeats the same action instead of progressing (user report 2026-12-11 —
/// an endless loop of the same command). Counts repeats after the first
/// round; MAX_STUCK_REPEATS identical rounds in a row trigger the analysis.
const MAX_STUCK_REPEATS: u32 = 3;
/// Consecutive all-fail rounds that also mean stuck, even when the model
/// varies the command each time. Counted per round, not per call: one round
/// with a burst of instant rejections is a single round, not dozens of
/// "actions" (user report 2026-12-11 — a 34-call argv-rejection burst in
/// 21 ms tripped a per-call trigger and failed the turn as "stuck").
const MAX_STUCK_FAILS: u32 = 4;
/// Self-analysis rounds a stuck turn may spend before it asks the user for
/// a decision, so no turn loops forever.
const MAX_ANALYSES: u32 = 2;
/// The stuck turn's self-analysis instruction (user ask 2026-12-11): stop,
/// analyze why the repetition happens, and act on a different step.
const STUCK_ANALYSIS_NOTE: &str = "(system note: you have repeated the same action without progress — you are stuck. Stop and analyze before acting: (1) restate the actual task goal, (2) list what you tried and why each attempt failed, (3) name the root cause of the repetition, (4) pick a different next step and take it. Do not repeat an action that already failed.)";
/// The self-analysis instruction when the failing round was dominated by
/// pre-execution rejections: the fix is a different *form* of call (write
/// the code to a file), not a different strategy.
const MALFORMED_ANALYSIS_NOTE: &str = "(system note: your recent tool calls were rejected before execution — the arguments were malformed, e.g. raw newlines or invisible characters inside an argv entry. Do not embed multi-line code in argv: write the code to a file with write_file first, then run that file (e.g. `bash script.sh` or `python3 script.py`).)";
/// The heading-icon style (user report 2026-12-13): older answers carried a
/// topic emoji in front of every section heading and read as icons; plain
/// headings fall back to the studio's pilcrow mark, which reads as a broken
/// glyph beside them. The note asks the model for its own icon per heading —
/// the chat keeps whatever starts a heading (HEADING_OWN_ICON in markdown.ts).
const ANSWER_HEADING_NOTE: &str = "Answer style: every section heading in your answers starts with a single emoji that fits its topic (for example 🔍 for findings, 🛠 for fixes, ✅ for checks, 📦 for packages) — the emoji in front of a heading is the icon the chat shows for it, so one per heading is enough and the heading text itself stays clean.";
/// The same place with the user's setting off: no symbols at all. Plain
/// headings get the studio's own mark in the chat.
const ANSWER_PLAIN_NOTE: &str = "Answer style: write without emojis, pictographs or decorative symbols — not in front of headings, not in the text, not in lists.";
/// The decision-card option that ends a stuck turn.
const STUCK_STOP_LABEL: &str = "Stop the task";

/// Messages typed while a turn runs join the RUNNING turn (user ask
/// 2026-12-10): the frontend queues them and calls `chat_inject`; the loop
/// drains the queue at every round boundary and pushes the texts into the
/// model history as user messages. Keyed by the turn's channel and cleared
/// when the turn ends — an entry that never drains still flushes as its own
/// turn afterwards, so nothing is lost either way.
type InjectQueue = std::collections::VecDeque<String>;

static INJECTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, InjectQueue>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// A poisoned lock still holds usable data; losing queued user messages over
/// it is not worth panicking here.
fn injects_lock() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, InjectQueue>>
{
    match INJECTS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Queues one mid-turn message for the turn on `channel`.
pub fn midturn_inject(channel: &str, text: String) {
    injects_lock()
        .entry(channel.to_string())
        .or_default()
        .push_back(text);
}

/// Drains everything queued for `channel` at one round boundary.
pub fn midturn_take(channel: &str) -> Vec<String> {
    match injects_lock().get_mut(channel) {
        Some(queue) => queue.drain(..).collect(),
        None => Vec::new(),
    }
}

/// Flat token estimate per IMAGE attachment (Phase 3b): the server counts
/// real image tokens from the pixel dimensions, which are not available here
/// without decoding the payload. Typical screenshots land around 1–2.5k
/// tokens on Qwen-VL-class vision stacks (the llama.cpp mmproj resizes large
/// images), so 2048 sits above the common case — the safe direction for the
/// pause guard. After the first turn the frontend's calibrated estimate
/// (input_tokens anchor) carries the server's real count.
const IMAGE_TOKEN_ESTIMATE: u64 = 2_048;

/// System-section cap, in percent of the resolved context window (Phase 3a):
/// the section rides EVERY turn and every tool round, and with several
/// sources active it can alone eat the window (rules.rs caps each source at
/// 128 KiB — still ~32k tokens each, and a handful exceeds most local
/// windows). A quarter leaves room for history, summaries and generation.
const SYSTEM_SECTION_MAX_RATIO: u32 = 25;

/// Rough token count of what the next model call will carry: chars/4 over
/// the history and the system section — the same roughness as the frontend's
/// compaction estimator, so both triggers fire on the same scale.
/// Attachments ride the wire too (Phase 3b): images get a flat estimate,
/// file payloads count their base64 length (≈1.33× the decoded text — the
/// safe direction). Ignoring them let image-heavy and PDF-heavy turns pass
/// the pause guard while the server counted real tokens it never saw.
fn estimate_history_tokens(history: &[ChatMessage], system: Option<&str>) -> u64 {
    let mut chars: u64 = system.map_or(0, |s| s.chars().count() as u64);
    let mut image_tokens: u64 = 0;
    for m in history {
        chars += m.content.chars().count() as u64;
        if let Some(calls) = &m.tool_calls {
            for c in calls {
                chars += c.name.chars().count() as u64 + c.arguments.chars().count() as u64;
            }
        }
        if let Some(atts) = &m.attachments {
            for a in atts {
                // A payload-less attachment is a placeholder chip: never on
                // the wire, never counted.
                let Some(data) = a.data.as_deref() else {
                    continue;
                };
                if a.kind == "image" {
                    image_tokens = image_tokens.saturating_add(IMAGE_TOKEN_ESTIMATE);
                } else if a.mime == "application/pdf" {
                    // Read natively by some providers: counted by size.
                    chars += data.chars().count() as u64;
                } else {
                    // What the model reads: the rendered text, not the
                    // base64 of a spreadsheet or archive.
                    chars += providers::attachment_text::attachment_text(a)
                        .chars()
                        .count() as u64;
                }
            }
        }
    }
    chars / 4 + image_tokens
}

/// The estimate to enforce and stream once the provider has reported real
/// usage: its input-token count, plus the chars/4 growth (tool results,
/// assistant messages) since the anchored round. `anchor` is
/// (real input tokens, the raw estimate of the round that reported them).
/// The raw chars/4 guess alone inflates dense content ~1.8x (the strip read
/// as "content reset" when the turn-end calibration dropped it — user report
/// 2026-12-13) and under-estimates sparse content (a late pause); the real
/// count corrects both directions, and the growth term stays chars/4 —
/// over-estimating growth is the safe direction for the pause guard.
/// Without an anchor (before the first usage report) the raw estimate stands.
fn anchored_estimate(estimate: u64, anchor: Option<(u64, u64)>) -> u64 {
    match anchor {
        Some((real, est_at)) => real.saturating_add(estimate.saturating_sub(est_at)),
        None => estimate,
    }
}

/// The estimate the mid-turn pause guard enforces: the anchored value,
/// floored by the raw chars/4 estimate of the FULL payload. When the server
/// truncates or under-counts the prompt, its reported input_tokens drops
/// with the truncated payload and the anchored value alone would dip under
/// the pause ratio while the payload still sent stays over budget (user
/// report 2026-12-16).
fn enforced_estimate(estimate: u64, anchor: Option<(u64, u64)>) -> u64 {
    anchored_estimate(estimate, anchor).max(estimate)
}

/// The truncation marker rides WITH the head, so head + marker must fit the
/// cap — the marker is charged against the same budget. The reserve covers
/// the marker template plus the digit counts of the omitted/window numbers
/// (~140 chars in the worst case) with margin.
const SYSTEM_MARKER_RESERVE: usize = 200;

/// Caps the assembled system section at SYSTEM_SECTION_MAX_RATIO percent of
/// the resolved context window (Phase 3a). The parts are ordered by priority
/// (rules first, transient notes last), so cutting the joined section drops
/// the lowest-priority material first. Truncation is VISIBLE: the model gets
/// an explicit marker with the omitted character count, so a section is
/// never silently shortened under a turn. Unknown window → untouched (the
/// frontend's FALLBACK posture covers the guard; a guess here could only
/// misjudge). Cuts at a char boundary, preferring the last line end. A
/// window too small to fit a head under the marker reserve is left
/// untouched for the same reason.
fn cap_system_section(system: String, window: Option<u32>) -> String {
    let Some(window) = window else {
        return system;
    };
    let max_chars = (u64::from(window) * u64::from(SYSTEM_SECTION_MAX_RATIO) / 100 * 4) as usize;
    let head_budget = max_chars.saturating_sub(SYSTEM_MARKER_RESERVE);
    let total = system.chars().count();
    if head_budget == 0 || total <= max_chars {
        return system;
    }
    let byte_cut = system
        .char_indices()
        .nth(head_budget)
        .map(|(i, _)| i)
        .unwrap_or(system.len());
    let mut head = &system[..byte_cut];
    // Prefer the last line end inside the budget — but only while it keeps
    // most of it: a section whose only newline sits near the start (a short
    // header over one long line) would otherwise gut the head to almost
    // nothing, dropping high-priority material that DID fit and making the
    // marker's "lower-priority dropped first" account false. A mid-line cut
    // beats that; the line preference is cosmetic.
    if let Some(nl) = head.rfind('\n')
        && byte_cut - nl <= byte_cut / 10
    {
        head = &system[..nl];
    }
    let omitted = total - head.chars().count();
    log::warn!(
        "system section capped to {SYSTEM_SECTION_MAX_RATIO}% of the {window}-token window: {omitted} characters omitted"
    );
    format!(
        "{head}\n\n[System section truncated: {omitted} characters omitted to fit the {window}-token context window. Lower-priority instructions were dropped first.]"
    )
}

/// Drops whatever is left for `channel` when the turn ends.
pub fn midturn_clear(channel: &str) {
    injects_lock().remove(channel);
    modes_lock().remove(channel);
}

/// The approval modes the user switched to while the turn on a channel
/// runs: (writes without a card, commands without a card).
static LIVE_MODES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (bool, bool)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn modes_lock() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, (bool, bool)>> {
    match LIVE_MODES.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The user switched the modes of the conversation whose turn runs on
/// `channel`: the rest of that turn goes by them, not by what it started
/// with.
pub fn midturn_modes(channel: &str, auto_approve: bool, command_auto: bool) {
    modes_lock().insert(channel.to_string(), (auto_approve, command_auto));
}

/// The modes that hold now: what the turn started with, unless the user
/// switched since.
fn modes_now(channel: &str, started: (bool, bool)) -> (bool, bool) {
    modes_lock().get(channel).copied().unwrap_or(started)
}

/// The program files a conversation made itself and the user has not let
/// start yet, by `command_guard::program_key`: written by a file tool, or
/// named by a command before they were there or while it loaded from
/// outside. Starting one asks in every mode, once.
static NEW_PROGRAMS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, std::collections::HashSet<String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

fn new_programs_lock() -> std::sync::MutexGuard<
    'static,
    std::collections::HashMap<String, std::collections::HashSet<String>>,
> {
    match NEW_PROGRAMS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The conversation's new programs this command names.
fn new_programs_named(scope: &str, argv: &[String], cwd: &std::path::Path) -> Vec<String> {
    new_programs_lock()
        .get(scope)
        .map(|known| command_guard::names_programs(argv, cwd, known))
        .unwrap_or_default()
}

/// A file tool wrote this file: a program among them is new.
fn program_written(scope: &str, path: &std::path::Path) {
    let name = crate::commands::fs::plain_path(path);
    if command_guard::is_program_file(&name) {
        new_programs_lock()
            .entry(scope.to_string())
            .or_default()
            .insert(command_guard::program_key(&name, std::path::Path::new("")));
    }
}

/// The user let this command run: the new programs it names are known from
/// now on, and the ones it is about to make are new.
fn programs_after_command(scope: &str, argv: &[String], cwd: &std::path::Path) {
    let loads = command_guard::loads_from_outside(argv);
    let mut map = new_programs_lock();
    let let_run = map
        .get(scope)
        .map(|known| command_guard::names_programs(argv, cwd, known))
        .unwrap_or_default();
    if let Some(known) = map.get_mut(scope) {
        for key in &let_run {
            known.remove(key);
        }
    }
    // A file that is not there yet is made by the command — unless it is
    // the one just let run, spelled in a way that cannot be looked up.
    let made: Vec<String> = command_guard::programs_named(argv, cwd)
        .into_iter()
        .filter(|(key, there)| loads || (!there && !let_run.contains(key)))
        .map(|(key, _)| key)
        .collect();
    if !made.is_empty() {
        map.entry(scope.to_string()).or_default().extend(made);
    }
}

/// How often a turn may retry after the model server rejected its tool
/// call's JSON arguments (malformed or truncated string). Two attempts
/// cover a slip of escaping; a stubborn model fails the turn instead of
/// burning the whole round budget.
const MAX_PARSE_RETRIES: u32 = 2;

/// True when the provider failed because the MODEL's tool-call arguments
/// were not valid JSON (llama.cpp: "Failed to parse tool call arguments
/// as JSON"). That is the model's mistake, not a dead turn — the runner
/// feeds it back as a correction note instead of failing (user report
/// 2026-12-10: a giant write_file blob broke mid-string and killed the
/// turn with a raw 500 blob).
fn is_tool_call_parse_error(e: &str) -> bool {
    e.contains("parse tool call arguments")
}

/// Failure of a turn whose answer the model could not finish; the frontend
/// knows it by this name.
const CUT_OFF: &str = "cut off";

/// Failure of a turn whose tool call broke off at the output limit — the
/// model tried to write too much in one call. Its own name, so the frontend
/// can say so and offer a resume that asks for smaller steps.
const CUT_OFF_CALL: &str = "cut off in a tool call";

/// How a reply that reached the output limit ends the turn, if it does.
/// A broken call ends it on the FIRST time: local servers do not stream a
/// call's arguments, so every retry was minutes of a silent "waiting" line
/// that wrote the same oversized call again (user report 2026-12-19: three
/// attempts of ~10 min each, then the turn failed anyway). Whole calls still
/// run; plain text without calls keeps the plain cut-off.
fn cut_off_failure(cut_off: bool, has_calls: bool, broken_call: bool) -> Option<&'static str> {
    if !cut_off {
        None
    } else if broken_call {
        Some(CUT_OFF_CALL)
    } else if !has_calls {
        Some(CUT_OFF)
    } else {
        None
    }
}

/// The user's answer to a command approval card.
#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalDecision {
    /// Run this one command.
    Allow,
    /// Run this command AND remember the exact argv for this conversation.
    Always,
    /// Do not run it.
    Deny,
}

/// approval id -> (argv, reply channel). The tool loop parks on the
/// receiver; `chat_tool_decision` fills the sender. Dropped senders (turn
/// cancelled) read as "denied" — the loop never hangs on a dead turn.
/// What a parked turn waits for: a command/write decision, or the text
/// answer to an ask_user question. One map keeps the cancel purge and the
/// task-exit cleanup working for both.
pub enum Parked {
    Command {
        /// With a denial: what the user tells the model about it, or empty.
        tx: oneshot::Sender<(ApprovalDecision, String)>,
    },
    Question {
        tx: oneshot::Sender<String>,
    },
}

pub type ApprovalMap = HashMap<String, Parked>;

/// Shared state for in-flight streams, cancellation handles, and the
/// command-approval machinery (Phase 1f).
#[derive(Default)]
pub struct ChatState {
    /// provider id -> in-flight stream count
    pub(in crate::commands) inflight: Arc<Mutex<HashMap<String, u32>>>,
    /// channel -> join handle of the running stream task
    pub(in crate::commands) cancels: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    pub(in crate::commands) approvals: Arc<Mutex<ApprovalMap>>,
    /// channel -> argv keys the user chose "always allow" for. Exact-match
    /// only: a different argv (even one flag apart) asks again.
    pub(in crate::commands) allowed: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// Monotonic source of approval ids.
    pub(in crate::commands) approval_ids: Arc<AtomicU64>,
}

/// Stable identity of an argv for the "always allow" set: the JSON array
/// string, so no argv content can forge another command's identity.
/// What "always" remembers for a command that asks: the wider grant it
/// allows (a computer, a program), else the exact argv.
fn remember_key(argv: &[String]) -> String {
    command_guard::wide_grant(argv).map_or_else(|| argv_key(argv), |grant| grant.key())
}

/// Whether the conversation, or the project for a machine, already allowed
/// one of these.
fn granted(ctx: &ApprovalCtx, scope: &str, cwd: &std::path::Path, keys: &[String]) -> bool {
    ctx.allowed
        .lock()
        .map(|m| {
            m.get(scope)
                .is_some_and(|l| keys.iter().any(|k| l.contains(k)))
        })
        .unwrap_or(false)
        || write_access::machine_granted(&ctx.app, cwd, keys)
}

fn argv_key(argv: &[String]) -> String {
    serde_json::to_string(argv).unwrap_or_else(|_| argv.join("\u{1f}"))
}

/// Releases the in-flight governor slot when dropped.
///
/// Drop — not sequential code — is the only reliable release point: when
/// `chat_cancel` aborts the task, the future is dropped at its current await
/// point and any code after the stream would never run (that leaked a slot
/// per cancel until restart).
/// How often a waiting turn looks for a free slot.
const SLOT_WAIT: std::time::Duration = std::time::Duration::from_millis(400);

/// Takes one of the provider's slots when our share (`cap`) has one free.
fn take_slot(inflight: &Mutex<HashMap<String, u32>>, provider_id: &str, cap: Option<u32>) -> bool {
    let mut map = inflight.lock().unwrap_or_else(|e| e.into_inner());
    let used = map.entry(provider_id.to_string()).or_insert(0);
    if cap.is_some_and(|cap| *used >= cap) {
        return false;
    }
    *used += 1;
    true
}

/// One turn's hold on a provider slot. A turn parked on a card gives the
/// slot back and takes one again when the user has answered: the model
/// server is idle meanwhile, and with one or two slots an unanswered card
/// used to block every other conversation on that provider.
struct SlotLease {
    inflight: Arc<Mutex<HashMap<String, u32>>>,
    provider_id: String,
    cap: Option<u32>,
    held: AtomicBool,
}

impl SlotLease {
    /// Takes a slot if the share has one free; true while one is held.
    fn try_take(&self) -> bool {
        if self.held.load(Ordering::Acquire) {
            return true;
        }
        let taken = take_slot(&self.inflight, &self.provider_id, self.cap);
        if taken {
            self.held.store(true, Ordering::Release);
        }
        taken
    }

    /// Waits for a slot. A Stop while waiting drops the future before a slot
    /// is taken, so there is nothing to give back.
    async fn take(&self) {
        while !self.try_take() {
            tokio::time::sleep(SLOT_WAIT).await;
        }
    }

    fn release(&self) {
        if self.held.swap(false, Ordering::AcqRel) {
            let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(used) = map.get_mut(&self.provider_id) {
                *used = used.saturating_sub(1);
            }
        }
    }
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Slot capacity report for the status strip.
#[derive(serde::Serialize)]
pub struct ChatStatus {
    /// Configured/detected parallel slots, if any.
    pub slots_total: Option<u32>,
    /// Our in-flight streams for this provider right now.
    pub inflight: u32,
    /// Governor cap: 75% of slots (min 1), or None when unlimited.
    pub governor_cap: Option<u32>,
}

/// Governor cap for a capacity: 75%, at least 1 when capacity is known.
pub fn governor_cap(slots_total: Option<u32>) -> Option<u32> {
    slots_total.map(|total| ((total as f64) * 0.75).floor().max(1.0) as u32)
}

/// One-line outcome for a tool-result event (UI log, not the model feed).
pub(crate) fn short_detail(text: &str) -> String {
    const MAX_CHARS: usize = 160;
    let one_line = text.replace('\n', " ");
    if one_line.chars().count() <= MAX_CHARS {
        return one_line;
    }
    let mut capped: String = one_line.chars().take(MAX_CHARS).collect();
    capped.push('…');
    capped
}

/// The shared approval machinery, bundled so the helper stays under the
/// argument-count lint.
struct ApprovalCtx {
    approvals: Arc<Mutex<ApprovalMap>>,
    allowed: Arc<Mutex<HashMap<String, Vec<String>>>>,
    approval_ids: Arc<AtomicU64>,
    /// Per-conversation approval mode: true skips the approval card for
    /// write_file in this conversation. Commands go by command_guard, and
    /// sensitive files ask in every mode.
    auto_approve: bool,
    /// Per-conversation command mode: false (the default, manual) lets the
    /// guard decide — safe reads and granted project work run, the rest ask;
    /// true (auto) runs everything the floor let through without a card.
    command_auto: bool,
    /// Commands of this turn run confined: they read, they write nothing.
    command_confined: bool,
    /// Registry + task so the parked card shows up in the follow view, and
    /// the app handle to push the snapshot with.
    app: tauri::AppHandle,
    agents: AgentState,
    task_id: String,
    journal: journal::Turn,
    /// The turn's model slot, given back while a card is open.
    slot: Arc<SlotLease>,
}

impl ApprovalCtx {
    /// After a card: the next model call needs a slot again.
    async fn retake_slot(&self) {
        if !self.slot.try_take() {
            self.agents.update(&self.app, &self.task_id, |t| {
                t.detail = "waiting for a free model slot".to_string();
            });
            self.slot.take().await;
        }
    }
}

/// One local AI tool endpoint the Tools page knows about (a discovered scan
/// entry or a user registration). The frontend sends the list on every chat
/// turn; the runner uses it for two things: a system-section note so the
/// model stops asking whether ComfyUI & friends are reachable, and the
/// `generate_image` tool surface pointed at the registered ComfyUI base.
#[derive(serde::Deserialize, Clone)]
pub struct LocalToolEndpoint {
    pub name: String,
    /// Scanner fingerprint / declared flavor: `comfyui`, `llamacpp`, …
    pub flavor: String,
    pub base_url: String,
}

/// Everything one turn needs beyond the provider config and messages. Built
/// by the IPC front door (chat.rs) or, later, by a workflow runner.
pub struct TurnRequest {
    pub config: ProviderConfig,
    pub messages: Vec<ChatMessage>,
    pub rules: Option<ChatRulesRequest>,
    pub workspace_root: Option<String>,
    pub skill_names: Option<Vec<String>>,
    pub web_tools: Option<bool>,
    pub exec_tools: Option<bool>,
    /// The conversation id the "always allow" set is keyed by.
    pub exec_scope: Option<String>,
    /// Per-conversation approval mode: true skips the approval card for
    /// run_command and write_file (the chat's "auto-approve" toggle).
    /// Fail-closed: absent means ask.
    pub auto_approve: bool,
    /// Command mode: false (the default, manual) lets the guard decide —
    /// safe reads and granted project work run, the rest ask; true (auto)
    /// runs every command the blocked floor let through without a card.
    pub command_auto: bool,
    /// Confined commands: the cards are those of the manual mode, and the
    /// operating system keeps every command from writing (confine module).
    pub command_confined: bool,
    /// Task family for the follow view: "chat" or "review".
    pub kind: String,
    /// Human label: the model id for chat turns, the workflow name for reviews.
    pub label: String,
    /// Adds the `report_finding` tool and routes its calls into the task's
    /// findings list (Phase 3c review workflows).
    pub report_finding: bool,
    /// Local tool endpoints (Tools page); drives the system note and the
    /// `generate_image` surface. Absent/empty = nothing to say.
    pub local_tools: Option<Vec<LocalToolEndpoint>>,
    /// The interface language the user reads ('en'/'de'): the fallback reply
    /// language for a turn whose user writing does not show another one.
    /// Absent or unknown = the model infers from the user alone.
    pub ui_language: Option<String>,
    /// Answers may carry symbols: an emoji in front of each heading, which
    /// the chat shows as its icon. Off = the model writes without any.
    pub answer_symbols: bool,
    /// Tell the model the host names of the user's ssh config.
    pub ssh_targets: bool,
    /// Plan mode: the turn may look (read, search, web) and ask, nothing
    /// else — no write, no command, no tool of an MCP server. It answers
    /// with a plan the user starts by leaving the mode.
    pub plan_mode: bool,
}

/// Starts one turn: books the governor slot, registers the follow-view task
/// and spawns the cancellable runner (registered in `state.cancels` under
/// `channel`). The front door validates attachments BEFORE calling; nothing
/// else is validated here.
///
/// Caller contract: the task id IS the channel; both share one identity for
/// the registry, the cancel map and the approval-id prefix.
pub fn start_turn(
    app: tauri::AppHandle,
    state: &ChatState,
    agents: AgentState,
    channel: String,
    req: TurnRequest,
) -> Result<(), String> {
    let TurnRequest {
        config,
        messages,
        rules,
        workspace_root,
        skill_names,
        web_tools,
        exec_tools,
        exec_scope,
        auto_approve,
        command_auto,
        command_confined,
        kind,
        label,
        report_finding,
        local_tools,
        ui_language,
        answer_symbols,
        ssh_targets,
        plan_mode,
    } = req;
    // Nothing of the command surface exists in plan mode: not the tools, not
    // the notes that speak of them.
    let exec_tools = if plan_mode { Some(false) } else { exec_tools };
    // Kept for the memory injection further down: both are moved into the
    // task registration below.
    let exec_scope_for_mem = exec_scope.clone();
    let kind_for_mem = kind.clone();
    // The project the memory doc belongs to (user ask 2026-12-18).
    let memory_root = workspace_root.clone().filter(|r| !r.trim().is_empty());
    let inflight = state.inflight.clone();
    let cancels = state.cancels.clone();
    let cancels_for_task = cancels.clone();
    let approvals = state.approvals.clone();
    let allowed = state.allowed.clone();
    let approval_ids = state.approval_ids.clone();

    // Governor: a turn beyond our share waits for a free slot inside its
    // task (see take_slot) — it used to fail with "provider busy", which
    // with one slot broke every second conversation.
    let cap = governor_cap(config.slots_total);

    let provider_id = config.id.clone();
    let emit_channel = format!("chat://{channel}");
    let app_for_task = app.clone();
    let guard_provider = config.id.clone();
    let channel_for_map = channel.clone();
    let approvals_for_exit = approvals.clone();
    // Cloned OUTSIDE the task: the insert below still needs `channel`, and
    // the async-move block would otherwise capture it by move.
    let channel_for_approval = channel.clone();
    // The "always allow" set is keyed by CONVERSATION (exec_scope), not by
    // the per-send stream channel: a channel is a fresh UUID per send, so
    // keying on it would only suppress prompts within one turn. Falls back
    // to the channel when the caller sends no scope.
    let allow_key_for_task = exec_scope.unwrap_or_else(|| channel.clone());
    let instructions = config.instructions.clone();
    // Follow-view task (Phase 3b): one entry per turn, closed by Done,
    // Failed or a stop; the id IS the stream channel.
    agents.register(
        &app,
        AgentTask {
            id: channel.clone(),
            parent: None,
            conversation: Some(allow_key_for_task.clone()),
            kind,
            label,
            status: TaskStatus::Running,
            detail: "starting".to_string(),
            cancel_channel: Some(channel.clone()),
            started_ms: agents::now_ms(),
            tools: Vec::new(),
            findings: Vec::new(),
            audit_stages: Vec::new(),
        },
    );
    // Held across spawn and insert: a task that fails at once on another
    // worker would otherwise remove its entry before it exists and leave the
    // handle in the map for good. It also keeps a Stop click from finding
    // nothing to abort in between.
    let mut cancel_map = cancels.lock().unwrap_or_else(|e| e.into_inner());
    let handle = tokio::spawn(async move {
        // The lease releases the slot on every exit path, including abort:
        // a dropped future runs Drop, not the code after the await (blocker 1).
        let slot = Arc::new(SlotLease {
            inflight: inflight.clone(),
            provider_id: guard_provider,
            cap,
            held: AtomicBool::new(false),
        });
        if !slot.try_take() {
            log::info!("turn waits: every slot of the provider is in use");
            agents.update(&app_for_task, &channel_for_approval, |t| {
                t.detail = "waiting for a free model slot".to_string();
            });
            slot.take().await;
        }
        // The inner async block moves `agents`; the failure hook below still
        // needs a handle after it returns.
        let agents_outcome = agents.clone();
        // Pinned: the failure hook below borrows `message` for the registry
        // detail, and an unannotated error type would infer as `str` through
        // that coercion before ChatEvent::Failed pins it to String.
        let result: Result<(), String> = async {
            // Key read first: a turn about to fail for a
            // missing key must not pay the rules' file I/O (reads plus
            // canonicalisation) before failing. Both steps are inside the
            // cancellable task, so their order is free.
            let api_key = keys::read_secret(&app_for_task, &provider_id).await?;
            // Rules assembly runs INSIDE the task: before
            // the cancellable handle was registered, a Stop click during the
            // file I/O could not abort the turn at all — the stream would run
            // to completion behind a finalized UI. With the assembly here, an
            // abort drops the turn's future promptly: no events, slot released
            // via the guard. Note the blocking read itself is NOT cancellable
            // (spawn_blocking runs to completion); it only ties up a pool
            // thread, never the turn. A failure becomes a `failed` event like
            // any other stream error.
            let rules_text = match rules {
                Some(req) => {
                    let app_for_load = app_for_task.clone();
                    let root = req.project_root;
                    let enabled = req.enabled;
                    let report = tokio::task::spawn_blocking(move || {
                        rules::load_and_assemble(
                            &app_for_load,
                            root.as_deref(),
                            instructions.as_deref(),
                            &enabled,
                        )
                    })
                    .await
                    .map_err(|e| format!("rules load task failed: {e}"))??;
                    (!report.text.is_empty()).then_some(report.text)
                }
                None => None,
            };
            // Skills (Phase 1c): only the documents the user invoked with
            // /name join the system section, assembled inside the cancellable
            // task like the rules. Strictly best-effort: a corrupt registry or
            // a broken source degrades to "no skills" (warn + empty), never a
            // failed turn — skills are an add-on, the conversation must not
            // depend on them. No names, no scan: the common turn costs nothing.
            let skill_names = skill_names.unwrap_or_default();
            let skill_names_shown = skill_names.clone();
            let mut skills_short: Vec<String> = Vec::new();
            let skills_text = if skill_names.is_empty() {
                String::new()
            } else {
                match tokio::task::spawn_blocking({
                    let app_for_skills = app_for_task.clone();
                    move || skills::assemble_for_names(&app_for_skills, &skill_names)
                })
                .await
                {
                    Ok(Ok(assembled)) => {
                        skills_short = assembled.short;
                        assembled.text
                    }
                    // Nothing could be loaded at all: every invoked name is
                    // told, the turn runs without them.
                    Ok(Err(e)) => {
                        log::warn!("skills: skipping skill injection: {e}");
                        skills_short = skill_names_shown.clone();
                        String::new()
                    }
                    Err(e) => {
                        log::warn!("skills: skill assembly task failed: {e}");
                        skills_short = skill_names_shown.clone();
                        String::new()
                    }
                }
            };
            // Memory (Phase 3e): chat turns carry their project's memory doc
            // (a chat outside a project keeps its own). A chat doc from
            // before project memory folds into the project's doc first. The
            // doc only exists once written, so the common turn early-outs on
            // a stat instead of a blocking-pool hop; when it does exist, the
            // load is best-effort like skills — it warns and skips.
            let memory_doc = if kind_for_mem == "chat" {
                if let (Some(id), Some(root)) = (exec_scope_for_mem.clone(), memory_root.clone())
                    && crate::commands::memory::chat_doc_exists(&app_for_task, &id)
                {
                    let app_for_merge = app_for_task.clone();
                    match tokio::task::spawn_blocking(move || {
                        crate::commands::memory::merge_chat_into_project(&app_for_merge, &id, &root)
                    })
                    .await
                    {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => log::warn!("memory: cannot fold the chat doc in: {e}"),
                        Err(e) => log::warn!("memory: merge task failed: {e}"),
                    }
                }
                crate::commands::memory::doc_path(
                    &app_for_task,
                    exec_scope_for_mem.as_deref(),
                    memory_root.as_deref(),
                )
            } else {
                None
            };
            let memory_text = if let Some(path) = memory_doc.clone().filter(|p| p.exists()) {
                let project = memory_root.is_some();
                tokio::task::spawn_blocking(move || {
                    crate::commands::memory::load_for_turn(&path, project)
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            // Rules first, skills after, memory after that, the local-tool
            // note last — one system section for every provider, delivered
            // through each one's normal placement.
            let mut system_parts: Vec<String> = Vec::new();
            if let Some(rules) = rules_text {
                system_parts.push(rules);
            }
            if !skills_text.is_empty() {
                system_parts.push(skills_text);
            }
            if let Some(memory) = memory_text {
                system_parts.push(memory);
            }
            // The model keeps asking whether ComfyUI & friends are reachable
            // (user report 2026-12-10) because nothing ever told it about the
            // Tools page's discoveries. The note names each endpoint and its
            // capability so the question never comes up again.
            if let Some(note) = local_tools_note(local_tools.as_deref()) {
                system_parts.push(note);
            }
            // Scratch convention (user ask 2026-12-10): agent working files
            // used to scatter dotfiles at the project root; the note moves
            // them into `.norn/` (write_file enforces it for `.agent-*`).
            if workspace_root.is_some() {
                system_parts.push(
                    "Workspace scratch convention: every temporary working file \
                     you produce (plans, probes, debug programs, workflow JSON, \
                     notes, intermediate renders) goes into the `.norn/` directory \
                     at the workspace root — create it when missing — never as \
                     dotfiles or stray debug files scattered at the project root. \
                     Real project files (source, docs, assets) stay where the \
                     project puts them."
                        .to_string(),
                );
            }
            // Without this a model guesses the system it works on, and wrong.
            if workspace_root.is_some() || exec_tools.unwrap_or(false) {
                system_parts.push(platform_note(std::env::consts::OS));
            }
            // Without this a model guesses addresses and names key files.
            if ssh_targets
                && exec_tools.unwrap_or(false)
                && let Some(note) =
                    ssh_targets::note(&ssh_targets::configured(), &ssh_targets::key_files())
            {
                system_parts.push(note);
            }
            // Every note here is English; without this, answers drift into it.
            if kind_for_mem == "chat" {
                // The interface language is the fallback (user report 2026-12-12):
                // "the language the user writes in" left to the model's guess
                // produced German draft replies inside an English app.
                let base = "Write in the language the user writes in, in every message of the \
                     turn, also between tool calls. The language of these instructions, \
                     of files and of tool output does not matter for that.";
                match ui_language.as_deref() {
                    Some(lang @ ("de" | "en")) => system_parts.push(format!(
                        "{base} The studio interface the user reads is set to {lang}: treat \
                         that as the language the user writes in unless their own messages \
                         clearly use another, and keep every message of the turn — the draft \
                         reply line included — in it."
                    )),
                    _ => system_parts.push(base.to_string()),
                }
                system_parts.push(
                    if answer_symbols {
                        ANSWER_HEADING_NOTE
                    } else {
                        ANSWER_PLAIN_NOTE
                    }
                    .to_string(),
                );
            }
            // The app takes this line out and offers it as a draft reply
            // (src/lib/suggestion.ts).
            if kind_for_mem == "chat" {
                system_parts.push(
                    "When your last message ends with a question to the user, close it \
                     with one extra line that holds what the USER will answer you, in \
                     the user's words and language, at most ten words. It is the answer \
                     to your question, never the question itself: after \"Does the \
                     layout look right?\" write <norn-reply>Yes, looks right</norn-reply>, \
                     after \"Soll ich den Server neu starten?\" write <norn-reply>Ja, \
                     neu starten</norn-reply>. Read the line as if the user had typed \
                     it: if \"I\" in it would mean you, or it reports what you did or \
                     found, leave the line out. When the question has two or three \
                     distinct answers, write one such line for each, the likeliest \
                     first — after \"Tabs or spaces?\" write <norn-reply>Tabs</norn-reply>\
                     <norn-reply>Spaces</norn-reply>; never more than three, and never \
                     two that say the same. Each must say what it chooses in words: \
                     after a list of variants A, B and C write <norn-reply>A — \
                     classic</norn-reply>, never a bare letter or number. The app shows them as the user's draft, so \
                     do not mention them. Leave it out when your message asks nothing, \
                     and never write it before a tool call."
                        .to_string(),
                );
            }
            // Command-failure literacy (user report 2026-12-11): the model
            // read a Cloudflare 403 on curl's default user agent as "crates.io
            // unreachable" and nearly reported a false blocker. One failed
            // command is data, not a conclusion — the note keeps a 4xx from
            // becoming a wrong diagnosis and hands it a user-agent rotation
            // (user ask: a list to fall through when one gets blocked).
            if exec_tools.unwrap_or(false) {
                system_parts.push(
                    "Command-failure literacy: a failed command is data, not a conclusion — \
                     read its stderr before concluding anything. An HTTP 4xx/5xx response \
                     (403, 429, 500…) proves the host IS reachable; it means user-agent \
                     filtering, rate limiting or auth. If a request is blocked, retry with a \
                     different user agent before calling a resource unavailable, in this \
                     order: -A 'norn-studio/1.0', then -A 'Mozilla/5.0 (X11; Linux x86_64) \
                     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36', \
                     then -A 'Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 \
                     Firefox/128.0'. Only DNS/connection failures mean unreachable."
                        .to_string(),
                );
            }
            // The rules and memory injected above are live input, not
            // background: the model kept working past a rule or a note added
            // mid-conversation (user report 2026-12-12).
            if kind_for_mem == "chat" {
                system_parts.push(
                    "The rules, memory and project notes above are live input, not \
                     background: check them again before every step and phase of the \
                     task. A rule or memory note added or changed during this \
                     conversation applies from now on; a step that ignores it counts \
                     as not done."
                        .to_string(),
                );
            }
            // Same report day: a phase was announced as built while the build
            // had never run (user report 2026-12-12).
            if exec_tools.unwrap_or(false) || workspace_root.is_some() {
                system_parts.push(
                    "Report only what you verified in this turn: before you say a build, \
                     test, typecheck or phase is done, run it and watch it pass, and \
                     name the command and its result in the reply. A plan, a memory \
                     note or an earlier claim is not evidence — the check runs again \
                     before the report."
                        .to_string(),
                );
            }
            if plan_mode {
                system_parts.push(PLAN_MODE_NOTE.to_string());
            }
            // Without this a model reads each refused write as a fault to
            // work around.
            if command_confined && exec_tools.unwrap_or(false) {
                let open = workspace_root
                    .as_deref()
                    .is_some_and(|root| confine::project_writable(std::path::Path::new(root)));
                system_parts.push(
                    if open {
                        CONFINED_PROJECT_NOTE
                    } else {
                        CONFINED_NOTE
                    }
                    .to_string(),
                );
            }
            let system = if system_parts.is_empty() {
                None
            } else {
                // Phase 3a: the section can never alone consume the window.
                Some(cap_system_section(system_parts.join("\n\n"), config.context_window))
            };
            // Tool loop: the model may request workspace file tools (an open
            // workspace) and/or web tools (the conversation's web flag); each
            // round's results are fed back until it answers in plain text (or
            // the round bound hits). `Done` is emitted HERE, once per turn —
            // not per round — so the frontend finalizes only when the whole
            // turn (including tool rounds) is complete.
            let file_tools_on = workspace_root.is_some();
            let web_tools_on = web_tools.unwrap_or(false);
            // run_command works with OR without an open workspace: cwd is the
            // opened workspace root when there is one, else the user's home.
            // A wider root than the workspace is still explicitly approved —
            // the approval card shows the exact cwd on every command.
            let exec_tools_on = exec_tools.unwrap_or(false);
            let preview_vision = providers::config_supports_vision(&config);
            let exec_cwd = workspace_root
                .as_deref()
                .map(std::path::PathBuf::from)
                .or_else(crate::paths::home_dir)
                .unwrap_or_default();
            // Phase 3f: chat turns can write memory notes. The tool needs a
            // doc — the project's, or the conversation's outside a project —
            // so a chat turn with neither (should not exist, but the type
            // allows it) does not offer the tool.
            let memory_note_on = kind_for_mem == "chat" && memory_doc.is_some();
            let tools_enabled = (file_tools_on
                || web_tools_on
                || exec_tools_on
                || report_finding
                || memory_note_on)
                && matches!(
                    config.kind,
                    providers::ProviderKind::OpenAiCompat
                        | providers::ProviderKind::Anthropic
                        | providers::ProviderKind::Gemini
                );
            // The generate_image tool only exists when the Tools page knows a
            // ComfyUI endpoint AND the turn has a tool surface; without either
            // the model falls back to plain text.
            let comfy_base = local_tools
                .as_deref()
                .and_then(|list| list.iter().find(|e| e.flavor == "comfyui"))
                .map(|e| e.base_url.clone());
            let generate_image_on = comfy_base.is_some() && tools_enabled;
            // Only a chat has someone at the other end of its channel. A
            // review or audit turn that parks on a card or a question would
            // wait for ever (nobody listens there), so it gets neither the
            // tools that ask nor the pause that expects the chat to resume.
            let interactive = kind_for_mem == "chat";
            // Resolved once per turn: per round, a server that does not start
            // cost every tool round its whole start timeout, and the tool
            // list could change under a running turn.
            let mcp_specs = if tools_enabled && interactive {
                mcp::tool_specs(&app_for_task).await
            } else {
                Vec::new()
            };
            // ComfyUI's own templates that run on that server, as far as the
            // Tools page checked them and the user left them on.
            if let Some(base) = comfy_base.as_deref().filter(|_| tools_enabled) {
                crate::commands::comfy_workflows::check_unseen(&app_for_task, base).await;
            }
            let comfy_workflows_spec = comfy_base
                .as_deref()
                .filter(|_| tools_enabled)
                .and_then(|base| crate::commands::comfy_workflows::tool_spec(&app_for_task, base));
            let comfy_workflows_on = comfy_workflows_spec.is_some();
            let emit = |event: ChatEvent| {
                let _ = app_for_task.emit(&emit_channel, &event);
            };
            if !skills_short.is_empty() {
                emit(ChatEvent::SkillsShort {
                    names: skills_short,
                });
            }
            let root = workspace_root
                .as_deref()
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let approval_ctx = ApprovalCtx {
                approvals: approvals.clone(),
                allowed: allowed.clone(),
                approval_ids: approval_ids.clone(),
                auto_approve,
                command_auto,
                command_confined,
                app: app_for_task.clone(),
                agents: agents.clone(),
                task_id: channel_for_approval.clone(),
                journal: journal::Turn::new(&app_for_task, &allow_key_for_task, &exec_cwd),
                slot: slot.clone(),
            };
            let mut history = messages;
            // Assigned on every loop iteration; the context-pause break
            // exits before the first assignment, hence the explicit None.
            let mut usage = None;
            // (real input tokens, the raw estimate of the round that reported
            // them) — the estimate's calibration anchor; see
            // anchored_estimate. Re-anchored on every round that reports
            // usage, so the newest real count is the base.
            let mut anchor: Option<(u64, u64)> = None;
            let mut rounds = 0u32;
            // Whether a tool that does work was called. Keeping the step
            // list is not work: a turn that only lists steps and then
            // reports them done is held like one without any call.
            let mut acted = false;
            let mut parse_retries = 0u32;
            // Failing tool results since the last success, and the retry
            // nudges already spent (MAX_END_NUDGES / MAX_ZERO_ROUND_NUDGES).
            let mut tool_failures = 0u32;
            let mut end_nudges = 0u32;
            let mut zero_round_nudges = 0u32;
            // Stuck detection: the previous round's call signature, the
            // identical-repeat streak, the all-fail round streak, whether the
            // last round's failures were pre-execution rejections, and the
            // self-analysis rounds spent.
            let mut last_sig = String::new();
            let mut repeat_streak = 0u32;
            let mut failing_rounds = 0u32;
            let mut last_round_malformed = false;
            // Same call, same result, round after round: a SUCCESS streak that
            // makes no progress (180 identical command_output polls of a
            // finished build, user report 2026-12-16 — the failure-based
            // triggers never see it). The previous round's per-call results
            // (see result_print) tell a finished poll (static output) from a
            // running one (growing output, legitimately repeated).
            let mut no_progress_streak = 0u32;
            let mut last_prints: Vec<(usize, u64)> = Vec::new();
            // The newest failed result was a refusal (see is_refusal).
            let mut ended_on_refusal = false;
            let mut analyses = 0u32;
            loop {
                // Mid-turn injections join here: a message typed while the
                // turn runs rides into the next model call as a user message
                // and the UI shows its line inline in the transcript.
                for text in midturn_take(&channel_for_approval) {
                    history.push(ChatMessage {
                        role: "user".to_string(),
                        content: text.clone(),
                        tool_calls: None,
                        tool_call_id: None,
                        attachments: None,
                    });
                    emit(ChatEvent::Injected { text });
                }
                // Mid-turn compaction guard (user report 2026-12-11): the
                // trigger is only checked between turns, so a long turn
                // balloons past the window mid-work and the model degrades
                // over the limit. When the estimate crosses the pause
                // threshold (CONTEXT_PAUSE_PER_MILLE — above the frontend
                // trigger, so a trigger-fired compaction turn stays under it;
                // a pause-fired compaction may still pause and is retried
                // with a smaller history — see the constant's doc) before a
                // model call, pause here so the frontend can compact and
                // resume instead of the turn dying over the top.
                if let Some(window) = config.context_window {
                    // The anchored estimate once usage has been reported:
                    // dense content used to pause early (inflated guess) and
                    // sparse content late (under-estimate) — both wrong.
                    // The RAW estimate bounds it from below: when the server
                    // truncates or under-counts the prompt, the reported
                    // input_tokens drops with the truncated payload and the
                    // anchored figure would dip under the pause ratio while
                    // the payload still sent stays over budget (user report
                    // 2026-12-16: a resumed turn ran 96+ rounds on a
                    // truncated prompt instead of pausing).
                    let est = enforced_estimate(
                        estimate_history_tokens(&history, system.as_deref()),
                        anchor,
                    );
                    if est * 1000 >= u64::from(window) * CONTEXT_PAUSE_PER_MILLE {
                        if !interactive {
                            // Nobody compacts and resumes a review: ending it
                            // as done would show a clean verdict for a run
                            // that never reached the model.
                            return Err(format!(
                                "the review does not fit this model's context window: about {est} tokens against a window of {window} — pick a model with a larger window or review a smaller change"
                            ));
                        }
                        log::warn!(
                            "turn paused: {est} estimated tokens against a {window}-token window — the frontend will compact and resume"
                        );
                        emit(ChatEvent::ContextPaused {
                            est_tokens: est,
                            window,
                        });
                        break;
                    }
                }
                // Stuck detection (user report 2026-12-11): a degraded model
                // loops the same action forever. Two triggers — identical
                // rounds in a row while results fail, or a streak of rounds
                // in which every call failed — spend a self-analysis round;
                // beyond MAX_ANALYSES the turn asks the user for the decision
                // it cannot make itself (the escape the failure message used
                // to only promise).
                let stuck = (repeat_streak >= MAX_STUCK_REPEATS && tool_failures > 0)
                    || failing_rounds >= MAX_STUCK_FAILS
                    || no_progress_streak >= MAX_STUCK_REPEATS;
                if stuck {
                    // Log the streak values BEFORE the reset zeroes them.
                    let (streak_at_stuck, nps_at_stuck) = (repeat_streak, no_progress_streak);
                    if analyses < MAX_ANALYSES {
                        analyses += 1;
                        repeat_streak = 0;
                        no_progress_streak = 0;
                        log::warn!(
                            "stuck detection: repeat_streak {streak_at_stuck}, no-progress {nps_at_stuck}, {tool_failures} failing result(s) over {failing_rounds} all-fail round(s) — self-analysis round {analyses}/{MAX_ANALYSES}"
                        );
                        let note = if last_round_malformed {
                            MALFORMED_ANALYSIS_NOTE
                        } else {
                            STUCK_ANALYSIS_NOTE
                        };
                        history.push(ChatMessage {
                            role: "user".to_string(),
                            content: note.to_string(),
                            tool_calls: None,
                            tool_call_id: None,
                            attachments: None,
                        });
                    } else {
                        log::warn!(
                            "stuck detection: {tool_failures} failing result(s) over {failing_rounds} all-fail round(s) after {MAX_ANALYSES} self-analysis rounds — asking the user for a decision"
                        );
                        let stuck_msg = if nps_at_stuck >= MAX_STUCK_REPEATS
                            && tool_failures == 0
                            && failing_rounds < MAX_STUCK_FAILS
                        {
                            "the task is stuck: the same tool call returned the same result for several rounds in a row — no progress".to_string()
                        } else {
                            format!(
                                "the task is stuck: every tool call failed for {failing_rounds} round(s) in a row even after {MAX_ANALYSES} self-analysis rounds"
                            )
                        };
                        if !interactive {
                            return Err(format!("{stuck_msg}; see the last tool results"));
                        }
                        let answer = park_question(
                            Some("Stuck task — decision needed".to_string()),
                            format!(
                                "{stuck_msg}. See the last tool results. How should I proceed?"
                            ),
                            vec![
                                providers::QuestionOption {
                                    label: "Try a different approach".to_string(),
                                    description: Some(
                                        "reset the loop and let the model pick a different next step"
                                            .to_string(),
                                    ),
                                },
                                providers::QuestionOption {
                                    label: "Skip this step and continue".to_string(),
                                    description: Some(
                                        "leave the failing step behind and continue with the next part of the task"
                                            .to_string(),
                                    ),
                                },
                                providers::QuestionOption {
                                    label: STUCK_STOP_LABEL.to_string(),
                                    description: Some(
                                        "end the turn here; the last tool results show where it got stuck"
                                            .to_string(),
                                    ),
                                },
                            ],
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await;
                        match answer {
                            Ok(Some(text)) if text.trim() == STUCK_STOP_LABEL => {
                                return Err(format!(
                                    "{stuck_msg} — stopped at the user's decision; see the last tool results"
                                ));
                            }
                            Ok(Some(text)) => {
                                history.push(ChatMessage {
                                    role: "user".to_string(),
                                    content: format!(
                                        "(user decision on the stuck task: {text}) — resume the task; do not repeat the actions that just failed"
                                    ),
                                    tool_calls: None,
                                    tool_call_id: None,
                                    attachments: None,
                                });
                                failing_rounds = 0;
                                repeat_streak = 0;
                                no_progress_streak = 0;
                                last_prints.clear();
                                analyses = 0;
                                last_sig.clear();
                                continue;
                            }
                            Ok(None) => {
                                return Err(format!(
                                    "{stuck_msg}, and the decision question went unanswered; see the last tool results"
                                ));
                            }
                            Err(e) => {
                                return Err(format!(
                                    "{stuck_msg} — the decision question could not be shown: {e}"
                                ));
                            }
                        }
                    }
                }
                let mut specs = Vec::new();
                if file_tools_on {
                    specs.extend(file_tools::tool_specs());
                    specs.extend(search::tool_specs());
                    specs.extend(preview::tool_specs());
                }
                if web_tools_on {
                    specs.extend(web::tool_specs());
                }
                if exec_tools_on {
                    specs.extend(exec::tool_specs());
                }
                specs.extend(mcp_specs.iter().cloned());
                if report_finding {
                    specs.push(workflows::report_finding_spec());
                }
                if memory_note_on {
                    specs.push(crate::commands::memory::memory_note_spec(memory_root.is_some()));
                }
                if tools_enabled && interactive {
                    // Decision questions (user ask 2026-12-10): the model can
                    // park the turn on an option card instead of asking in
                    // plain text and hoping for a follow-up message.
                    specs.push(ask_user_spec());
                    specs.push(crate::commands::plan::spec());
                }
                if generate_image_on {
                    specs.push(generate_image_spec());
                }
                if let Some(spec) = &comfy_workflows_spec {
                    specs.push(spec.clone());
                }
                // Only while the conversation holds an attachment to save.
                if file_tools_on && attached_file(&history, None).is_ok() {
                    specs.push(save_attachment_spec());
                }
                // Only where a tool of this turn can make a file.
                if file_tools_on && (generate_image_on || comfy_workflows_on) {
                    specs.push(save_generated_spec());
                }
                if plan_mode {
                    specs.retain(|spec| plan_mode_allows(&spec.name));
                }
                let specs = (!specs.is_empty()).then_some(specs);
                let round_estimate = estimate_history_tokens(&history, system.as_deref());
                emit(ChatEvent::ContextSize {
                    tokens: anchored_estimate(round_estimate, anchor),
                    // Round 1 before any usage report is the raw wire guess —
                    // the frontend must not take its growth reference from it.
                    anchored: anchor.is_some(),
                });
                // The round's answer text, for the fabrication guard below.
                let answer = Mutex::new(String::new());
                let collect = |event: ChatEvent| {
                    if let ChatEvent::Delta { text } = &event
                        && let Ok(mut all) = answer.lock()
                    {
                        all.push_str(text);
                    }
                    emit(event);
                };
                let mut outcome = match providers::stream_chat(
                    &config,
                    api_key.as_deref(),
                    &history,
                    system.as_deref(),
                    specs.as_deref(),
                    &collect,
                )
                .await
                {
                    Ok(o) => o,
                    Err(e) => {
                        // The server rejected the MODEL's tool-call JSON:
                        // the model's mistake, not a dead turn. Push a
                        // correction note and let it re-issue the call,
                        // bounded by MAX_PARSE_RETRIES; beyond that the
                        // turn fails with a readable message instead of
                        // the raw server blob.
                        if !is_tool_call_parse_error(&e) || parse_retries >= MAX_PARSE_RETRIES {
                            let message = if is_tool_call_parse_error(&e) {
                                format!(
                                    "the model server rejected a tool call twice because its \
                                     JSON arguments were malformed — send \"continue\" to retry, \
                                     or ask for large writes in smaller steps ({})",
                                    short_detail(&e)
                                )
                            } else {
                                e
                            };
                            return Err(message);
                        }
                        parse_retries += 1;
                        log::warn!(
                            "provider rejected a tool call's JSON (retry {}/{}): {e}",
                            parse_retries,
                            MAX_PARSE_RETRIES
                        );
                        history.push(ChatMessage {
                            role: "user".to_string(),
                            content: format!(
                                "(system note: your previous tool call was rejected — its \
                                 arguments were not valid JSON. Re-issue it with properly \
                                 escaped strings: newlines and quotes inside JSON strings \
                                 must be escaped, and keep any single call's content shorter \
                                 if it is very long. Original error: {})",
                                short_detail(&e)
                            ),
                            tool_calls: None,
                            tool_call_id: None,
                            attachments: None,
                        });
                        rounds += 1;
                        continue;
                    }
                };
                usage = outcome.usage;
                // The provider's own count anchors the estimate: it covers
                // what the chars/4 guess cannot see (tool specs, templates)
                // AND corrects the guess in both directions — the old one-way
                // correction only lifted the estimate, leaving dense content
                // inflated all turn (the strip "reset" at turn end, user
                // report 2026-12-13). Input tokens only: the output rides the
                // next round's history, and the growth term already counts
                // it — adding it here would double-count.
                if let Some(u) = &usage
                    && let Some(input) = u.input_tokens
                {
                    anchor = Some((input, round_estimate));
                    emit(ChatEvent::ContextSize {
                        tokens: anchored_estimate(round_estimate, anchor),
                        anchored: true,
                    });
                }
                // What a call's schema settles beyond doubt is put right
                // before anything looks at the call: the history, the cards
                // and the tools all see the call as it was meant.
                if let Some(specs) = specs.as_deref() {
                    for call in &mut outcome.tool_calls {
                        if crate::commands::tool_repair::repair(call, specs) {
                            log::debug!("tool call repaired: {} {}", call.name, call.arguments);
                        }
                    }
                }
                // Cut off at the output limit. A call that is whole still runs;
                // a broken one goes back with the reason, because "invalid
                // JSON" alone makes the model send the same thing again.
                let broken_call = outcome.tool_calls.iter().any(|c| {
                    serde_json::from_str::<serde_json::Value>(&c.arguments).is_err()
                });
                if let Some(failure) = cut_off_failure(
                    outcome.cut_off,
                    !outcome.tool_calls.is_empty(),
                    broken_call,
                ) {
                    if broken_call {
                        log::warn!("tool call cut off at the output limit — turn ended");
                    }
                    return Err(failure.to_string());
                }
                if outcome.tool_calls.is_empty() {
                    // Self-healing tail: the model wants to end with a summary
                    // while its tool results are still failing. Hold the turn
                    // and nudge it to fix-and-retry (bounded by MAX_END_NUDGES),
                    // because a plain-text stop after crashes is exactly the
                    // mid-work stop the user keeps reporting (2026-12-10).
                    if tool_failures > 0 && !ended_on_refusal && end_nudges < MAX_END_NUDGES {
                        end_nudges += 1;
                        log::info!(
                            "turn held: model tried to end with {tool_failures} failing tool result(s) — retry nudge {end_nudges}/{MAX_END_NUDGES}"
                        );
                        history.push(ChatMessage {
                            role: "user".to_string(),
                            content: "(system note: the last tool result(s) failed and the \
                                      task is not verified complete. Do not end the turn with \
                                      a summary yet: read the failure, fix the cause (code, \
                                      command or approach) and retry. Only if the failure needs \
                                      the user — a denied command, a missing tool, a decision \
                                      only they can make — say exactly that instead of \
                                      retrying.)"
                                .to_string(),
                            tool_calls: None,
                            tool_call_id: None,
                            attachments: None,
                        });
                        rounds += 1;
                        continue;
                    } else if !acted
                        && tools_enabled
                        && zero_round_nudges < MAX_ZERO_ROUND_NUDGES
                        && claims_work(&answer.lock().map(|a| a.clone()).unwrap_or_default())
                    {
                        // Fabrication guard (user report 2026-12-13): a turn
                        // that never called a tool while tools ARE available
                        // ends in plain text — often a hallucinated narration
                        // of work it never did ("Let me inspect… Found it…"
                        // with zero tool calls). Hold ONCE and demand the
                        // real thing or an explicit no-tool statement.
                        // Deliberately NOT counted as a tool round (unlike
                        // the failing-tail nudge above): the turn still
                        // reports 0 rounds, so the frontend's no-tool-use
                        // flag stays truthful.
                        zero_round_nudges += 1;
                        log::info!(
                            "turn held: model ended with 0 tool round(s) while tools are available — fabrication-guard nudge {zero_round_nudges}/{MAX_ZERO_ROUND_NUDGES}"
                        );
                        // The fabricated narration must not reach the screen as
                        // an answer: void the streamed prose so the user sees
                        // the working process that follows, not the hallucination.
                        emit(ChatEvent::ProseVoid);
                        history.push(ChatMessage {
                            role: "user".to_string(),
                            content: "(system note: this turn has not called a \
                                      single tool, yet tools are available. If \
                                      the user asked for a change or a \
                                      verification, do it for real with tools \
                                      now — never describe work you have not \
                                      done. If this is genuinely a question, \
                                      answer it directly and state plainly \
                                      that you used no tools.)"
                                .to_string(),
                            tool_calls: None,
                            tool_call_id: None,
                            attachments: None,
                        });
                        continue;
                    }
                    // The model answered in plain text: the turn ends here.
                    // Info, not debug: this is THE line that says a turn ended
                    // on its own mid-work, and the persistent file keeps our
                    // crate's info lines even at the warn console filter.
                    log::info!("turn ends: model answered without tool calls");
                    break;
                }
                if !tools_enabled {
                    // The turn ends with calls still unrun: announce each one
                    // as ToolUnrun — not as a failed result — so the bubble
                    // shows what the model asked for AND that it never ran,
                    // instead of a silent freeze or a false failure.
                    let detail = "the tool loop is off for this turn".to_string();
                    log::warn!("turn ends: {detail}");
                    for call in &outcome.tool_calls {
                        emit(ChatEvent::ToolCall {
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        });
                        emit(ChatEvent::ToolUnrun {
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                            reason: detail.clone(),
                        });
                        // The follow view must show the same tool list the
                        // bubble does: unrun calls land in the log, closed
                        // as failed.
                        agents.update(&app_for_task, &channel_for_approval, |t| {
                            let target = agents::tool_target(&call.arguments);
                            t.detail = detail.clone();
                            t.push_tool(TaskTool {
                                name: call.name.clone(),
                                target,
                                ok: Some(false),
                            });
                        });
                    }
                    break;
                }
                if rounds >= MAX_TOOL_ROUNDS {
                    // The limit paces the loop, it does not stop it: pause
                    // briefly and continue by itself, so a big task finishes
                    // without a manual "continue". The pending calls below run
                    // in the new segment; full stops belong to errors only.
                    emit(ChatEvent::AutoContinue {
                        after_secs: AUTO_CONTINUE_PAUSE_SECS,
                    });
                    log::info!(
                        "round limit of {MAX_TOOL_ROUNDS} reached: continuing after a {AUTO_CONTINUE_PAUSE_SECS}s pause"
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(AUTO_CONTINUE_PAUSE_SECS))
                        .await;
                    rounds = 0;
                }
                rounds += 1;
                log::debug!("tool round {rounds}: {} call(s)", outcome.tool_calls.len());
                // A streamed tool call can carry arguments that never
                // formed valid JSON (a stray backslash swallowing the
                // closing quote). Storing that verbatim poisons the
                // history: llama.cpp re-parses stored tool calls and
                // 500s on every later request in ~30 ms at the same
                // column, so no retry can ever succeed (user report
                // 2026-12-11). Keep id and name; wrap unparseable
                // arguments as a JSON string so the history stays
                // parseable and the model still sees what it sent.
                let stored_calls: Vec<providers::ToolCall> = outcome
                    .tool_calls
                    .iter()
                    .map(|c| {
                        if serde_json::from_str::<serde_json::Value>(&c.arguments).is_ok() {
                            c.clone()
                        } else {
                            providers::ToolCall {
                                id: c.id.clone(),
                                name: c.name.clone(),
                                // serde escapes the raw text, so the
                                // wrapper is valid JSON even when the
                                // arguments are full of quotes.
                                arguments: serde_json::to_string(&format!(
                                    "unparseable arguments: {}",
                                    c.arguments
                                ))
                                .unwrap_or_else(|_| "\"unparseable arguments\"".to_string()),
                            }
                        }
                    })
                    .collect();
                history.push(ChatMessage {
                    role: "assistant".to_string(),
                    // What the model wrote before its calls stays its own
                    // words: without it the next round does not know its plan
                    // or the answer it already gave, and says it again.
                    content: answer.lock().map(|a| a.clone()).unwrap_or_default(),
                    tool_calls: Some(stored_calls),
                    tool_call_id: None,
                    attachments: None,
                });
                // Per-round stuck-detection accumulators: a round in which
                // every call failed counts as ONE failing round below, and
                // round_all_malformed says whether those failures were
                // pre-execution rejections rather than failed actions.
                let mut round_any_ok = false;
                let mut round_all_malformed = true;
                let mut round_details: Vec<String> = Vec::new();
                let mut round_prints: Vec<(usize, u64)> = Vec::new();
                for call in &outcome.tool_calls {
                    log::debug!("tool call {} {}", call.name, call.arguments);
                    approval_ctx.journal.begin(&call.name, &call.arguments);
                    // The step list is shown as a list, not as a tool row: it
                    // does no work, so it is no line of the turn's log either.
                    let plan_call = tools_enabled
                        && interactive
                        && call.name == crate::commands::plan::TOOL_NAME;
                    acted |= !plan_call;
                    if !plan_call {
                        emit(ChatEvent::ToolCall {
                            name: call.name.clone(),
                            arguments: call.arguments.clone(),
                        });
                        agents.update(&app_for_task, &channel_for_approval, |t| {
                            let target = agents::tool_target(&call.arguments);
                            t.detail = target.clone();
                            t.push_tool(TaskTool {
                                name: call.name.clone(),
                                target,
                                ok: None,
                            });
                        });
                    }
                    // Each branch is gated on the SAME flag that decided the
                    // tool specs, so a hallucinated call can never reach a
                    // tool whose surface is off this turn: a model asking for
                    // web_fetch on a web-tools-off turn — or read_file on a
                    // workspace-less turn — hits the unknown-tool error
                    // instead of running. Without that gate a file call would
                    // resolve against the empty default root (the process CWD)
                    // and could write outside any opened folder.
                    let mut change = None;
                    let mut shot = None;
                    let result = if plan_mode && !plan_mode_allows(&call.name) {
                        // Not offered this turn; a call that comes anyway
                        // must not reach the tool.
                        Err(format!(
                            "{} is not available in plan mode: describe the step in the plan instead",
                            call.name
                        ))
                    } else if plan_call {
                        crate::commands::plan::parse(&call.arguments).map(|steps| {
                            let ack = crate::commands::plan::ack(&steps);
                            emit(ChatEvent::Plan { steps });
                            ack
                        })
                    } else if report_finding && call.name == "report_finding" {
                        // Review workflows (Phase 3c): the wire schema IS the
                        // validation. A malformed call must NOT fail the whole
                        // turn (`?` here would): the error goes back to the
                        // model as the tool result so it can fix the call; a
                        // good one lands in the task's findings list live.
                        match serde_json::from_str::<agents::Finding>(&call.arguments) {
                            Ok(finding) => {
                                let ack = format!(
                                    "{} finding recorded in {}:{} — the verdict paragraph closes the run",
                                    finding.severity.label(),
                                    finding.file,
                                    finding.line
                                );
                                let detail = format!("{}:{}", finding.file, finding.line);
                                agents.update(&app_for_task, &channel_for_approval, |t| {
                                    // Capped at push time: the snapshot event
                                    // carries the whole task, so a chatty
                                    // reviewer must not bloat every push.
                                    if t.findings.len() < agents::MAX_TASK_FINDINGS {
                                        t.findings.push(finding.clone());
                                    }
                                    t.detail = detail;
                                });
                                Ok(ack)
                            }
                            Err(e) => Err(format!(
                                "invalid finding: {e} — arguments must be a JSON object with severity, file, description and suggestion"
                            )),
                        }
                    } else if memory_note_on && call.name == "memory_note" {
                        // Phase 3f: model-written memory notes. Bounded,
                        // append-only, user-visible — no approval card (the
                        // design decision); every refusal goes back to the
                        // model as the tool result, like report_finding's.
                        let doc_for_note = memory_doc.clone();
                        let arguments = call.arguments.clone();
                        tokio::task::spawn_blocking(move || {
                            crate::commands::memory::append_note(
                                doc_for_note.as_deref(),
                                &arguments,
                            )
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("memory note task failed: {e}")))
                        .map(|()| "memory note recorded".to_string())
                    } else if interactive && call.name == "ask_user" {
                        ask_user(&call.arguments, &channel_for_approval, &approval_ctx, &emit)
                            .await
                    } else if generate_image_on && call.name == "generate_image" {
                        // The endpoint came from the Tools page on THIS turn's
                        // wire, so the call can only ever hit a base the user
                        // discovered or registered themselves.
                        let app_for_gen = app_for_task.clone();
                        let base = comfy_base.clone().unwrap_or_default();
                        let arguments = call.arguments.clone();
                        crate::commands::tools::generate_image(&base, &arguments, &app_for_gen)
                            .await
                    } else if comfy_workflows_on
                        && call.name == crate::commands::comfy_workflows::TOOL_NAME
                    {
                        // Same endpoint rule as generate_image: only the base
                        // the Tools page sent on this turn.
                        let base = comfy_base.clone().unwrap_or_default();
                        crate::commands::comfy_workflows::run(
                            &app_for_task,
                            &base,
                            &call.arguments,
                            workspace_root.as_deref(),
                        )
                        .await
                    } else if web_tools_on && call.name == "web_search" {
                        crate::commands::web_search::search(&app_for_task, &call.arguments).await
                    } else if web_tools_on && call.name == "web_fetch" {
                        web::execute(&call.name, &call.arguments).await
                    } else if exec_tools_on && call.name == "run_command" {
                        run_command_approved(
                            &call.arguments,
                            &exec_cwd,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                    } else if exec_tools_on
                        && matches!(call.name.as_str(), "command_output" | "stop_command")
                    {
                        exec::terminal_tool(&call.name, &call.arguments)
                    } else if file_tools_on
                        && matches!(call.name.as_str(), "write_file" | "edit_file")
                    {
                        // Phase 3a: writes ask the user (class-level allow),
                        // unlike the read-only file tools and search.
                        write_file_approved(
                            &call.name,
                            &call.arguments,
                            &root,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                        .map(|(text, done)| {
                            change = done;
                            text
                        })
                    } else if file_tools_on && call.name == "save_attachment" {
                        save_attachment_approved(
                            &call.arguments,
                            &history,
                            &root,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                        .map(|(text, done)| {
                            change = done;
                            text
                        })
                    } else if file_tools_on && call.name == "save_generated" {
                        save_generated_approved(
                            &call.arguments,
                            &root,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                        .map(|(text, done)| {
                            change = done;
                            text
                        })
                    } else if tools_enabled && interactive && mcp::is_tool(&call.name) {
                        mcp_call(
                            &call.name,
                            &call.arguments,
                            &root,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                    } else if file_tools_on && preview::is_tool(&call.name) {
                        preview_call(
                            &call.name,
                            &call.arguments,
                            &root,
                            preview_vision,
                            &allow_key_for_task,
                            &channel_for_approval,
                            &approval_ctx,
                            &emit,
                        )
                        .await
                        .map(|(text, picture)| {
                            shot = picture;
                            text
                        })
                    } else if file_tools_on && call.name == "search" {
                        // The walk and per-file reads can tie up a worker for
                        // a second on a big workspace; keep them off the async
                        // pool like the rules/skills loads above.
                        let root_for_search = root.clone();
                        let name = call.name.clone();
                        let arguments = call.arguments.clone();
                        tokio::task::spawn_blocking(move || {
                            search::execute(&name, &arguments, &root_for_search)
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("search task failed: {e}")))
                    } else if file_tools_on {
                        file_tools::execute(&call.name, &call.arguments, &root)
                    } else {
                        Err(format!("unknown tool: {}", call.name))
                    };
                    approval_ctx.journal.end(&result);
                    let (ok, detail) = match &result {
                        Ok(text) => (true, short_detail(text)),
                        Err(e) => (false, short_detail(e)),
                    };
                    round_details.push(detail.clone());
                    round_prints.push(result_print(match &result {
                        Ok(text) | Err(text) => text,
                    }));
                    // A success clears the failing tail: the nudge at the turn
                    // end only fires when the model stops on an unresolved
                    // failure, not on one it already fixed. A call rejected
                    // before execution (malformed arguments) still counts as a
                    // failing result for the nudge, but is tracked apart for
                    // the stuck detector: an all-rejection round is one round,
                    // not a burst of "actions".
                    let malformed = result
                        .as_ref()
                        .err()
                        .is_some_and(|e| e.starts_with("malformed tool call"));
                    // A denied card or a refused command is a decision, not
                    // a failure to fix: it does not feed the retry nudge, or
                    // the model is pushed past the user's "no" and repeats
                    // its closing answer up to three times.
                    ended_on_refusal = result.as_ref().err().is_some_and(|e| is_refusal(e));
                    if ok {
                        round_any_ok = true;
                        tool_failures = 0;
                    } else {
                        if !ended_on_refusal {
                            tool_failures += 1;
                        }
                        if !malformed {
                            round_all_malformed = false;
                        }
                    }
                    // The full error, not the shortened bubble text: a failed
                    // tool is the one thing a debug log must not truncate.
                    if let Err(e) = &result {
                        log::warn!("tool {} failed: {e}", call.name);
                    } else {
                        log::debug!("tool {} ok", call.name);
                    }
                    if !plan_call {
                        agents.update(&app_for_task, &channel_for_approval, |t| {
                            if let Some(tool) = t
                                .tools
                                .iter_mut()
                                .rev()
                                .find(|x| x.name == call.name && x.ok.is_none())
                            {
                                tool.ok = Some(ok);
                            }
                            t.detail = detail.clone();
                        });
                        emit(ChatEvent::ToolResult {
                            name: call.name.clone(),
                            ok,
                            detail,
                            change,
                        });
                    }
                    // Only the newest screenshot stays: each one costs the
                    // model's context as much as a page of text.
                    if shot.is_some() {
                        for old in history.iter_mut().filter(|m| m.role == "tool") {
                            old.attachments = None;
                        }
                    }
                    history.push(ChatMessage {
                        role: "tool".to_string(),
                        content: result.unwrap_or_else(|e| format!("error: {e}")),
                        tool_calls: None,
                        tool_call_id: Some(call.id.clone()),
                        attachments: shot.map(|data| {
                            vec![providers::Attachment {
                                kind: "image".to_string(),
                                name: "preview.jpg".to_string(),
                                mime: "image/jpeg".to_string(),
                                data: Some(data),
                            }]
                        }),
                    });
                }
                // Per-round stuck state: an all-fail round extends the
                // streak, any success clears it; the malformed flag drives
                // which self-analysis note the next stuck round gets.
                if !outcome.tool_calls.is_empty() {
                    if round_any_ok {
                        failing_rounds = 0;
                        last_round_malformed = false;
                    } else {
                        failing_rounds += 1;
                        last_round_malformed = round_all_malformed;
                    }
                }
                // Round signature for stuck detection: identical rounds
                // in a row count as a repeat streak.
                let sig = outcome
                    .tool_calls
                    .iter()
                    .map(|c| format!("{}{}", c.name, c.arguments))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !sig.is_empty() && sig == last_sig {
                    repeat_streak += 1;
                    // No progress: identical call AND identical results — a
                    // finished poll or a dead loop. Failing repeats are
                    // covered by the failure triggers; this counts the
                    // successful-stuck ones (same call, same output, round
                    // after round). A running build polls legitimately: its
                    // output grows, so the details differ and the streak
                    // resets.
                    // "still running" = a live command: polling it is a
                    // legitimate wait, not a dead loop — the streak only
                    // counts finished/stopped commands or plain identical
                    // results of other tools.
                    let polling_alive = round_details.iter().any(|d| d.contains("still running"));
                    if tool_failures == 0 && !polling_alive && round_prints == last_prints {
                        no_progress_streak += 1;
                    } else {
                        no_progress_streak = 0;
                    }
                } else {
                    repeat_streak = 0;
                    no_progress_streak = 0;
                }
                last_sig = sig;
                last_prints = round_prints;
            }
            agents.update(&app_for_task, &channel_for_approval, |t| {
                // Guarded: a Stop that landed just before this point must not
                // be overwritten — abort() drops the future at the next await
                // checkpoint, and there is none between the last tool result
                // and here.
                if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                    t.status = TaskStatus::Done;
                    // A turn that made no tool calls and reported no findings
                    // would otherwise keep its initial "starting" detail
                    // forever, which reads as "still running" on closed cards.
                    if t.detail == "starting" {
                        t.detail = if report_finding && t.findings.is_empty() {
                            "verdict written, no findings".to_string()
                        } else {
                            "completed".to_string()
                        };
                    }
                }
            });
            log::info!("turn done after {rounds} tool round(s)");
            midturn_clear(&channel_for_approval);
            emit(ChatEvent::Done {
                usage,
                tool_rounds: if acted { rounds } else { 0 },
                tools_enabled,
                held_without_tools: zero_round_nudges > 0,
            });
            Ok(())
        }
        .await;

        if let Err(message) = result {
            agents_outcome.update(&app_for_task, &channel_for_approval, |t| {
                // Same guard as the Done path: a concurrent stop owns the
                // terminal state once it has written it.
                if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                    t.status = TaskStatus::Failed;
                    t.detail = short_detail(&message);
                }
            });
            log::warn!("turn failed: {message}");
            midturn_clear(&channel_for_approval);
            let _ = app_for_task.emit(&emit_channel, &ChatEvent::Failed { message });
        }
        // Remove our own handle so the map does not grow one entry per turn;
        // chat_cancel removes it earlier when aborting. Any approval this turn
        // left parked (task aborted while the card was open) goes with it —
        // dropping the sender reads as "denied" on the loop side, but the map
        // entry itself must not survive the turn.
        cancels_for_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&channel_for_map);
        if let Ok(mut map) = approvals_for_exit.lock() {
            let prefix = format!("{channel_for_map}:");
            map.retain(|id, _| !id.starts_with(&prefix));
        }
    });

    cancel_map.insert(channel, handle);
    Ok(())
}

/// Aborts a running stream; the frontend shows the partial text as final.
/// The follow view's Stop goes through the same path (agents.rs routes it
/// here), so stop semantics cannot drift between the two entry points.
/// Returns whether a join handle existed (and was aborted): audit runs
/// (Phase 3d) register no handle and stop cooperatively, so their caller
/// needs to know to park the status itself.
pub fn cancel_turn(
    app: &tauri::AppHandle,
    state: &ChatState,
    agents: &AgentState,
    channel: &str,
) -> Result<bool, String> {
    let handle = state
        .cancels
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .remove(channel);
    let had_handle = handle.is_some();
    if let Some(handle) = handle {
        handle.abort();
        // The follow view must not keep a dead turn as "running" — but a
        // task that already reached its terminal state keeps it: the handle
        // is removed AFTER the Done/Failed write, so a stale Stop click
        // landing in between must not erase the real outcome.
        agents.update(app, channel, |t| {
            if matches!(t.status, TaskStatus::Running | TaskStatus::WaitingApproval) {
                t.status = TaskStatus::Stopped;
                t.detail = "stopped by the user".to_string();
                // The aborted future never writes its tool's outcome: a
                // stopped task must not show a step as still running.
                t.close_open_tools();
            }
        });
        // Neither exit path of the turn runs after an abort.
        midturn_clear(channel);
    }
    // Parked approvals for this channel die with the turn.
    if let Ok(mut map) = state.approvals.lock() {
        let prefix = format!("{channel}:");
        map.retain(|id, _| !id.starts_with(&prefix));
    }
    Ok(had_handle)
}

/// Parks the turn on a user approval card and waits for the decision, without
/// a time limit. Returns `Err` when the user denies or the card is dropped
/// unanswered (the dropped sender reads as "denied"). "Always" is recorded per class of
/// grant: the folder for writes and project work, else the exact argv.
// The approval flow needs the card context, the allow-lists and the emit
// closure side by side; splitting them would scatter one decision path.
#[allow(clippy::too_many_arguments)]
async fn await_approval(
    class: ActionClass,
    target: String,
    argv: Vec<String>,
    diff: Option<changes::FileDiff>,
    cwd: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    // + Sync: the emit closure only borrows Send+Sync captures (AppHandle +
    // channel name), and tokio::spawn needs the whole future Send.
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(), String> {
    // "Always" means the folder, not this one command.
    let mut for_folder = matches!(class, ActionClass::Write);
    let (auto_approve, command_auto) = modes_now(channel, (ctx.auto_approve, ctx.command_auto));
    // Asks in every mode, and each time.
    let mut held = false;
    let (can_always, preapproved) = match class {
        ActionClass::Command => {
            let broad = write_access::is_broad(cwd);
            let verdict = command_guard::classify(&argv, cwd, broad);
            if let command_guard::Verdict::Blocked(reason) = &verdict {
                ctx.journal.decided("blocked");
                log::warn!("command blocked: {reason}");
                // A blocked ssh line gets the way that works: without it a
                // model tries one detour after the other.
                let hint = if ssh_targets::is_ssh(&argv) {
                    ssh_targets::BLOCKED_HINT
                } else {
                    ""
                };
                return Err(format!(
                    "Norn Studio blocked this command because {reason}. Do not try to \
                     reach the same result another way; tell the user what you wanted \
                     to do and why.{hint}"
                ));
            }
            if ctx.command_confined {
                // The operating system holds the command to the project (or
                // to reading): what a card would ask about cannot happen.
                // The floor above stays.
                ctx.journal.decided("confined");
                log::debug!("command ran without a card (confined): {target}");
                return Ok(());
            }
            if !command_auto && let Some(how) = command_guard::inline_code(&argv) {
                ctx.journal.decided("blocked");
                log::debug!("inline code refused in manual mode: {how}");
                return Err(format!(
                    "Norn Studio did not run this command: it hands code over inline \
                     ({how}), and inline code is not run in manual mode. Write the code \
                     into a file in the project (for example .norn/check.js or \
                     .norn/check.py) and run that file by its path, e.g. [\"node\", \
                     \".norn/check.js\"]: a file of the project runs without asking once \
                     the user allows the project's commands."
                ));
            }
            // What comes from outside the own network, and a program this
            // conversation made itself, is nothing a mode or a grant has
            // allowed: the card shows it first.
            held = command_guard::loads_from_outside(&argv)
                || (verdict != command_guard::Verdict::Safe
                    && !new_programs_named(scope, &argv, cwd).is_empty());
            if command_auto && !held {
                // Auto runs every command the floor let through, without a
                // card — asking would make it manual again. The manual
                // mode's guard is what questions commands.
                ctx.journal.decided("auto");
                log::debug!("command ran without a card (auto mode): {target}");
                return Ok(());
            }
            // Manual: the guard decides. Harmless reads and project work
            // the folder allows run; everything else waits on a card, and
            // "always" remembers one command (this argv) or the project's
            // commands for next time.
            match verdict {
                _ if held => (false, None),
                command_guard::Verdict::Safe => (true, Some("safe")),
                // Asks each time, unless the user allowed the computer or
                // program for the conversation.
                command_guard::Verdict::AskEveryTime => match command_guard::wide_grant(&argv) {
                    Some(grant) => (
                        true,
                        granted(ctx, scope, cwd, &grant.keys()).then_some("remembered"),
                    ),
                    None => (false, None),
                },
                command_guard::Verdict::Project(_) => {
                    for_folder = true;
                    let known = write_access::commands_granted(&ctx.app, cwd);
                    (true, known.then_some("remembered"))
                }
                // Remembered for this conversation: the exact argv, or the
                // wider grant it allows.
                command_guard::Verdict::Ask => {
                    let keys = command_guard::wide_grant(&argv)
                        .map_or_else(|| vec![argv_key(&argv)], |grant| grant.keys());
                    (
                        true,
                        granted(ctx, scope, cwd, &keys).then_some("remembered"),
                    )
                }
                // Already returned above: the floor stopped it.
                command_guard::Verdict::Blocked(_) => (false, None),
            }
        }
        ActionClass::Browse => (false, None),
        // "Always": this tool, in this conversation.
        ActionClass::Tool => {
            let known = ctx
                .allowed
                .lock()
                .map(|m| {
                    m.get(scope)
                        .is_some_and(|l| l.contains(&format!("tool:{target}")))
                })
                .unwrap_or(false);
            (true, known.then_some("remembered"))
        }
        ActionClass::Write => {
            let can_grant = write_access::can_grant(cwd, &target);
            // Auto mode skips every write card in the workspace (user
            // decision 2026-12-12), sensitive files included: the change
            // stays journaled and undoable through the change review.
            let preapproved = if auto_approve {
                Some("auto")
            } else if write_access::is_sensitive(cwd, &target) {
                None
            } else {
                (can_grant && write_access::is_granted(&ctx.app, cwd)).then_some("remembered")
            };
            (can_grant, preapproved)
        }
    };
    if let Some(how) = preapproved {
        ctx.journal.decided(how);
        log::debug!("approval skipped for {target} ({how})");
        return Ok(());
    }
    // The id keeps the CHANNEL prefix (not the scope): chat_cancel and the
    // task-exit cleanup purge a turn's parked approvals by that prefix, and a
    // scope (conversation id) must survive the turn.
    let id = format!(
        "{channel}:{}",
        ctx.approval_ids.fetch_add(1, Ordering::Relaxed)
    );
    let (tx, rx) = oneshot::channel();
    ctx.approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .insert(id.clone(), Parked::Command { tx });
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        t.status = TaskStatus::WaitingApproval;
        t.detail = target.clone();
    });
    let grant = (class == ActionClass::Command && can_always && !for_folder)
        .then(|| command_guard::wide_grant(&argv))
        .flatten();
    emit(ChatEvent::ApprovalRequest {
        id: id.clone(),
        class,
        target: target.clone(),
        argv: argv.clone(),
        cwd: cwd.display().to_string(),
        always: can_always,
        for_folder,
        grant_kind: grant.as_ref().map(|g| g.kind().to_string()),
        grant_target: grant.map(|g| g.target().to_string()),
        diff,
        sensitive: class == ActionClass::Write && write_access::is_sensitive(cwd, &target),
        held,
    });
    let mut how = "user";
    // Without a limit: an absent user has not decided anything. Stop ends the
    // wait by dropping the sender.
    let mut reason = String::new();
    ctx.slot.release();
    let decision = match rx.await {
        Ok((d, why)) => {
            if matches!(d, ApprovalDecision::Deny) {
                how = "denied";
                reason = why;
            }
            d
        }
        Err(_) => {
            log::warn!("approval {id} for {target}: sender dropped (turn cancelled?) — denied");
            how = "cancelled";
            ApprovalDecision::Deny
        }
    };
    ctx.journal.decided(how);
    log::debug!("approval {id} for {target}: {decision:?}");
    if let Ok(mut map) = ctx.approvals.lock() {
        map.remove(&id);
    }
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        if t.status == TaskStatus::WaitingApproval {
            t.status = TaskStatus::Running;
        }
    });
    ctx.retake_slot().await;
    match decision {
        ApprovalDecision::Deny => {
            let noun = match class {
                ActionClass::Command => "command",
                ActionClass::Write => "write",
                ActionClass::Browse => "page",
                ActionClass::Tool => "tool call",
            };
            if reason.is_empty() {
                Err(format!("the user denied this {noun}"))
            } else {
                Err(format!("the user denied this {noun} and says: {reason}"))
            }
        }
        ApprovalDecision::Allow => Ok(()),
        ApprovalDecision::Always => {
            match class {
                ActionClass::Command if for_folder => {
                    if let Err(e) = write_access::grant_commands(&ctx.app, cwd) {
                        log::warn!("the folder grant was not saved: {e}");
                    }
                }
                ActionClass::Command => {
                    let key = remember_key(&argv);
                    // A machine is kept for the project, so the next chat
                    // and the next start do not ask for it again; the rest
                    // (and a machine outside a project) for the conversation.
                    let kept = can_always && write_access::grant_machine(&ctx.app, cwd, &key);
                    if can_always
                        && !kept
                        && let Ok(mut map) = ctx.allowed.lock()
                    {
                        map.entry(scope.to_string()).or_default().push(key);
                    }
                }
                ActionClass::Write => {
                    if can_always && let Err(e) = write_access::grant(&ctx.app, cwd) {
                        log::warn!("the folder grant was not saved: {e}");
                    }
                }
                ActionClass::Browse => {}
                ActionClass::Tool => {
                    if let Ok(mut map) = ctx.allowed.lock() {
                        map.entry(scope.to_string())
                            .or_default()
                            .push(format!("tool:{target}"));
                    }
                }
            }
            Ok(())
        }
    }
}

/// Which computer the model works on.
fn platform_note(os: &str) -> String {
    let (name, hint) = match os {
        "windows" => (
            "Windows",
            " Use Windows paths and Windows programs; Unix tools may be missing. Shell \
             built-ins and script wrappers (dir, type, copy, npm, npx) only start as \
             [\"cmd\", \"/c\", …]. Windows desktop programs can be built and started here.",
        ),
        "macos" => ("macOS", ""),
        "linux" => ("Linux", ""),
        other => (other, ""),
    };
    format!("This computer runs {name}; files and commands act on it directly.{hint}")
}

/// The system-section note for the Tools page's endpoint list. Names each
/// endpoint and its capability so the model never has to ask whether a local
/// server is reachable; the generate_image tool (when a ComfyUI endpoint is
/// present) is the only action surface, everything else stays informational.
fn local_tools_note(endpoints: Option<&[LocalToolEndpoint]>) -> Option<String> {
    let endpoints = endpoints?;
    if endpoints.is_empty() {
        return None;
    }
    let lines = endpoints
        .iter()
        .map(|e| {
            let capability = match e.flavor.as_str() {
                "comfyui" | "a1111" => "image generation",
                "imagination" => "video generation",
                _ => "text / chat models",
            };
            format!("- {} at {} ({capability})", e.name, e.base_url)
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!(
        "Local AI tools connected on this machine (the desktop reaches them \
         directly, no proxy needed):\n{lines}"
    ))
}

/// The save_attachment tool spec. An attached picture reaches the model as
/// an image and any other file as text or a note: no tool and no command can
/// work on the file itself until it lies in the project.
fn save_attachment_spec() -> ToolSpec {
    ToolSpec {
        name: "save_attachment".to_string(),
        description: "Save a file the user attached in this conversation (a picture, a \
                      spreadsheet, a document, any file) into the project, so that \
                      commands and other tools can work on it. Takes the newest attached \
                      file unless \"name\" picks another. The file must not exist yet."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Where to save it, relative to the project folder, with the file's own extension (for example data/sales.xlsx or assets/photo.png)" },
                "name": { "type": "string", "description": "File name of the attachment, when several files were attached" }
            },
            "required": ["path"]
        }),
    }
}

/// The newest file the user attached, or the newest of that name. Only
/// attachments that still carry their payload count.
fn attached_file<'a>(
    history: &'a [ChatMessage],
    name: Option<&str>,
) -> Result<&'a providers::Attachment, String> {
    let mut files = history
        .iter()
        .rev()
        .filter(|m| m.role == "user")
        .flat_map(|m| m.attachments.iter().flatten().rev())
        .filter(|a| a.data.is_some());
    match name {
        None => files
            .next()
            .ok_or_else(|| "no file is attached in this conversation".to_string()),
        Some(name) => {
            let all: Vec<_> = files.collect();
            all.iter().find(|a| a.name == name).copied().ok_or_else(|| {
                let names: Vec<&str> = all.iter().map(|a| a.name.as_str()).collect();
                format!(
                    "no attached file is named {name:?}; attached: {}",
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    }
                )
            })
        }
    }
}

/// The extensions a picture of this kind may be saved under: a file whose
/// name lies about its content breaks the tools that open it.
fn image_extensions(mime: &str) -> &'static [&'static str] {
    match mime {
        "image/png" => &["png"],
        "image/jpeg" => &["jpg", "jpeg"],
        "image/webp" => &["webp"],
        "image/gif" => &["gif"],
        _ => &[],
    }
}

/// One save_attachment call: asks like a write, then puts the attached
/// picture where the model named. Never over an existing file.
async fn save_attachment_approved(
    arguments: &str,
    history: &[ChatMessage],
    root: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(String, Option<changes::FileChange>), String> {
    use base64::Engine as _;
    let args: serde_json::Value = serde_json::from_str(arguments)
        .map_err(|e| format!("malformed tool call: invalid arguments: {e}"))?;
    let target = args
        .get("path")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing or invalid 'path' argument".to_string())?
        .to_string();
    let image = attached_file(
        history,
        args.get("name").and_then(serde_json::Value::as_str),
    )?;
    let path = file_tools::resolve_in_root(root, &target)?;
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();
    // A picture keeps the extension of its (re-encoded) type, any other file
    // its own: a file whose name lies about its content breaks the tools
    // that open it.
    let own = image
        .name
        .rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default();
    let allowed: Vec<String> = if image.kind == "image" {
        image_extensions(&image.mime)
            .iter()
            .map(|e| e.to_string())
            .collect()
    } else {
        vec![own]
    };
    if !allowed.contains(&extension) {
        return Err(match allowed.first().map(String::as_str) {
            None => format!("a picture of type {} cannot be saved", image.mime),
            Some("") => format!("{} has no extension: save it without one", image.name),
            Some(first) if image.kind == "image" => format!(
                "{} is {}: save it with the extension .{first}",
                image.name, image.mime
            ),
            Some(first) => format!("save {} with its extension .{first}", image.name),
        });
    }
    if path.exists() {
        return Err(format!("{target} exists already: choose another name"));
    }
    if let Ok(own) = journal::dir(&ctx.app)
        && in_own_data(&path, own.parent().unwrap_or(&own))
    {
        ctx.journal.decided("blocked");
        return Err("Norn Studio's own data cannot be changed by a tool call".to_string());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image.data.as_deref().unwrap_or_default())
        .map_err(|e| format!("the attachment cannot be read: {e}"))?;
    await_approval(
        ActionClass::Write,
        target.clone(),
        Vec::new(),
        None,
        root,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    // Looked at again: the card may have been open for a while.
    if path.exists() {
        return Err(format!("{target} exists already: choose another name"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, &bytes).map_err(|e| format!("cannot write {target}: {e}"))?;
    let shown = changes::shown_path(root, &path);
    let change = changes::FileChange {
        path: shown.clone(),
        full_path: crate::commands::fs::plain_path(&path),
        added: 0,
        removed: 0,
        backup: None,
    };
    Ok((
        format!("saved {} to {shown} ({} bytes)", image.name, bytes.len()),
        Some(change),
    ))
}

/// The save_generated tool spec. What generate_image and the ComfyUI
/// workflows make lies in Norn's own folder, which no command may touch:
/// this is the way into the project.
fn save_generated_spec() -> ToolSpec {
    ToolSpec {
        name: "save_generated".to_string(),
        description: "Copy a file that generate_image or a ComfyUI workflow made in this \
                      app into the project, so that it belongs to the project and other \
                      tools can work on it. Commands cannot reach the folder those files \
                      lie in; this tool can. The file must not exist yet."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "source": { "type": "string", "description": "The generated file, as the tool that made it reported it (its path or just its file name)" },
                "path": { "type": "string", "description": "Where to save it, relative to the project folder, with the file's own extension (for example assets/chestnut.png)" }
            },
            "required": ["source", "path"]
        }),
    }
}

/// The generated file the model names: only a file that lies directly in
/// the generated folder, whatever path was put in front of its name.
fn generated_source(dir: &std::path::Path, given: &str) -> Result<std::path::PathBuf, String> {
    let name = given
        .rsplit(['/', '\\'])
        .next()
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| "missing or invalid 'source' argument".to_string())?;
    let file = dir.join(name);
    let plain = file
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_file());
    if !plain {
        return Err(format!("no generated file is named {name}"));
    }
    Ok(file)
}

/// One save_generated call: asks like a write, then copies the generated
/// file where the model named. Never over an existing file.
async fn save_generated_approved(
    arguments: &str,
    root: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(String, Option<changes::FileChange>), String> {
    let args: serde_json::Value = serde_json::from_str(arguments)
        .map_err(|e| format!("malformed tool call: invalid arguments: {e}"))?;
    let text = |key: &str| {
        args.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("missing or invalid '{key}' argument"))
    };
    let (given, target) = (text("source")?, text("path")?);
    use tauri::Manager as _;
    let generated = ctx
        .app
        .path()
        .app_config_dir()
        .map_err(|e| format!("config dir unavailable: {e}"))?
        .join("generated");
    let source = generated_source(&generated, &given)?;
    let path = file_tools::resolve_in_root(root, &target)?;
    let extension = |p: &std::path::Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase)
            .unwrap_or_default()
    };
    // A file whose name lies about its content breaks the tools that open it.
    let own = extension(&source);
    if extension(&path) != own {
        return Err(if own.is_empty() {
            "the generated file has no extension: save it without one".to_string()
        } else {
            format!("save it with its extension .{own}")
        });
    }
    if path.exists() {
        return Err(format!("{target} exists already: choose another name"));
    }
    if let Ok(own) = journal::dir(&ctx.app)
        && in_own_data(&path, own.parent().unwrap_or(&own))
    {
        ctx.journal.decided("blocked");
        return Err("Norn Studio's own data cannot be changed by a tool call".to_string());
    }
    await_approval(
        ActionClass::Write,
        target.clone(),
        Vec::new(),
        None,
        root,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    // Looked at again: the card may have been open for a while.
    if path.exists() {
        return Err(format!("{target} exists already: choose another name"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let bytes = std::fs::copy(&source, &path).map_err(|e| format!("cannot write {target}: {e}"))?;
    let shown = changes::shown_path(root, &path);
    let change = changes::FileChange {
        path: shown.clone(),
        full_path: crate::commands::fs::plain_path(&path),
        added: 0,
        removed: 0,
        backup: None,
    };
    Ok((format!("saved to {shown} ({bytes} bytes)"), Some(change)))
}

/// The generate_image tool spec: one-shot text-to-image against the
/// registered ComfyUI endpoint. The model never sees the server's workflow
/// internals — the tool owns the graph, the polling and the local save.
fn generate_image_spec() -> ToolSpec {
    ToolSpec {
        name: "generate_image".to_string(),
        description: "Generate an image with the ComfyUI server connected on this \
                      machine (local network, no internet needed). Returns the local \
                      path of the saved image. Use for icons, concept art or any \
                      picture the task needs. Default: the server's installed \
                      checkpoint; name a supported diffusion model (ming/qwen \
                      for native-transparent RGBA artwork, plus z-image, \
                      flux3-klein and moss) via \"model\"."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "prompt": { "type": "string", "description": "What the image should show" },
                "negative_prompt": { "type": "string", "description": "What to keep out of the image" },
                "model": { "type": "string", "description": "Model file name from the server's list (checkpoint or a ming/qwen diffusion model); default is the server's first checkpoint" },
                "width": { "type": "integer", "description": "Pixels, 256-2048; default 1024" },
                "height": { "type": "integer", "description": "Pixels, 256-2048; default 1024" },
                "steps": { "type": "integer", "description": "Sampling steps, 1-100; default follows the model family" }
            },
            "required": ["prompt"]
        }),
    }
}

/// The ask_user tool spec: decision questions as option cards instead of
/// plain-text questions the user has to answer in a follow-up message.
/// The card mirrors a decision-dialog layout (title, question, radio rows
/// with one-line descriptions, free-text line), so the spec asks for the
/// pieces the card renders.
fn ask_user_spec() -> ToolSpec {
    ToolSpec {
        name: "ask_user".to_string(),
        description: "Ask the user a decision question and wait for the answer. Use it \
                      whenever you are unsure which of several approaches, names or \
                      values the user wants, instead of guessing or asking in plain \
                      text. Give two to four options; each option is a short label plus \
                      an optional one-line description. The user can pick one or type \
                      their own answer."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Short card header topic, two to five words"
                },
                "question": { "type": "string", "description": "The question, one sentence" },
                "options": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string", "description": "Short concrete option" },
                            "description": { "type": "string", "description": "One line explaining the option" }
                        },
                        "required": ["label"]
                    },
                    "description": "Two to four options"
                }
            },
            "required": ["question", "options"]
        }),
    }
}

#[derive(serde::Deserialize)]
struct AskUserOption {
    label: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(serde::Deserialize)]
struct AskUserArgs {
    #[serde(default)]
    title: Option<String>,
    question: String,
    options: Vec<AskUserOption>,
}

/// One ask_user call: the turn parks like an approval, the card offers the
/// options plus a free-text line, and the answer goes back to the model as
/// the tool result. There is no time limit; a card dropped unanswered yields
/// "no answer" instead of an error, so the model can proceed on its own
/// judgment.
async fn ask_user(
    arguments: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<String, String> {
    let args: AskUserArgs = serde_json::from_str(arguments).map_err(|e| {
        format!(
            "invalid ask_user arguments: {e} — expected a JSON object with \
             \"question\" (string) and \"options\" (array of at least two strings)"
        )
    })?;
    if args.options.len() < 2 {
        return Err("ask_user needs at least two options".to_string());
    }
    match park_question(
        args.title,
        args.question,
        args.options
            .iter()
            .map(|o| providers::QuestionOption {
                label: o.label.clone(),
                description: o.description.clone(),
            })
            .collect(),
        channel,
        ctx,
        emit,
    )
    .await?
    {
        Some(answer) => Ok(answer),
        None => Ok(
            "the question went unanswered; proceed with your best judgment and say so".to_string(),
        ),
    }
}

/// Park a question for the user and wait for the answer; the ask_user tool
/// and the stuck-turn escape both go through here. Returns None when the
/// wait ends without an answer (a cancelled turn).
async fn park_question(
    title: Option<String>,
    question: String,
    options: Vec<providers::QuestionOption>,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<Option<String>, String> {
    let id = format!(
        "{channel}:{}",
        ctx.approval_ids.fetch_add(1, Ordering::Relaxed)
    );
    let (tx, rx) = oneshot::channel();
    ctx.approvals
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?
        .insert(id.clone(), Parked::Question { tx });
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        t.status = TaskStatus::WaitingApproval;
        t.detail = question.clone();
    });
    emit(ChatEvent::QuestionRequest {
        id: id.clone(),
        title,
        question: question.clone(),
        options,
    });
    ctx.slot.release();
    let answer = match rx.await {
        Ok(text) => Some(text),
        Err(_) => {
            log::warn!("question {id}: sender dropped (turn cancelled?) — no answer");
            None
        }
    };
    if answer.is_some() {
        log::debug!("question {id}: answered");
    }
    if let Ok(mut map) = ctx.approvals.lock() {
        map.remove(&id);
    }
    ctx.agents.update(&ctx.app, &ctx.task_id, |t| {
        if t.status == TaskStatus::WaitingApproval {
            t.status = TaskStatus::Running;
        }
    });
    ctx.retake_slot().await;
    Ok(answer)
}

/// One run_command call: ask the user (unless this exact argv is already
/// allowed for the conversation), then run it.
async fn run_command_approved(
    arguments: &str,
    cwd: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<String, String> {
    // The prefix is the stuck detector's marker for a pre-execution
    // rejection (see the dispatch's malformed classification).
    let argv = exec::parse_argv(arguments).map_err(|e| format!("malformed tool call: {e}"))?;
    // Shown on the card as it runs.
    let argv = ssh_targets::without_prompt(argv);
    let target = argv.join(" ");
    await_approval(
        ActionClass::Command,
        target,
        argv.clone(),
        None,
        cwd,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    programs_after_command(scope, &argv, cwd);
    if let command_guard::Verdict::Project(files) =
        command_guard::classify(&argv, cwd, write_access::is_broad(cwd))
    {
        let base = file_backups::base_dir(&ctx.app)?;
        for file in files {
            file_backups::keep(&base, &file)?;
        }
    }
    exec::run_shown(
        &argv,
        cwd,
        exec::wants_background(arguments),
        ctx.command_confined,
    )
    .await
}

/// Whether `path` lies in `own`, however it is spelled: judged by the deepest
/// folder on the way that exists.
fn in_own_data(path: &std::path::Path, own: &std::path::Path) -> bool {
    let own = own.canonicalize().unwrap_or_else(|_| own.to_path_buf());
    path.ancestors()
        .find_map(|p| p.canonicalize().ok())
        .is_some_and(|real| real.starts_with(&own))
}

/// A tool of an MCP server: every call asks, unless the user said "always"
/// for this tool in this conversation.
async fn mcp_call(
    name: &str,
    arguments: &str,
    root: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<String, String> {
    let (target, args) = mcp::describe(name, arguments);
    await_approval(
        ActionClass::Tool,
        target,
        vec![args],
        None,
        root,
        scope,
        channel,
        ctx,
        emit,
    )
    .await?;
    mcp::call(name, arguments).await
}

/// A preview tool; another site asks the user first.
#[allow(clippy::too_many_arguments)]
async fn preview_call(
    name: &str,
    arguments: &str,
    root: &std::path::Path,
    vision: bool,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(String, Option<String>), String> {
    if let Some(url) = preview::approval_target(name, arguments, root)? {
        await_approval(
            ActionClass::Browse,
            url.clone(),
            Vec::new(),
            None,
            root,
            scope,
            channel,
            ctx,
            emit,
        )
        .await?;
        preview::allow(&url);
    }
    preview::execute(&ctx.app, name, arguments, root, vision).await
}

/// One write_file call (Phase 3a): ask the user (unless writes are already
/// allowed in this folder), keep the version it replaces, then write. Read-only file tools and
/// search skip this entirely.
async fn write_file_approved(
    name: &str,
    arguments: &str,
    root: &std::path::Path,
    scope: &str,
    channel: &str,
    ctx: &ApprovalCtx,
    emit: &(dyn Fn(ChatEvent) + Sync),
) -> Result<(String, Option<changes::FileChange>), String> {
    let args: serde_json::Value = serde_json::from_str(arguments)
        .map_err(|e| format!("malformed tool call: invalid arguments: {e}"))?;
    let target = args
        .get("path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("?")
        .to_string();
    // A call that cannot work needs no answer from the user.
    let (path, content) = file_tools::write_plan(name, arguments, root)?;
    // The journal, the grants and the backups are not the model's to change.
    if let Ok(own) = journal::dir(&ctx.app)
        && in_own_data(&path, own.parent().unwrap_or(&own))
    {
        ctx.journal.decided("blocked");
        return Err("Norn Studio's own data cannot be changed by a tool call".to_string());
    }
    // A new file in the project is part of the work asked for: nothing is
    // overwritten, so it needs no card. Files that run or configure code
    // (scripts, build and tool configs, dotfiles, .git, .vscode, …) still
    // ask, new or not, and so does a folder too broad to be a project.
    let fresh = new_file_free(&path, root, &target);
    if fresh {
        ctx.journal.decided("new");
        log::debug!("approval skipped for {target} (new file)");
    } else {
        let before = std::fs::read(&path).unwrap_or_default();
        let diff = changes::diff(&before, content.as_bytes())?;
        await_approval(
            ActionClass::Write,
            target.clone(),
            Vec::new(),
            Some(diff),
            root,
            scope,
            channel,
            ctx,
            emit,
        )
        .await?;
    }
    // Planned again: the file may have changed while the card was open.
    let (mut path, mut content) = file_tools::write_plan(name, arguments, root)?;
    if fresh && !is_absent(&path) {
        // Appeared meanwhile (another turn): now it is an overwrite.
        let before = std::fs::read(&path).unwrap_or_default();
        let diff = changes::diff(&before, content.as_bytes())?;
        await_approval(
            ActionClass::Write,
            target,
            Vec::new(),
            Some(diff),
            root,
            scope,
            channel,
            ctx,
            emit,
        )
        .await?;
        (path, content) = file_tools::write_plan(name, arguments, root)?;
    }
    let is_new = !path.exists();
    let before = std::fs::read(&path).unwrap_or_default();
    let backup = file_backups::save(
        &file_backups::base_dir(&ctx.app)?,
        &path,
        content.as_bytes(),
    )?;
    let text = file_tools::execute(name, arguments, root)?;
    program_written(scope, &path);
    let diff = changes::diff(&before, content.as_bytes())?;
    let change = (is_new || backup.is_some()).then(|| changes::FileChange {
        path: changes::shown_path(root, &path),
        full_path: crate::commands::fs::plain_path(&path),
        added: diff.added,
        removed: diff.removed,
        backup,
    });
    Ok((text, change))
}

/// Nothing at this path, not even a dangling link.
fn is_absent(path: &std::path::Path) -> bool {
    path.symlink_metadata().is_err()
}

/// A write that creates a plain file in a project folder: no card needed.
fn new_file_free(path: &std::path::Path, root: &std::path::Path, rel: &str) -> bool {
    is_absent(path) && write_access::can_grant(root, rel)
}

/// What a turn in plan mode is told.
const PLAN_MODE_NOTE: &str = "Plan mode is on: this turn plans, it does not do. Look at what      you need with the tools you have (reading, searching, the web), ask when a decision is      the user's, then answer with the plan: numbered steps, for each the files it touches,      and how the result will be checked. You cannot change a file or run a command in this      mode, so do not say you did. The user starts the work by leaving plan mode.";

/// The tools a turn in plan mode keeps: the ones that only look, the
/// question to the user and the step list. Everything else — also every tool of an MCP server,
/// whose effects nobody here knows — is neither offered nor run.
fn plan_mode_allows(tool: &str) -> bool {
    matches!(
        tool,
        "read_file"
            | "list_dir"
            | "search"
            | "web_search"
            | "web_fetch"
            | "ask_user"
            | "update_plan"
    )
}

#[cfg(test)]
mod plan_mode_tests {
    use super::plan_mode_allows;

    #[test]
    fn plan_mode_keeps_the_tools_that_only_look() {
        for tool in [
            "read_file",
            "list_dir",
            "search",
            "web_search",
            "web_fetch",
            "ask_user",
            "update_plan",
        ] {
            assert!(plan_mode_allows(tool), "{tool}");
        }
        for tool in [
            "write_file",
            "edit_file",
            "run_command",
            "command_output",
            "stop_command",
            "preview_open",
            "preview_act",
            "memory_note",
            "generate_image",
            "save_attachment",
            "mcp__server__anything",
            "",
        ] {
            assert!(!plan_mode_allows(tool), "{tool}");
        }
    }
}
/// What a turn with confined commands is told.
const CONFINED_NOTE: &str = "Commands run confined in this chat: a command can read files and \
     reach the network, but the operating system refuses it every write — no new file, no \
     change, no build output, no install, anywhere. \"Access denied\" from a command is \
     this rule, not a fault to work around. Change files with the file tools. When a step \
     needs a command that writes (a build, a test run that writes, an install), say so and \
     ask the user to switch the command mode; do not try other ways.";

/// The same, where the user opened the project folder to confined commands.
const CONFINED_PROJECT_NOTE: &str = "Commands run confined in this chat: a command can read \
     files and reach the network, and it can create and change files inside the project \
     folder — builds, tests and installs into the project work. The operating system refuses \
     it every write outside the project folder. \"Access denied\" from a command is this \
     rule, not a fault to work around: keep what a command writes inside the project, or say \
     what needs to be written elsewhere and ask the user; do not try other ways.";

#[cfg(test)]
mod new_file_tests {
    use super::new_file_free;

    #[test]
    fn only_new_plain_files_of_a_project_skip_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/old.rs"), "x").unwrap();
        let free = |rel: &str| new_file_free(&root.join(rel), &root, rel);
        assert!(free("src/new.rs"));
        assert!(free("docs/neu/readme.md"));
        // Overwriting asks.
        assert!(!free("src/old.rs"));
        // New, but it runs or configures code.
        for rel in [
            "package.json",
            "build.rs",
            "run.ps1",
            "start.bat",
            ".env",
            ".vscode/tasks.json",
            ".git/hooks/pre-commit",
            "vite.config.ts",
            "src/a.rs:stream",
        ] {
            assert!(!free(rel), "{rel}");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_call_cut_off_at_the_limit_ends_the_turn_at_once() {
        use super::{CUT_OFF, CUT_OFF_CALL, cut_off_failure};
        assert_eq!(cut_off_failure(true, true, true), Some(CUT_OFF_CALL));
        assert_eq!(cut_off_failure(true, false, false), Some(CUT_OFF));
        // Whole calls still run; a reply under the limit never fails here.
        assert_eq!(cut_off_failure(true, true, false), None);
        assert_eq!(cut_off_failure(false, true, true), None);
    }

    use super::{
        IMAGE_TOKEN_ESTIMATE, SYSTEM_MARKER_RESERVE, SlotLease, anchored_estimate, attached_file,
        cap_system_section, claims_work, enforced_estimate, estimate_history_tokens,
        generated_source, image_extensions, is_refusal, midturn_clear, midturn_modes, modes_now,
        result_print, take_slot,
    };
    use crate::providers::{Attachment, ChatMessage};

    fn msg(role: &str, content: &str, attachments: Option<Vec<Attachment>>) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            attachments,
        }
    }

    fn att(kind: &str, mime: &str, data: Option<&str>) -> Attachment {
        Attachment {
            kind: kind.to_string(),
            name: "f".to_string(),
            mime: mime.to_string(),
            data: data.map(|s| s.to_string()),
        }
    }

    /// A turn beyond the share does not get a slot until one is given back.
    #[test]
    fn a_slot_is_taken_only_while_the_share_has_one_free() {
        let inflight = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        assert!(take_slot(&inflight, "p", Some(1)));
        assert!(!take_slot(&inflight, "p", Some(1)));
        // Another provider has its own share; no cap means no limit.
        assert!(take_slot(&inflight, "q", Some(1)));
        assert!(take_slot(&inflight, "free", None));
        assert!(take_slot(&inflight, "free", None));
        // Dropping a lease that holds the slot gives it back.
        let lease = SlotLease {
            inflight: inflight.clone(),
            provider_id: "p".to_string(),
            cap: Some(1),
            held: std::sync::atomic::AtomicBool::new(true),
        };
        drop(lease);
        assert!(take_slot(&inflight, "p", Some(1)));
    }

    /// A turn parked on a card gives its slot to the next one and takes one
    /// again afterwards; giving back twice must not free someone else's slot.
    #[test]
    fn a_parked_turn_lends_its_slot() {
        let inflight = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
        let lease = |inflight: &std::sync::Arc<_>| SlotLease {
            inflight: std::sync::Arc::clone(inflight),
            provider_id: "p".to_string(),
            cap: Some(1),
            held: std::sync::atomic::AtomicBool::new(false),
        };
        let (a, b) = (lease(&inflight), lease(&inflight));
        assert!(a.try_take());
        // Holding one already: no second booking.
        assert!(a.try_take());
        assert!(!b.try_take());
        a.release();
        assert!(b.try_take());
        a.release();
        assert!(!a.try_take());
        drop(b);
        assert!(a.try_take());
        assert_eq!(inflight.lock().unwrap().get("p"), Some(&1));
    }

    #[test]
    fn a_denied_or_refused_call_is_not_a_failure_to_fix() {
        assert!(is_refusal("the user denied this command"));
        assert!(is_refusal(
            "the user denied this write and says: not that file"
        ));
        assert!(is_refusal(
            "Norn Studio blocked this command because it is not allowed"
        ));
        assert!(is_refusal(
            "Norn Studio did not run this command: it hands code over inline"
        ));
        assert!(!is_refusal("command exited with code 1"));
        assert!(!is_refusal("malformed tool call: invalid arguments"));
    }

    /// A result that changes behind the display cut is progress.
    #[test]
    fn a_result_is_compared_as_a_whole() {
        let head = "x".repeat(400);
        assert_eq!(result_print(&head), result_print(&head));
        assert_ne!(
            result_print(&format!("{head}a")),
            result_print(&format!("{head}b"))
        );
    }

    /// The picture to save: the newest one that still has its payload, or
    /// the one the model names.
    #[test]
    fn a_mode_switched_in_a_running_turn_holds_until_it_ends() {
        let channel = "modes-test-channel";
        assert_eq!(modes_now(channel, (false, false)), (false, false));
        midturn_modes(channel, true, true);
        assert_eq!(modes_now(channel, (false, false)), (true, true));
        // Switched back counts as well.
        midturn_modes(channel, false, true);
        assert_eq!(modes_now(channel, (true, true)), (false, true));
        midturn_clear(channel);
        assert_eq!(modes_now(channel, (true, false)), (true, false));
    }

    /// Only a file that lies directly in the generated folder is taken,
    /// whatever path stands in front of its name.
    #[test]
    fn a_generated_file_is_found_by_its_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let generated = dir.path().join("generated");
        std::fs::create_dir(&generated).unwrap();
        std::fs::write(generated.join("1-nut.png"), b"png").unwrap();
        std::fs::write(dir.path().join("secret.txt"), b"x").unwrap();
        std::fs::create_dir(generated.join("sub")).unwrap();
        let found = generated.join("1-nut.png");
        assert_eq!(generated_source(&generated, "1-nut.png").unwrap(), found);
        // The path a tool reported, of either kind of separator.
        for given in ["C:\\app\\generated\\1-nut.png", "/cfg/generated/1-nut.png"] {
            assert_eq!(generated_source(&generated, given).unwrap(), found);
        }
        // Nothing outside the folder, no folder, no missing file.
        for given in ["../secret.txt", "..", "sub", "gone.png", ""] {
            assert!(generated_source(&generated, given).is_err(), "{given}");
        }
    }

    #[test]
    fn the_attached_picture_is_the_newest_or_the_named_one() {
        let named = |name: &str, mime: &str, data: Option<&str>| Attachment {
            name: name.to_string(),
            ..att("image", mime, data)
        };
        let history = [
            msg(
                "user",
                "two",
                Some(vec![
                    named("a.png", "image/png", Some("aGk=")),
                    named("notes.txt", "text/plain", Some("aGk=")),
                    named("b.jpg", "image/jpeg", Some("aGk=")),
                ]),
            ),
            msg("assistant", "seen", None),
            msg(
                "user",
                "gone",
                Some(vec![named("old.png", "image/png", None)]),
            ),
        ];
        assert_eq!(attached_file(&history, None).unwrap().name, "b.jpg");
        assert_eq!(
            attached_file(&history, Some("a.png")).unwrap().name,
            "a.png"
        );
        let err = attached_file(&history, Some("old.png")).unwrap_err();
        assert!(err.contains("b.jpg") && err.contains("a.png"), "{err}");
        // Any file counts, not only pictures.
        assert_eq!(
            attached_file(&history, Some("notes.txt")).unwrap().name,
            "notes.txt"
        );
        assert!(attached_file(&[msg("user", "plain", None)], None).is_err());
    }

    #[test]
    fn a_picture_keeps_the_extension_of_its_kind() {
        assert_eq!(image_extensions("image/png"), ["png"]);
        assert_eq!(image_extensions("image/jpeg"), ["jpg", "jpeg"]);
        assert!(image_extensions("image/svg+xml").is_empty());
    }

    #[test]
    fn only_an_answer_that_reports_work_is_held_without_tools() {
        assert!(claims_work("Let me inspect the file. Found it: line 3."));
        assert!(claims_work(
            "Ich habe die Datei geprüft und den Fehler behoben."
        ));
        assert!(!claims_work(
            "Freut mich! Sag Bescheid, wenn du noch etwas brauchst."
        ));
        assert!(!claims_work(
            "Rust's borrow checker enforces one writer or many readers."
        ));
        // The same words in a plain explanation report no work.
        assert!(!claims_work("Die Datei wird beim Start erstellt."));
        assert!(!claims_work(
            "Der Wert wird geprüft, bevor der Dienst gestartet wird."
        ));
        assert!(!claims_work("The signature is verified on every request."));
        assert!(!claims_work("Let me know if you need anything else."));
        assert!(!claims_work("The wifi ran out of range."));
        assert!(claims_work("Den Fehler habe ich gefunden."));
        assert!(claims_work("I've verified the build."));
    }

    /// Phase 3b: attachments ride the wire, so they ride the estimate —
    /// images flat, file payloads by their base64 length, placeholder chips
    /// (no payload) never counted.
    #[test]
    fn estimate_counts_attachment_payloads() {
        let plain = msg("user", &"a".repeat(400), None);
        assert_eq!(estimate_history_tokens(&[plain], None), 100);

        let image = msg(
            "user",
            "",
            Some(vec![att("image", "image/jpeg", Some("Zm9v"))]),
        );
        assert_eq!(
            estimate_history_tokens(&[image], None),
            IMAGE_TOKEN_ESTIMATE
        );

        // A payload-less chip is not on the wire: it must not count.
        let chip = msg("user", "", Some(vec![att("image", "image/jpeg", None)]));
        assert_eq!(estimate_history_tokens(&[chip], None), 0);

        // A file counts as the text the model reads, not its base64.
        let text = att("file", "text/plain", Some(&"Y".repeat(400)));
        let rendered = crate::providers::attachment_text::attachment_text(&text)
            .chars()
            .count() as u64;
        let file = msg("user", &"a".repeat(400), Some(vec![text]));
        assert_eq!(estimate_history_tokens(&[file], None), (400 + rendered) / 4);

        // Images and files add up across messages.
        let both = msg(
            "user",
            "",
            Some(vec![
                att("image", "image/png", Some("Zm9v")),
                att("file", "application/pdf", Some(&"Y".repeat(400))),
            ]),
        );
        assert_eq!(
            estimate_history_tokens(&[both], None),
            IMAGE_TOKEN_ESTIMATE + 100
        );
    }

    /// Turn fidelity (2026-12-13): the real input-token count anchors the
    /// estimate and the chars/4 growth rides on top — in BOTH directions.
    #[test]
    fn anchored_estimate_tracks_real_usage_plus_growth() {
        // No usage yet: the raw chars/4 guess stands.
        assert_eq!(anchored_estimate(500, None), 500);
        // Dense content: the guess (500) over-counted the real (400); the
        // anchor pulls it DOWN and only the growth since adds back.
        assert_eq!(anchored_estimate(700, Some((400, 500))), 600);
        // Growth never goes negative: the current guess below the anchored
        // round's estimate saturates to the real count alone.
        assert_eq!(anchored_estimate(300, Some((400, 500))), 400);
        // Sparse content: the guess (500) under-counted the real (600); the
        // anchor lifts it up (the old one-way correction could only lift).
        assert_eq!(anchored_estimate(500, Some((600, 500))), 600);
    }

    /// Phase 3a: the system section is capped at a quarter of the resolved
    /// window, cutting at a line boundary, and the truncation is VISIBLE to
    /// the model (an explicit marker with the omitted character count). The
    /// marker is charged against the cap: head + marker stay inside the
    /// budget.
    #[test]
    fn system_section_cap_truncates_visibly() {
        // Unknown window: untouched.
        let s = "x".repeat(1000);
        assert_eq!(cap_system_section(s.clone(), None), s);

        // Fits the cap exactly: untouched (1000 tokens → 1000 chars, 25% × 4).
        let big = cap_system_section("y".repeat(1000), Some(1000));
        assert_eq!(big.chars().count(), 1000);

        // Realistic small window: 2048 tokens → 2048 chars. A 3080-char
        // section overflows; cut at the last line end within the head
        // budget (cap − marker reserve), tail dropped, marker visible.
        let section: String = (0..220).map(|i| format!("rule line {i:03}\n")).collect();
        assert_eq!(section.chars().count(), 3080);
        let capped = cap_system_section(section.clone(), Some(2048));
        assert!(
            capped.chars().count() <= 2048,
            "cap overshoot: {}",
            capped.chars().count()
        );
        assert!(!capped.contains("rule line 219"), "{capped}");
        let head = capped
            .split("\n\n[System section truncated")
            .next()
            .unwrap();
        assert!(
            section.starts_with(head),
            "head is not a prefix of the section"
        );
        let omitted = section.chars().count() - head.chars().count();
        assert!(
            capped.contains(&format!("truncated: {omitted} characters omitted")),
            "{capped}"
        );
        assert!(capped.contains("2048-token context window"), "{capped}");
    }

    /// The cap never fabricates a cut inside the allowed budget, and a section
    /// with no line breaks still cuts at a char boundary (no panic on a
    /// multi-byte char at the cut).
    #[test]
    fn system_section_cap_handles_char_boundaries() {
        let section = "ä".repeat(3000); // multi-byte chars, no line breaks
        let capped = cap_system_section(section, Some(2048));
        let head = capped
            .split("\n\n[System section truncated")
            .next()
            .unwrap();
        // No line end to prefer: the cut lands exactly on the head budget
        // (cap − marker reserve), on a char boundary.
        assert_eq!(head.chars().count(), 2048 - SYSTEM_MARKER_RESERVE);
        assert!(head.chars().all(|c| c == 'ä'));
        assert!(capped.chars().count() <= 2048);
    }

    /// The line-boundary preference never guts the head: a section whose only
    /// newline sits near the start (a short header over one long line) keeps
    /// the budget cut — dropping material that fit would misreport which
    /// priority was cut.
    #[test]
    fn system_section_cap_does_not_gut_the_head() {
        let section = format!("x\n{}", "y".repeat(3000));
        let capped = cap_system_section(section, Some(2048));
        let head = capped
            .split("\n\n[System section truncated")
            .next()
            .unwrap();
        // The early newline would cut the head to 1 char; the budget cut
        // (cap − marker reserve) wins instead.
        assert_eq!(head.chars().count(), 2048 - SYSTEM_MARKER_RESERVE);
        assert!(head.starts_with("x\n"), "{head}");
        assert!(capped.chars().count() <= 2048);
    }

    /// A server that under-counts or truncates the prompt must not let the
    /// pause guard slip under the raw payload estimate: the anchored value
    /// is floored by it (user report 2026-12-16).
    #[test]
    fn the_anchored_estimate_never_dips_below_the_raw_payload() {
        // Server reported 100 real tokens for a round the raw estimate put
        // at 1000; the payload has since grown 200 → anchored 300 vs raw 1200.
        assert_eq!(anchored_estimate(1200, Some((100, 1000))), 300);
        assert_eq!(enforced_estimate(1200, Some((100, 1000))), 1200);
        // A healthy anchor stays authoritative when it sits above the raw.
        assert_eq!(enforced_estimate(1500, Some((2000, 1000))), 2500);
        // No anchor: the raw estimate stands.
        assert_eq!(enforced_estimate(1200, None), 1200);
    }
}

#[cfg(test)]
mod new_program_tests {
    use super::{new_programs_named, program_written, programs_after_command};
    use std::path::Path;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_program_the_conversation_made_asks_until_it_was_let_run() {
        let cwd = Path::new("D:/Work/NewProgramTest");
        let scope = "new-program-test-a";
        let load = argv(&["cmd", "/c", "curl -s https://example.com/x.bin > a.exe"]);
        let run = argv(&["cmd", "/c", "start /b a.exe"]);
        assert!(new_programs_named(scope, &run, cwd).is_empty());
        programs_after_command(scope, &load, cwd);
        assert_eq!(new_programs_named(scope, &run, cwd).len(), 1);
        // Another conversation knows nothing of it.
        assert!(new_programs_named("new-program-test-other", &run, cwd).is_empty());
        // Let run once: known from now on.
        programs_after_command(scope, &run, cwd);
        assert!(new_programs_named(scope, &run, cwd).is_empty());
        // Loaded again: new again.
        programs_after_command(scope, &load, cwd);
        assert_eq!(new_programs_named(scope, &run, cwd).len(), 1);
    }

    #[test]
    fn a_script_a_file_tool_wrote_is_a_new_program() {
        let cwd = Path::new("D:/Work/NewProgramTest");
        let scope = "new-program-test-b";
        program_written(scope, Path::new("D:\\Work\\NewProgramTest\\tools\\go.bat"));
        program_written(scope, Path::new("D:\\Work\\NewProgramTest\\notes.txt"));
        assert_eq!(
            new_programs_named(scope, &argv(&["cmd", "/c", "tools\\go.bat"]), cwd).len(),
            1
        );
        assert!(new_programs_named(scope, &argv(&["cmd", "/c", "type notes.txt"]), cwd).is_empty());
    }
}
