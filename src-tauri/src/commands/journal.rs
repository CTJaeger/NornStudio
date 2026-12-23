//! The journal: every tool call the model made on this computer, who allowed
//! it and how it ended. One JSON line per event, one file per month in the
//! config dir. A call writes its line before it runs, so it is on record even
//! when the app dies halfway; the outcome follows under the same id.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

const MAX_TARGET_CHARS: usize = 4000;
const MAX_DETAIL_CHARS: usize = 300;
/// One file per month: the journal goes back a year.
const MAX_FILES: usize = 13;
/// The most calls one read hands out, whatever the caller asks for.
const MAX_READ: usize = 5000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub at_ms: u64,
    /// Conversation id; the frontend knows its title.
    pub chat: String,
    pub folder: String,
    pub tool: String,
    pub target: String,
    /// safe | auto | remembered | user | denied | cancelled | blocked; empty
    /// for tools that need no approval. Older files may hold "timeout".
    #[serde(default)]
    pub decision: String,
    /// None: still running, or cut short.
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub detail: String,
}

/// A follow-up to an [`Entry`].
#[derive(Serialize, Deserialize)]
struct Update {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ok: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    detail: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Entry(Entry),
    Update(Update),
}

pub fn dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("journal"))
}

static SECRETS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r#"(?i)(authorization["']?\s*[:=]\s*["']?(?:bearer\s+|basic\s+|token\s+)?)[^\s"']+"#,
            "$1***",
        ),
        // key=value, key: value, --key value
        (
            r#"(?i)((?:pass(?:word|wd|wort|phrase)?|pwd|kennwort|secret|token|api[_-]?key|access[_-]?key|private[_-]?key)["']{0,2}(?:\s*[=:]\s*|\s+)["']?)[^\s"'&;]+"#,
            "$1***",
        ),
        (r"(://[^/\s:@]*:)[^@\s/]+@", "$1***@"),
        // curl -u user:password
        (r#"((?:^|\s)"?-u"?\s+"?[^\s:"]+:)[^\s"]+"#, "$1***"),
        (
            r"\b(?:gh[pousr]_|github_pat_|sk-|xox[a-z]-|AKIA|eyJ)[A-Za-z0-9_\-.]{8,}",
            "***",
        ),
    ]
    .into_iter()
    .map(|(re, to)| (Regex::new(re).expect("static pattern"), to))
    .collect()
});

pub(crate) fn redact(text: &str) -> String {
    SECRETS.iter().fold(text.to_string(), |s, (re, to)| {
        re.replace_all(&s, *to).into_owned()
    })
}

