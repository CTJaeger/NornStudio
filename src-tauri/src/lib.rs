//! AI Studio application core.
//!
//! Wires the Tauri runtime: plugins first, then the modular IPC commands
//! (see [`commands`]). The scaffold's demo `greet` command was removed — it
//! was replaced by the real command modules, not merely deleted.

mod commands;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Folder picker for "Open Folder…" in the explorer view.
        .plugin(tauri_plugin_dialog::init())
        // Remembers window size/position across sessions (user request 2026-12-05).
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .invoke_handler(tauri::generate_handler![
            commands::app::app_info,
            commands::fs::list_dir,
            commands::fs::read_text_file,
            commands::fs::read_image_file,
            commands::fs::write_text_file
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}