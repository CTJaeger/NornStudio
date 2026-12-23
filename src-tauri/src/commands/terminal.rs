//! The terminal panel: the commands the model runs, with their output while
//! they run, and a way to end them.
//!
//! Nothing here is ever written to disk: the list and the output live in
//! memory and are gone when the app closes (user ask 2026-12-11).

use std::sync::{LazyLock, Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// Output kept per command for the panel and for command_output.
const MAX_KEPT_CHARS: usize = 256 * 1024;
/// Finished commands kept in the list.
const MAX_FINISHED: usize = 20;
/// What command_output returns at most.
const MAX_TOOL_CHARS: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Exited,
    Stopped,
}

#[derive(Debug, Clone, Serialize)]
pub struct Info {
    pub id: u64,
    pub title: String,
    pub cwd: String,
    pub status: Status,
    pub code: Option<i32>,
    pub started_ms: u64,
}

struct Entry {
    info: Info,
    out: String,
    /// A `\r` without `\n`: the next text overwrites the line.
    cr: bool,
    /// Half a character or half an escape code at the end of the last chunk.
    pending: Vec<u8>,
    stop: Option<oneshot::Sender<()>>,
    ended_ms: Option<u64>,
    /// The user closed it while it still ran: it is hidden, and gone once it
    /// has ended.
    closing: bool,
}

static ENTRIES: LazyLock<Mutex<Vec<Entry>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT_ID: LazyLock<Mutex<u64>> = LazyLock::new(|| Mutex::new(1));
static APP: OnceLock<AppHandle> = OnceLock::new();

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

fn changed() {
    if let Some(app) = APP.get() {
        let _ = app.emit("terminal://changed", list());
    }
}

#[derive(Clone, Serialize)]
struct Output<'a> {
    id: u64,
    text: &'a str,
    /// The text replaces the panel's last line.
    reset_line: bool,
}

/// A command shown in the panel. Dropping it without `finish` marks it as
/// ended, so a cancelled turn leaves no "running" ghost.
pub struct Handle {
    id: u64,
    done: bool,
}

/// Puts a command in the panel. The receiver fires when the user stops it.
pub fn open(title: String, cwd: String) -> (Handle, oneshot::Receiver<()>) {
    let (tx, rx) = oneshot::channel();
    let id = {
        let mut next = NEXT_ID.lock().unwrap_or_else(|e| e.into_inner());
        let id = *next;
        *next += 1;
        id
    };
    if let Ok(mut entries) = ENTRIES.lock() {
        let finished = entries
            .iter()
            .filter(|e| e.info.status != Status::Running)
            .count();
        if finished >= MAX_FINISHED
            && let Some(at) = entries
                .iter()
                .position(|e| e.info.status != Status::Running)
        {
            entries.remove(at);
        }
        entries.push(Entry {
            info: Info {
                id,
                title,
                cwd,
                status: Status::Running,
                code: None,
                started_ms: now_ms(),
            },
            out: String::new(),
            cr: false,
            pending: Vec::new(),
            stop: Some(tx),
            ended_ms: None,
            closing: false,
        });
    }
    changed();
    (Handle { id, done: false }, rx)
}

/// A command that could not be started at all: listed as ended, with the
/// reason as its output.
pub fn failed(title: String, cwd: String, reason: &str) {
    let (handle, _stop) = open(title, cwd);
    push(handle.id(), reason.as_bytes());
    handle.finish(Status::Exited, None);
}

impl Handle {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Appends raw output bytes.
    #[cfg(test)]
    pub fn push(&self, bytes: &[u8]) {
        push(self.id, bytes);
    }

    pub fn finish(mut self, status: Status, code: Option<i32>) {
        self.done = true;
        finish(self.id, status, code);
    }

    /// The program stays open after the command returned: the panel keeps
    /// it as running until `finish_id`.
    pub fn detach(mut self) -> u64 {
        self.done = true;
        self.id
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.done {
            finish(self.id, Status::Stopped, None);
        }
    }
}