/// Redacted first: a cut must not leave half a secret that no pattern knows.
fn clean(text: &str, max: usize) -> String {
    let text = redact(text);
    if text.chars().count() <= max {
        return text;
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

/// What the call is about: the command as typed, the file, the address.
fn target_of(arguments: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return String::new();
    };
    if let Some(argv) = v.get("argv").and_then(|a| a.as_array()) {
        return argv
            .iter()
            .filter_map(|a| a.as_str())
            .map(|a| {
                if a.is_empty() || a.contains(char::is_whitespace) {
                    format!("\"{a}\"")
                } else {
                    a.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    ["path", "url", "query", "pattern", "prompt", "text"]
        .iter()
        .find_map(|k| v.get(k).and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn append(dir: &Path, line: &impl Serialize) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let (y, m, _) = crate::logging::civil_from_days((now_ms() / 86_400_000) as i64);
    let mut text = serde_json::to_string(line).map_err(|e| e.to_string())?;
    text.push('\n');
    let file = dir.join(format!("{y:04}-{m:02}.jsonl"));
    if !file.exists() {
        drop_old(dir);
    }
    // One write in append mode: parallel chats cannot tear each other's lines.
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| e.to_string())
}

/// The month files, oldest first.
fn month_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    files
}

/// Makes room for a new month.
fn drop_old(dir: &Path) {
    let files = month_files(dir);
    let over = (files.len() + 1).saturating_sub(MAX_FILES);
    for file in &files[..over] {
        if let Err(e) = std::fs::remove_file(file) {
            log::warn!("cannot remove {}: {e}", file.display());
        }
    }
}

/// One turn's hand on the journal. A turn runs its calls one after another,
/// so "the current call" is unambiguous.
pub struct Turn {
    dir: Option<PathBuf>,
    chat: String,
    folder: String,
    current: Mutex<Option<Current>>,
}

/// The call that runs right now.
struct Current {
    id: String,
    /// Someone has decided about it already.
    decided: bool,
}

/// A stopped turn is dropped mid-call: a call still waiting on its card then
/// would stay on record without a decision, as if nobody had been asked.
impl Drop for Turn {
    fn drop(&mut self) {
        let open = self.current.lock().ok().and_then(|mut c| c.take());
        if let Some(Current { id, decided: false }) = open {
            self.put(&Update {
                id,
                decision: Some("cancelled".to_string()),
                ok: None,
                detail: String::new(),
            });
        }
    }
}

impl Turn {
    pub fn new(app: &AppHandle, chat: &str, folder: &Path) -> Self {
        Self {
            dir: dir(app).ok(),
            chat: chat.to_string(),
            folder: folder.display().to_string(),
            current: Mutex::new(None),
        }
    }

    fn put(&self, line: &impl Serialize) {
        if let Some(dir) = &self.dir
            && let Err(e) = append(dir, line)
        {
            log::warn!("the journal was not written: {e}");
        }
    }

    pub fn begin(&self, tool: &str, arguments: &str) {
        // Questions and findings stay inside the app.
        let skip = matches!(tool, "ask_user" | "report_finding");
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let id = (!skip).then(|| {
            let at_ms = now_ms();
            let id = format!("{at_ms}-{}", SEQ.fetch_add(1, Ordering::Relaxed));
            self.put(&Entry {
                id: id.clone(),
                at_ms,
                chat: self.chat.clone(),
                folder: self.folder.clone(),
                tool: tool.to_string(),
                target: clean(&target_of(arguments), MAX_TARGET_CHARS),
                ..Entry::default()
            });
            id
        });
        if let Ok(mut current) = self.current.lock() {
            *current = id.map(|id| Current { id, decided: false });
        }
    }

    pub fn decided(&self, decision: &str) {
        let id = self.current.lock().ok().and_then(|mut current| {
            let current = current.as_mut()?;
            current.decided = true;
            Some(current.id.clone())
        });
        if let Some(id) = id {
            self.put(&Update {
                id,
                decision: Some(decision.to_string()),
                ok: None,
                detail: String::new(),
            });
        }
    }

    /// Only a failure's first line is kept: output may hold file contents.
    pub fn end(&self, result: &Result<String, String>) {
        // Taken: the call is over, nothing is left to close on drop.
        let ended = self.current.lock().ok().and_then(|mut c| c.take());
        if let Some(Current { id, .. }) = ended {
            let detail = result
                .as_ref()
                .err()
                .and_then(|e| e.lines().next())
                .unwrap_or("");
            self.put(&Update {
                id,
                decision: None,
                ok: Some(result.is_ok()),
                detail: clean(detail, MAX_DETAIL_CHARS),
            });
        }
    }
}

/// The newest `limit` calls, newest first.
fn read(dir: &Path, limit: usize) -> Vec<Entry> {
    let limit = limit.min(MAX_READ);
    let files = month_files(dir);
    // A call may end in the month after it began: two files at least.
    let mut start = files.len();
    let mut texts: Vec<String> = Vec::new();
    // Counted once per file: counting all of them again for every file read
    // walked the newest months over and over.
    let mut calls = 0usize;
    while start > 0 && (files.len() - start < 2 || calls < limit) {
        start -= 1;
        let text = std::fs::read_to_string(&files[start]).unwrap_or_default();
        calls += count(&text);
        texts.push(text);
    }
    let mut list: Vec<Entry> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for line in texts.iter().rev().flat_map(|t| t.lines()) {
        match serde_json::from_str(line) {
            Ok(Line::Entry(e)) => {
                index.insert(e.id.clone(), list.len());
                list.push(e);
            }
            Ok(Line::Update(u)) => {
                if let Some(e) = index.get(&u.id).and_then(|i| list.get_mut(*i)) {
                    if let Some(d) = u.decision {
                        e.decision = d;
                    }
                    if u.ok.is_some() {
                        e.ok = u.ok;
                        e.detail = u.detail;
                    }
                }
            }
            Err(_) => {}
        }
    }
    list.reverse();
    list.truncate(limit);
    list
}

/// The calls in one month file.
fn count(text: &str) -> usize {
    text.lines().filter(|l| l.contains("\"tool\":")).count()
}

#[tauri::command]
pub async fn journal_read(app: AppHandle, limit: usize) -> Result<Vec<Entry>, String> {
    let dir = dir(&app)?;
    tokio::task::spawn_blocking(move || read(&dir, limit))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(dir: &Path) -> Turn {
        Turn {
            dir: Some(dir.to_path_buf()),
            chat: "c1".into(),
            folder: "/work".into(),
            current: Mutex::new(None),
        }
    }

    #[test]
    fn a_new_month_drops_the_oldest_beyond_a_year() {
        let tmp = tempfile::tempdir().unwrap();
        for m in 1..=12 {
            std::fs::write(tmp.path().join(format!("2001-{m:02}.jsonl")), "").unwrap();
        }
        std::fs::write(tmp.path().join("2002-01.jsonl"), "").unwrap();
        turn(tmp.path()).begin("run_command", "{}");
        let files = month_files(tmp.path());
        assert_eq!(files.len(), MAX_FILES);
        assert!(files[0].ends_with("2001-02.jsonl"));
    }

    #[test]
    fn calls_are_on_record_before_and_after_they_run() {
        let tmp = tempfile::tempdir().unwrap();
        let t = turn(tmp.path());
        t.begin("run_command", r#"{"argv":["git","commit","-m","a b"]}"#);
        t.decided("user");
        t.end(&Err("command exited with code 1\nsecret output".into()));
        t.begin("ask_user", r#"{"question":"?"}"#);
        t.end(&Ok("x".into()));
        t.begin("write_file", r#"{"path":"a.txt","content":"very private"}"#);
        let list = read(tmp.path(), 10);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].target, "a.txt");
        assert_eq!(list[0].ok, None);
        assert_eq!(list[1].target, "git commit -m \"a b\"");
        assert_eq!(list[1].decision, "user");
        assert_eq!(list[1].ok, Some(false));
        assert_eq!(list[1].detail, "command exited with code 1");
        assert_eq!(read(tmp.path(), 1).len(), 1);
    }

    /// A stop drops the turn mid-call: a call nobody decided about is marked,
    /// one that was allowed keeps who allowed it, a finished one is untouched.
    #[test]
    fn a_dropped_turn_closes_the_call_it_left_open() {
        let tmp = tempfile::tempdir().unwrap();
        let t = turn(tmp.path());
        t.begin("run_command", r#"{"argv":["make"]}"#);
        t.end(&Ok("done".into()));
        t.begin("write_file", r#"{"path":"a.txt"}"#);
        drop(t);
        let t = turn(tmp.path());
        t.begin("run_command", r#"{"argv":["sleep","9"]}"#);
        t.decided("user");
        drop(t);
        let list = read(tmp.path(), 10);
        assert_eq!(list.len(), 3);
        assert_eq!((list[0].decision.as_str(), list[0].ok), ("user", None));
        assert_eq!((list[1].decision.as_str(), list[1].ok), ("cancelled", None));
        assert_eq!((list[2].decision.as_str(), list[2].ok), ("", Some(true)));
    }

    /// Older months are only opened while calls are missing, and no read
    /// hands out more than the cap.
    #[test]
    fn a_read_takes_the_newest_calls_across_months() {
        let tmp = tempfile::tempdir().unwrap();
        let line = |id: &str| {
            format!(
                "{{\"id\":\"{id}\",\"at_ms\":1,\"chat\":\"c\",\"folder\":\"f\",\"tool\":\"t\",\"target\":\"x\"}}\n"
            )
        };
        for (file, ids) in [
            ("2001-01.jsonl", ["a1", "a2"]),
            ("2001-02.jsonl", ["b1", "b2"]),
            ("2001-03.jsonl", ["c1", "c2"]),
        ] {
            let text: String = ids.iter().map(|id| line(id)).collect();
            std::fs::write(tmp.path().join(file), text).unwrap();
        }
        let ids =
            |limit| -> Vec<String> { read(tmp.path(), limit).into_iter().map(|e| e.id).collect() };
        assert_eq!(ids(1), ["c2"]);
        assert_eq!(ids(5), ["c2", "c1", "b2", "b1", "a2"]);
        assert_eq!(ids(usize::MAX).len(), 6);
    }

    #[test]
    fn secrets_do_not_reach_the_file() {
        for text in [
            "curl -H \"Authorization: Bearer hunter2\" x",
            "curl -u me:hunter2 x",
            "tool --password hunter2",
            "tool --password=hunter2",
            "set API_KEY=hunter2",
            "{\"token\": \"hunter2\"}",
            "git clone https://me:hunter2@example.com/x",
            "x ghp_hunter2hunter2",
        ] {
            assert!(!redact(text).contains("hunter2"), "{}", redact(text));
        }
        for text in ["git status --short", "src/tokenizer.rs", "dotnet build"] {
            assert_eq!(redact(text), text);
        }
    }
}
