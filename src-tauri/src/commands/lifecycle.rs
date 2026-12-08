//! Window lifecycle: the dirty-tab close guard (Phase 0 follow-up C6) and the
//! one-time config-dir migration behind the identifier rename (S10).
//!
//! C6 design: the frontend reports dirty tabs through `set_dirty_tabs`; on
//! `CloseRequested` Rust refuses the close while any tab is dirty and asks
//! the frontend (`app://confirm-close`). The confirm dialog answers through
//! `close_window_confirmed`, which arms a one-shot flag so the re-issued
//! close goes through. No browser `beforeunload` involved — Tauri windows do
//! not get a reliable one.

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager, State};

#[derive(Default)]
pub struct LifecycleState {
    /// Frontend reports: unsaved editor tabs exist.
    dirty: AtomicBool,
    /// Armed by the confirm path so the NEXT CloseRequested actually closes.
    closing: AtomicBool,
}

/// Frontend syncs this whenever the dirty-tab set changes.
#[tauri::command]
pub fn set_dirty_tabs(state: State<'_, LifecycleState>, dirty: bool) {
    state.dirty.store(dirty, Ordering::Relaxed);
}

/// The user confirmed closing with dirty tabs: let the window close.
#[tauri::command]
pub fn close_window_confirmed(
    state: State<'_, LifecycleState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    state.closing.store(true, Ordering::Relaxed);
    if let Some(window) = app.get_webview_window("main") {
        window.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Builder hook: refuse the close while tabs are dirty unless confirmed.
pub fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        let state = window.state::<LifecycleState>();
        if state.dirty.load(Ordering::Relaxed) && !state.closing.load(Ordering::Relaxed) {
            api.prevent_close();
            let _ = window.emit("app://confirm-close", ());
        } else {
            state.closing.store(false, Ordering::Relaxed);
        }
    }
}

/// S10: the Tauri identifier moved off the `dev.` prefix, and the config dir
/// is keyed by it — packaged installs would otherwise start with an empty
/// registry/vault/rules dir. Copy whatever the new dir lacks from the old one,
/// once; existing entries in the new dir always win.
pub fn migrate_config_dir(app: &tauri::AppHandle) {
    let Ok(new_dir) = app.path().app_config_dir() else {
        return;
    };
    let Some(parent) = new_dir.parent() else {
        return;
    };
    let old_dir = parent.join("dev.aistudio.app");
    if !old_dir.is_dir() {
        return;
    }
    log::info!(
        "migrating config dir {} -> {}",
        old_dir.display(),
        new_dir.display()
    );
    let Ok(entries) = std::fs::read_dir(&old_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let target = new_dir.join(entry.file_name());
        if target.exists() {
            continue;
        }
        if let Err(e) =
            std::fs::create_dir_all(&new_dir).and_then(|()| copy_tree(&entry.path(), &target))
        {
            log::warn!(
                "config migration failed for {}: {e}",
                entry.path().display()
            );
        }
    }
}

fn copy_tree(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}