pub fn push(id: u64, bytes: &[u8]) {
    let mut emitted = None;
    if let Ok(mut entries) = ENTRIES.lock()
        && let Some(entry) = entries.iter_mut().find(|e| e.info.id == id)
    {
        let mut all = std::mem::take(&mut entry.pending);
        all.extend_from_slice(bytes);
        // Keep half a UTF-8 character for the next chunk.
        let cut = match std::str::from_utf8(&all) {
            Ok(_) => all.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => all.len(),
        };
        // The same for half an escape code: its start alone is no code to
        // `clean`, and its end would stand in the output as text.
        let cut = cut - held_escape(&all[..cut]);
        entry.pending = all.split_off(cut);
        let text = clean(&crate::commands::exec::decode(&all));
        let mut reset = false;
        let mut added = String::new();
        for ch in text.chars() {
            if entry.cr && ch != '\n' {
                let start = entry.out.rfind('\n').map_or(0, |p| p + 1);
                entry.out.truncate(start);
                if let Some(p) = added.rfind('\n') {
                    added.truncate(p + 1);
                } else {
                    added.clear();
                    reset = true;
                }
            }
            entry.cr = ch == '\r';
            if ch != '\r' {
                entry.out.push(ch);
                added.push(ch);
            }
        }
        if entry.out.len() > MAX_KEPT_CHARS {
            let over = entry.out.len() - MAX_KEPT_CHARS;
            let at = entry.out[over..].find('\n').map_or(over, |p| over + p + 1);
            let at = entry.out.ceil_char_boundary(at);
            entry.out.drain(..at);
        }
        if (!added.is_empty() || reset) && !entry.closing {
            emitted = Some((added, reset));
        }
    }
    if let (Some((text, reset_line)), Some(app)) = (emitted, APP.get()) {
        let _ = app.emit(
            "terminal://output",
            Output {
                id,
                text: &text,
                reset_line,
            },
        );
    }
}

pub fn finish(id: u64, status: Status, code: Option<i32>) {
    if let Ok(mut entries) = ENTRIES.lock() {
        if let Some(entry) = entries.iter_mut().find(|e| e.info.id == id)
            && entry.info.status == Status::Running
        {
            entry.info.status = status;
            entry.info.code = code;
            entry.stop = None;
            entry.ended_ms = Some(now_ms());
        }
        drop_closed(&mut entries);
    }
    changed();
}

/// Takes what the user closed off the list, once it has ended.
fn drop_closed(entries: &mut Vec<Entry>) {
    entries.retain(|e| !e.closing || e.info.status == Status::Running);
}

/// How many bytes at the end are the start of an escape code whose rest has
/// not come yet.
fn held_escape(bytes: &[u8]) -> usize {
    /// A code longer than this is none: the text is shown as it is.
    const MAX_HELD: usize = 256;
    let Some(at) = bytes.iter().rposition(|&b| b == 0x1b) else {
        return 0;
    };
    let tail = &bytes[at..];
    let open = match tail.get(1) {
        None => true,
        // Parameters so far, the letter that ends the code still to come.
        Some(b'[') => tail[2..].iter().all(|b| (0x20..=0x3f).contains(b)),
        // Runs to a bell or to `ESC \`, whose ESC would be the last one.
        Some(b']') => !tail[2..].contains(&0x07),
        Some(_) => false,
    };
    if open && tail.len() <= MAX_HELD {
        tail.len()
    } else {
        0
    }
}

/// Colour codes and cursor moves mean nothing in the panel.
fn clean(text: &str) -> String {
    static ESCAPES: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])")
            .expect("static pattern")
    });
    ESCAPES
        .replace_all(text, "")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect()
}

