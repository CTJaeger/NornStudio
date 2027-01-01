//! Norn Studio application core.
//!
//! Wires the Tauri runtime: plugins first, then the modular IPC commands
//! (see [`commands`]).

mod commands;
mod logging;
mod paths;
mod providers;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // RUST_LOG controls verbosity (npm run dev:debug sets it); default is warn+.
    // Inside an AppImage (or with NORN_DEBUG_LOG) the same events also land
    // in a persistent log file; see the logging module.
    logging::init();
    let builder = tauri::Builder::default();
    // First of all plugins: a second start hands over to the running window.
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        if let Some(window) = tauri::Manager::get_webview_window(app, "main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }));
    builder
        // Folder picker for "Open Folder…" in the explorer view.
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // Remembers window size/position across sessions.
        .plugin(tauri_plugin_window_state::Builder::default().build())
        // In-app updates: the plugin fetches and verifies from Rust; the
        // page only calls the custom commands in commands/update.rs.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(commands::runner::ChatState::default())
        .manage(commands::update::UpdaterState::default())
        .manage(commands::agents::AgentState::default())
        .manage(commands::watch::WatchState::default())
        .manage(commands::lifecycle::LifecycleState::default())
        .on_window_event(commands::lifecycle::on_window_event)
        .setup(|app| {
            commands::lifecycle::migrate_config_dir(app.handle());
            commands::terminal::init(app.handle());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app::app_info,
            commands::fs::list_dir,
            commands::watch::watch_workspace,
            commands::fs::read_text_file,
            commands::fs::read_image_file,
            commands::fs::write_text_file,
            commands::fs::fs_create_dir,
            commands::fs::fs_create_file,
            commands::fs::fs_rename,
            commands::fs::fs_delete,
            commands::changes::file_change_diff,
            commands::search::project_search,
            commands::terminal::terminal_list,
            commands::mcp::mcp_config,
            commands::mcp::mcp_config_save,
            commands::mcp::mcp_status,
            commands::mcp::mcp_restart,
            commands::mcp::mcp_rename_secrets,
            commands::preview::preview_open,
            commands::preview::preview_nav,
            commands::preview::preview_resize,
            commands::preview::preview_device,
            commands::preview::preview_input,
            commands::preview::preview_pick,
            commands::preview::preview_close,
            commands::preview::preview_status,
            commands::terminal::terminal_output,
            commands::terminal::terminal_stop,
            commands::terminal::terminal_close,
            commands::exec::terminal_rerun,
            commands::exec::terminal_run,
            commands::keys::key_status,
            commands::keys::vault_unlock,
            commands::keys::vault_lock,
            commands::keys::key_save,
            commands::keys::key_delete,
            commands::keys::key_present,
            commands::subscription::subscription_connect,
            commands::agents::agent_tasks_snapshot,
            commands::agents::agent_stop_task,
            commands::workflows::workflow_list,
            commands::workflows::workflow_start,
            commands::audit::audit_plan,
            commands::audit::audit_start,
            commands::chat::chat_stream,
            commands::checkpoints::checkpoint_list,
            commands::checkpoints::checkpoint_create,
            commands::checkpoints::checkpoint_delete,
            commands::checkpoints::checkpoint_read,
            commands::conversations::conversations_load,
            commands::conversations::conversations_save,
            commands::conversations::conversations_set_aside,
            commands::backup::backup_write,
            commands::backup::backup_read,
            commands::confine::command_confine_available,
            commands::confine::command_confine_project,
            commands::confine::command_confine_project_set,
            commands::memory::memory_path,
            commands::memory::memory_project_merge,
            commands::memory::memory_doc_exists,
            commands::memory::memory_delete,
            commands::clipboard::clipboard_read_image,
            commands::chat::chat_cancel,
            commands::chat::chat_inject,
            commands::chat::chat_modes,
            commands::chat::chat_tool_decision,
            commands::chat::chat_question_answer,
            commands::chat::chat_status,
            commands::chat::provider_models_with_key,
            commands::rules::rules_global_ensure,
            commands::rules::rules_global_path,
            commands::rules::rules_report,
            commands::context::resolve_context_window,
            commands::context::probe_server,
            commands::context::probe_slot_usage,
            commands::tools::scan_tools,
            commands::comfy_workflows::comfy_workflows_get,
            commands::comfy_workflows::comfy_workflows_scan,
            commands::comfy_workflows::comfy_workflow_switch,
            commands::tools::scan_host,
            commands::skills::skills_scan,
            commands::skills::skills_add_source,
            commands::skills::skills_remove_source,
            commands::skills::skills_set_enabled,
            commands::skills::skills_read,
            commands::journal::journal_read,
            commands::write_access::write_access_get,
            commands::write_access::write_access_set,
            commands::write_access::command_access_get,
            commands::write_access::command_access_set,
            commands::write_access::machine_access_list,
            commands::write_access::machine_access_remove,
            commands::file_backups::file_backup_list,
            commands::file_backups::file_backup_deleted,
            commands::file_backups::file_backup_undelete,
            commands::file_backups::file_backup_restore,
            commands::file_backups::file_backup_rewind,
            commands::lifecycle::set_dirty_tabs,
            commands::lifecycle::close_window_confirmed,
            commands::web::open_external_url,
            commands::update::update_check,
            commands::update::update_mode,
            commands::update::update_install,
            commands::update::update_cancel,
            commands::web_search::search_config_get,
            commands::web_search::search_config_set,
            commands::web_search::search_service_test,
            commands::git::git_status,
            commands::github::github_auth_status,
            commands::github::github_save_token,
            commands::github::gh_import_token,
            commands::github::github_disconnect,
            commands::github::github_list_repos,
            commands::github::github_repo_create,
            commands::github::git_clone,
            commands::scm::git_diff,
            commands::scm::git_stage,
            commands::scm::git_unstage,
            commands::scm::git_discard,
            commands::scm::git_commit,
            commands::scm::git_branches,
            commands::scm::git_checkout,
            commands::scm::git_pull,
            commands::scm::git_merge_abort,
            commands::scm::git_push,
            commands::history::git_log,
            commands::history::git_commit_files,
            commands::history::git_tag_list,
            commands::github::github_pr_list,
            commands::github::github_branch_list,
            commands::github::github_pr_create,
            commands::github::github_issue_list,
            commands::github::github_issue_comment,
            commands::github::github_issue_comments,
            commands::github::github_commit_comments,
            commands::github::github_commit_comment,
            commands::github::github_rate_limit,
            commands::github::github_repo_info,
            commands::github::github_repo_remotes,
            commands::github::github_repo_origin,
            commands::projects::project_create
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
