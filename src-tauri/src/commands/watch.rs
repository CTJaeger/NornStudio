//! Workspace file watching: the explorer tree refreshes when files change on
//! disk from ANY source — the chat's file tools, external editors, scripts.
//! The frontend debounces the emitted events into one tree reload.
//!
//! A build or a package install changes tens of thousands of files. Sent one
//! by one, that floods the webview with messages, and because the frontend
//! restarts its timer with every one of them, nothing refreshes until the
//! disk is quiet. So the events are bundled here: a burst becomes one
//! message, and under constant change one goes out per [`GAP`] — far enough
//! apart for the frontend's timers to run out in between.

use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{Emitter, State};

/// A burst (one save is several events) settles this long before it is
/// reported.
const SETTLE: Duration = Duration::from_millis(150);
/// The shortest time between two reports. Longer than the frontend's longest
/// debounce (800 ms), or constant change would keep restarting it.
const GAP: Duration = Duration::from_millis(1000);

/// Bundles events into reports.
#[derive(Default)]
struct Throttle {
    last_report: Option<Instant>,
    scheduled: bool,
}

impl Throttle {
    /// An event came in. Some(delay): report after this long. None: a
    /// report is already on its way and covers this event too.
    fn on_event(&mut self, now: Instant) -> Option<Duration> {
        if self.scheduled {
            return None;
        }
        self.scheduled = true;
        let due = match self.last_report {
            Some(last) => (last + GAP).max(now + SETTLE),
            None => now + SETTLE,
        };
        Some(due - now)
    }

    fn reported(&mut self, now: Instant) {
        self.last_report = Some(now);
        self.scheduled = false;
    }
}

/// Changes neither the tree nor the git status show: git's object store and
/// lock files, and the inside of `node_modules` (the folder itself appearing
/// or going still counts).
fn is_noise(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let in_git = parts.first() == Some(&".git");
    (in_git && parts.get(1) == Some(&"objects"))
        || (in_git && parts.last().is_some_and(|name| name.ends_with(".lock")))
        || parts
            .iter()
            .position(|name| *name == "node_modules")
            .is_some_and(|at| at + 1 < parts.len())
}

/// The live watcher for the opened workspace; replaced on every open (the
/// replaced watcher drops, releasing its OS watch).
#[derive(Default)]
pub struct WatchState(Mutex<Option<RecommendedWatcher>>);

/// Watches `path` recursively; emits `workspace://changed` on any
/// create/modify/remove. Calling this again replaces the previous watch.
#[tauri::command]
pub fn watch_workspace(
    app: tauri::AppHandle,
    state: State<'_, WatchState>,
    path: String,
) -> Result<(), String> {
    let mut slot = state
        .0
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?;
    // The previous project's watch ends first: when the new one cannot be
    // set up (inotify limit on a huge tree), a watcher left behind would
    // keep reporting a project that is no longer open.
    *slot = None;
    let app_for_events = app.clone();
    // The payload names the watched root: the frontend drops events that name
    // another project than the one open (a replaced watcher's stragglers, or
    // a chat turn writing through a legacy conversation's path).
    let path_for_events = path.clone();
    let root = Path::new(&path).to_path_buf();
    let throttle = Arc::new(Mutex::new(Throttle::default()));
    let mut watcher = notify::recommended_watcher(move |result: Result<Event, notify::Error>| {
        let Ok(event) = result else { return };
        let interesting = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)
        );
        // An event without paths says nothing about where: it counts.
        let noise = !event.paths.is_empty() && event.paths.iter().all(|p| is_noise(&root, p));
        if !interesting || noise {
            return;
        }
        let delay = throttle
            .lock()
            .ok()
            .and_then(|mut t| t.on_event(Instant::now()));
        if let Some(delay) = delay {
            let throttle = Arc::clone(&throttle);
            let app = app_for_events.clone();
            let payload = path_for_events.clone();
            // At most one short-lived thread per report; the watcher's own
            // thread must not sleep.
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                // Marked before sending: what changes from here on belongs
                // to the next report.
                if let Ok(mut t) = throttle.lock() {
                    t.reported(Instant::now());
                }
                let _ = app.emit("workspace://changed", payload);
            });
        }
    })
    .map_err(|e| format!("watcher init failed: {e}"))?;
    if let Err(e) = watcher.watch(Path::new(&path), RecursiveMode::Recursive) {
        log::warn!("the workspace cannot be watched, the tree will not follow the disk: {e}");
        return Err(format!("cannot watch {path}: {e}"));
    }
    *slot = Some(watcher);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_one_report_and_constant_change_one_per_gap() {
        let start = Instant::now();
        let mut t = Throttle::default();
        // The first event of a burst schedules the report, the rest ride along.
        assert_eq!(t.on_event(start), Some(SETTLE));
        assert_eq!(t.on_event(start + Duration::from_millis(5)), None);
        t.reported(start + SETTLE);
        // Still changing: the next report keeps the gap to the last one.
        let soon = start + SETTLE + Duration::from_millis(100);
        assert_eq!(t.on_event(soon), Some(GAP - Duration::from_millis(100)));
        assert_eq!(t.on_event(soon + Duration::from_millis(1)), None);
        t.reported(start + SETTLE + GAP);
        // After a quiet time only the burst has to settle again.
        let later = start + SETTLE + GAP + GAP + GAP;
        assert_eq!(t.on_event(later), Some(SETTLE));
    }

    #[test]
    fn git_internals_and_package_folders_are_noise() {
        let root = Path::new("/work/project");
        let noise = |rel: &str| is_noise(root, &root.join(rel));
        assert!(noise(".git/objects/ab/cdef"));
        assert!(noise(".git/index.lock"));
        assert!(noise(".git/refs/heads/main.lock"));
        assert!(noise("node_modules/pkg/index.js"));
        assert!(noise("packages/web/node_modules/pkg/index.js"));
        // What the tree and the git status do show.
        assert!(!noise(".git/HEAD"));
        assert!(!noise(".git/index"));
        assert!(!noise(".git/refs/heads/main"));
        assert!(!noise("node_modules"));
        assert!(!noise("src/main.rs"));
        assert!(!noise("src/objects/a.lock"));
        assert!(!is_noise(root, Path::new("/elsewhere/file")));
    }
}
