//! Workspace file watching: the explorer tree refreshes when files change on
//! disk from ANY source — the chat's file tools, external editors, scripts.
//! The frontend debounces the emitted events into one tree reload.

use std::path::Path;
use std::sync::Mutex;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{Emitter, State};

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
    let app_for_events = app.clone();
    // The payload names the watched root: the frontend drops events that name
    // another project than the one open (a replaced watcher's stragglers, or
    // a chat turn writing through a legacy conversation's path).
    let path_for_events = path.clone();
    let mut watcher = notify::recommended_watcher(move |result: Result<Event, notify::Error>| {
        let Ok(event) = result else { return };
        let interesting = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)
        );
        if interesting {
            let _ = app_for_events.emit("workspace://changed", path_for_events.clone());
        }
    })
    .map_err(|e| format!("watcher init failed: {e}"))?;
    watcher
        .watch(Path::new(&path), RecursiveMode::Recursive)
        .map_err(|e| format!("cannot watch {path}: {e}"))?;
    let mut slot = state
        .0
        .lock()
        .map_err(|_| "state lock poisoned".to_string())?;
    *slot = Some(watcher);
    Ok(())
}
