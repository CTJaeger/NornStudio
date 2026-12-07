//! Norn Studio application core.
//!
//! Wires the Tauri runtime: plugins first, then the modular IPC commands
//! (see [`commands`]). The scaffold's demo `greet` command was removed — it
//! was replaced by the real command modules, not merely deleted.

mod commands;
mod providers;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // RUST_LOG controls verbosity (npm run dev:debug sets it); without the
    // variable only warn+ lands in the tee'd debug log.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    tauri::Builder::default()
        // Folder picker for "Open Folder…" in the explorer view.
        .plugin(tauri_plugin_dialog::init())
        // Remembers window size/position across sessions (user request 2026-12-05).
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .manage(commands::chat::ChatState::default())
        .invoke_handler(tauri::generate_handler![
            commands::app::app_info,
            commands::fs::list_dir,
            commands::fs::read_text_file,
            commands::fs::read_image_file,
            commands::fs::write_text_file,
            commands::keys::key_status,
            commands::keys::vault_unlock,
            commands::keys::vault_lock,
            commands::keys::key_save,
            commands::keys::key_delete,
            commands::keys::key_present,
            commands::subscription::subscription_connect,
            commands::chat::chat_stream,
            commands::chat::chat_cancel,
            commands::chat::chat_status,
            commands::chat::provider_models_with_key,
            commands::rules::rules_global_ensure,
            commands::rules::rules_global_path,
            commands::rules::rules_report,
            commands::context::resolve_context_window,
            commands::context::probe_server,
            commands::tools::scan_tools,
            commands::tools::scan_host
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
