//! Application identity commands (status bar / about view).

/// Static identity of the running application.
///
/// Version comes from the crate manifest so it always matches the packaged
/// build; no runtime state is involved, hence no error path.
#[derive(serde::Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
}

/// Returns the app name and version for display in the UI.
#[tauri::command]
pub fn app_info() -> AppInfo {
    AppInfo {
        name: "Norn Studio".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}