pub fn list() -> Vec<Info> {
    ENTRIES
        .lock()
        .map(|entries| {
            entries
                .iter()
                .filter(|e| !e.closing)
                .map(|e| e.info.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Ends a running command; false when it was not running.
pub fn stop(id: u64) -> bool {
    let tx = ENTRIES.lock().ok().and_then(|mut entries| {
        entries
            .iter_mut()
            .find(|e| e.info.id == id)
            .and_then(|e| e.stop.take())
    });
    tx.is_some_and(|tx| tx.send(()).is_ok())
}

/// For the model: status and the end of the output.
pub fn read_for_model(id: u64) -> Result<String, String> {
    let entries = ENTRIES
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?;
    let entry = entries
        .iter()
        .find(|e| e.info.id == id)
        .ok_or_else(|| format!("there is no command {id} in the terminal"))?;
    let ran = entry
        .ended_ms
        .unwrap_or_else(now_ms)
        .saturating_sub(entry.info.started_ms)
        / 1000;
    let state = match (entry.info.status, entry.info.code) {
        (Status::Running, _) => format!("still running after {ran}s"),
        (Status::Exited, Some(code)) => format!("ended with exit code {code} after {ran}s"),
        (Status::Exited, None) => format!("ended after {ran}s"),
        (Status::Stopped, _) => format!("was stopped after {ran}s"),
    };
    let out = &entry.out;
    let tail = if out.len() > MAX_TOOL_CHARS {
        let from = out.ceil_char_boundary(out.len() - MAX_TOOL_CHARS);
        format!("[… earlier output left out …]\n{}", &out[from..])
    } else {
        out.clone()
    };
    Ok(format!(
        "command {id} `{}` {state}\noutput:\n{tail}",
        entry.info.title
    ))
}

#[tauri::command]
pub fn terminal_list() -> Vec<Info> {
    list()
}

#[tauri::command]
pub fn terminal_output(id: u64) -> String {
    ENTRIES
        .lock()
        .ok()
        .and_then(|entries| {
            entries
                .iter()
                .find(|e| e.info.id == id)
                .map(|e| e.out.clone())
        })
        .unwrap_or_default()
}

#[tauri::command]
pub fn terminal_stop(id: u64) {
    stop(id);
}

/// Takes a command off the list; a running one is stopped first. That one
/// is still running when this returns: it is hidden at once and leaves the
/// list when it has ended, instead of coming back as "stopped" with the
/// output the panel has already thrown away.
#[tauri::command]
pub fn terminal_close(id: u64) {
    stop(id);
    if let Ok(mut entries) = ENTRIES.lock() {
        if let Some(entry) = entries.iter_mut().find(|e| e.info.id == id) {
            entry.closing = true;
        }
        drop_closed(&mut entries);
    }
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(id: u64) -> String {
        terminal_output(id)
    }

    #[test]
    fn the_panel_keeps_text_without_codes_and_progress_lines() {
        let (handle, _stop) = open("t".into(), ".".into());
        handle.push(b"\x1b[32mgr\xc3");
        handle.push(b"\xbcn\x1b[0m\n10%\r20%\r");
        handle.push(b"100%\r\nfertig\n");
        assert_eq!(output(handle.id()), "grün\n100%\nfertig\n");
        let id = handle.id();
        handle.finish(Status::Exited, Some(0));
        assert!(read_for_model(id).unwrap().contains("exit code 0"));
        assert!(!stop(id));
    }

    #[test]
    fn a_colour_code_cut_in_two_leaves_no_rest() {
        let (handle, _stop) = open("t".into(), ".".into());
        handle.push(b"a\x1b[3");
        handle.push(b"2mb\x1b");
        handle.push(b"[0m\x1b]0;title");
        handle.push(b"\x07c\n");
        assert_eq!(output(handle.id()), "abc\n");
        // No code after all: nothing is held back for good.
        handle.push(b"1 \x1b[");
        handle.push(b"\n2 x\n");
        assert!(output(handle.id()).ends_with("2 x\n"));
        assert_eq!(held_escape(b"plain"), 0);
        assert_eq!(held_escape(b"x\x1b[32mdone"), 0);
    }

    #[test]
    fn a_closed_command_leaves_the_list_also_while_it_runs() {
        let (handle, mut rx) = open("t".into(), ".".into());
        let id = handle.id();
        terminal_close(id);
        // Stopped, hidden at once, and still there for its own end.
        assert!(rx.try_recv().is_ok());
        assert!(!list().iter().any(|i| i.id == id));
        assert!(read_for_model(id).is_ok());
        handle.finish(Status::Stopped, None);
        assert!(read_for_model(id).is_err());
        // A finished one goes at once.
        let (handle, _stop) = open("t".into(), ".".into());
        let id = handle.id();
        handle.finish(Status::Exited, Some(0));
        terminal_close(id);
        assert!(read_for_model(id).is_err());
    }

    #[test]
    fn a_command_that_never_started_shows_why() {
        failed("nope".into(), ".".into(), "could not start `nope`");
        let info = list()
            .into_iter()
            .rev()
            .find(|i| i.title == "nope")
            .unwrap();
        assert_eq!(info.status, Status::Exited);
        assert_eq!(output(info.id), "could not start `nope`");
        assert!(read_for_model(info.id).unwrap().contains("ended after"));
    }

    #[test]
    fn a_stop_reaches_the_command_and_a_drop_ends_it() {
        let (handle, mut rx) = open("t".into(), ".".into());
        let id = handle.id();
        assert!(stop(id));
        assert!(rx.try_recv().is_ok());
        drop(handle);
        let info = list().into_iter().find(|i| i.id == id).unwrap();
        assert_eq!(info.status, Status::Stopped);
    }
}
