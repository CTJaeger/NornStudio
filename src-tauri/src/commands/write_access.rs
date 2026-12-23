//! Folder grants. Writing: the folders whose files the model may write without
//! an approval card. Kept in the config dir so a grant outlives the session;
//! the chat composer shows it and takes it back.
//!
//! A grant never covers files that run code on their own or steer the project
//! or its agents (see [`is_sensitive`]) — those ask outside auto mode, whose
//! skip covers every write card in the workspace (user decision 2026-12-12).
//!
//! Commands: a list of its own, for the folders where project work
//! (see `command_guard::Verdict::Project`) runs without a card.
//!
//! Machines: per folder, the other computers the user allowed for good —
//! ssh, Remote Desktop and requests into the own network, each to one
//! destination. They were remembered per conversation only, so every new
//! chat and every restart asked for the same machine again (user report
//! 2026-12-18). PowerShell as a whole stays per conversation: it is no
//! single destination.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager as _};

use crate::commands::file_tools::{below_root, resolve_in_root};

/// One change of a grant list at a time: two cards answered in the same
/// moment would each load the old list, and the later save would drop the
/// other's grant.
static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Before a list that cannot be read is replaced: a copy stays beside it
/// (`….bad`), so a damaged file does not silently become an empty one.
pub(crate) fn keep_if_unreadable<T: serde::de::DeserializeOwned>(file: &Path) {
    let Ok(bytes) = std::fs::read(file) else {
        return;
    };
    if serde_json::from_slice::<T>(&bytes).is_err() {
        let mut bad = file.as_os_str().to_owned();
        bad.push(".bad");
        let _ = std::fs::copy(file, PathBuf::from(bad));
    }
}

const SENSITIVE_DIRS: &[&str] = &[
    ".agents",
    ".cargo",
    ".circleci",
    ".claude",
    ".devcontainer",
    ".fleet",
    ".git",
    ".githooks",
    ".github",
    ".husky",
    ".idea",
    ".run",
    ".venv",
    ".vscode",
    "node_modules",
    "venv",
];
const SENSITIVE_NAMES: &[&str] = &[
    "agents.md",
    "autorun.inf",
    "build.rs",
    "cargo.toml",
    "claude.md",
    "cmakelists.txt",
    "conftest.py",
    "desktop.ini",
    "dockerfile",
    "gemfile",
    "global.json",
    "go.mod",
    "gradlew",
    "jenkinsfile",
    "justfile",
    "makefile",
    "meson.build",
    "norn.md",
    "nuget.config",
    "package.json",
    "procfile",
    "pyproject.toml",
    "rakefile",
    "requirements.txt",
    "setup.cfg",
    "setup.py",
    "sitecustomize.py",
    "tox.ini",
    "tsconfig.json",
    "vagrantfile",
];
const SENSITIVE_EXTENSIONS: &[&str] = &[
    "bash", "bat", "cmake", "cmd", "com", "cpl", "csproj", "csx", "dll", "exe", "fish", "fsproj",
    "gradle", "hta", "jar", "jse", "kts", "lnk", "mk", "msi", "nix", "pif", "props", "ps1", "psd1",
    "psm1", "pth", "pubxml", "reg", "rsp", "ruleset", "scr", "sh", "sln", "slnx", "targets", "tf",
    "url", "user", "vbe", "vbproj", "vbs", "vcxproj", "wsf", "wsh", "zsh",
];

/// One path component, read the way Windows reads it: case is ignored and
/// trailing dots and spaces are dropped, so `.GIT.` is `.git`.
fn part_is_sensitive(part: &str, is_file: bool) -> bool {
    let p = part.to_lowercase();
    let p = p.trim_end_matches(['.', ' ']);
    // `:` names an alternate data stream, `~` + digit may be the short alias
    // of another name: neither says what is really written.
    let short_alias = p
        .split('~')
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    if p.contains(':') || short_alias || SENSITIVE_DIRS.contains(&p) {
        return true;
    }
    if !is_file {
        return false;
    }
    // The agent's own working files (`.agent-…` plans, probes, notes, also
    // the ones parked in `.norn/`): notes of the model itself, not project
    // or tool config — a card on them asks the user to approve the model's
    // own notes (user report 2026-12-12).
    if p.starts_with(".agent-") {
        return false;
    }
    let ext = p.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    // Dotfiles configure tools (.env, .npmrc, .gitattributes, .bashrc, …).
    p.starts_with('.')
        || SENSITIVE_NAMES.contains(&p)
        || SENSITIVE_EXTENSIONS.contains(&ext)
        // Tool configs that are programs: vite.config.ts, eslint.config.js, …
        || p.contains(".config.")
        || p.starts_with("docker-compose.")
        || p.starts_with("compose.y")
        || p.starts_with("dockerfile.")
        || p.starts_with("makefile.")
}

fn rel_is_sensitive(rel: &Path) -> bool {
    let rel = rel.to_string_lossy();
    let parts: Vec<&str> = rel
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    parts
        .iter()
        .enumerate()
        .any(|(i, p)| part_is_sensitive(p, i + 1 == parts.len()))
}

/// True when writing `rel` must always ask. The real location counts too: a
/// link inside the folder may point at a sensitive one.
pub fn is_sensitive(root: &Path, rel: &str) -> bool {
    // Judged from the project down: an absolute path into it names the same
    // file, and the folders above say nothing about it (the drive's `C:`
    // reads like a data stream, a dot folder on the way like a tool's).
    if rel_is_sensitive(below_root(root, rel)) {
        return true;
    }
    let (Ok(path), Ok(root)) = (resolve_in_root(root, rel), root.canonicalize()) else {
        return true;
    };
    let mut probe = path.as_path();
    loop {
        if let Ok(real) = probe.canonicalize() {
            let Ok(real_rel) = real.strip_prefix(&root) else {
                return true;
            };
            // The full path, so the last part is judged as the file it is.
            let tail = path.strip_prefix(probe).unwrap_or(Path::new(""));
            return rel_is_sensitive(&real_rel.join(tail));
        }
        match probe.parent() {
            Some(parent) => probe = parent,
            None => return true,
        }
    }
}

/// The folder's identity in the grant list; None for folders too broad to
/// hand out: a drive root, the home directory or anything above it.
fn grant_key(root: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    root.parent()?;
    let home = crate::paths::home_dir().and_then(|h| h.canonicalize().ok());
    if home.is_some_and(|h| h.starts_with(&root)) {
        return None;
    }
    let key = root.to_string_lossy().into_owned();
    Some(if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    })
}

/// Too broad to count as a project folder.
pub fn is_broad(root: &Path) -> bool {
    grant_key(root).is_none()
}

/// Whether a card for this write may offer the folder grant.
pub fn can_grant(root: &Path, rel: &str) -> bool {
    grant_key(root).is_some() && !is_sensitive(root, rel)
}

fn load(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn granted_in(file: &Path, root: &Path) -> bool {
    grant_key(root).is_some_and(|key| load(file).contains(&key))
}

fn set_in(file: &Path, root: &Path, on: bool) -> Result<(), String> {
    let key = grant_key(root)
        .ok_or_else(|| "this folder is too broad to allow writing in".to_string())?;
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    keep_if_unreadable::<Vec<String>>(file);
    let mut list = load(file);
    list.retain(|k| k != &key);
    if on {
        list.push(key);
    }
    save(file, &list)
}

/// Replaces the file atomically: a crash mid-write never leaves half a list.
fn save(file: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    let dir = file.parent().ok_or("no config dir")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    let temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), bytes).map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(file)
        .map_err(|e| format!("cannot replace {}: {e}", file.display()))?;
    Ok(())
}

/// The grants a folder may keep for good: one destination each (see
/// `command_guard::WideGrant::key`).
fn machine_key_ok(key: &str) -> bool {
    ["ssh:", "desktop:", "own-network:", "own-network-send:"]
        .iter()
        .any(|p| key.strip_prefix(p).is_some_and(|rest| !rest.is_empty()))
}

type Machines = std::collections::BTreeMap<String, Vec<String>>;

fn load_machines(file: &Path) -> Machines {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn machines_in(file: &Path, root: &Path) -> Vec<String> {
    grant_key(root)
        .and_then(|key| load_machines(file).remove(&key))
        .unwrap_or_default()
}

fn set_machine_in(file: &Path, root: &Path, machine: &str, on: bool) -> Result<(), String> {
    let key = grant_key(root)
        .ok_or_else(|| "this folder is too broad to keep a machine for".to_string())?;
    if on && !machine_key_ok(machine) {
        return Err(format!("not a machine grant: {machine}"));
    }
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    keep_if_unreadable::<Machines>(file);
    let mut all = load_machines(file);
    let list = all.entry(key.clone()).or_default();
    list.retain(|m| m != machine);
    if on {
        list.push(machine.to_string());
    }
    if list.is_empty() {
        all.remove(&key);
    }
    save(file, &all)
}

const WRITE: &str = "write-access.json";
const COMMANDS: &str = "command-access.json";
const MACHINES: &str = "machine-access.json";

fn grants_file(app: &AppHandle, name: &str) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join(name))
}

pub fn is_granted(app: &AppHandle, root: &Path) -> bool {
    grants_file(app, WRITE).is_ok_and(|f| granted_in(&f, root))
}

pub fn grant(app: &AppHandle, root: &Path) -> Result<(), String> {
    set_in(&grants_file(app, WRITE)?, root, true)
}

pub fn commands_granted(app: &AppHandle, root: &Path) -> bool {
    grants_file(app, COMMANDS).is_ok_and(|f| granted_in(&f, root))
}

pub fn grant_commands(app: &AppHandle, root: &Path) -> Result<(), String> {
    set_in(&grants_file(app, COMMANDS)?, root, true)
}

/// Whether the folder keeps one of these machine grants.
pub fn machine_granted(app: &AppHandle, root: &Path, keys: &[String]) -> bool {
    grants_file(app, MACHINES).is_ok_and(|f| {
        let kept = machines_in(&f, root);
        keys.iter().any(|k| kept.contains(k))
    })
}

/// Keeps a machine grant for the folder; false when the grant or the folder
/// does not qualify (the caller remembers it for the conversation then).
pub fn grant_machine(app: &AppHandle, root: &Path, key: &str) -> bool {
    if !machine_key_ok(key) || is_broad(root) {
        return false;
    }
    match grants_file(app, MACHINES).and_then(|f| set_machine_in(&f, root, key, true)) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("the machine grant was not saved: {e}");
            false
        }
    }
}

#[tauri::command]
pub fn machine_access_list(app: AppHandle, root: String) -> Vec<String> {
    grants_file(&app, MACHINES).map_or_else(|_| Vec::new(), |f| machines_in(&f, Path::new(&root)))
}

#[tauri::command]
pub fn machine_access_remove(app: AppHandle, root: String, key: String) -> Result<(), String> {
    set_machine_in(&grants_file(&app, MACHINES)?, Path::new(&root), &key, false)
}

#[tauri::command]
pub fn write_access_get(app: AppHandle, root: String) -> bool {
    is_granted(&app, Path::new(&root))
}

#[tauri::command]
pub fn write_access_set(app: AppHandle, root: String, on: bool) -> Result<(), String> {
    set_in(&grants_file(&app, WRITE)?, Path::new(&root), on)
}

#[tauri::command]
pub fn command_access_get(app: AppHandle, root: String) -> bool {
    commands_granted(&app, Path::new(&root))
}

#[tauri::command]
pub fn command_access_set(app: AppHandle, root: String, on: bool) -> Result<(), String> {
    set_in(&grants_file(&app, COMMANDS)?, Path::new(&root), on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_that_run_or_steer_code_always_ask() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for rel in [
            ".git/hooks/pre-commit",
            ".GIT./config",
            "sub/.git /config",
            "GIT~1/config",
            "src\\.vscode\\tasks.json",
            "start.PS1",
            "run.bat",
            "notes.txt:stream.exe",
            "app/App.csproj",
            "package.json",
            "web/vite.config.ts",
            ".env",
            "AGENTS.md",
            "../outside.txt",
        ] {
            assert!(is_sensitive(root, rel), "{rel}");
        }
        for rel in [
            "App/Network.cs",
            "index.html",
            "src/app.js",
            "docs/git.md",
            "a~b.txt",
            // The agent's own working files: its notes, not project config.
            ".agent-plan.md",
            ".norn/.agent-plan.md",
            ".norn/plan.md",
        ] {
            assert!(!is_sensitive(root, rel), "{rel}");
        }
    }

    #[test]
    fn an_absolute_path_into_the_project_is_judged_like_the_relative_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let full = |rel: &str| root.join(rel).to_string_lossy().into_owned();
        assert!(!is_sensitive(root, &full("src/app.js")));
        assert!(can_grant(root, &full("src/app.js")) || is_broad(root));
        assert!(is_sensitive(root, &full(".env")));
        assert!(is_sensitive(root, &full(".git/config")));
        // Outside the project: always asks.
        let outside = root.parent().unwrap().join("x.js");
        assert!(is_sensitive(root, &outside.to_string_lossy()));
        if cfg!(windows) {
            assert!(!is_sensitive(root, &full("src/app.js").to_lowercase()));
            assert!(is_sensitive(root, &full("notes.txt:stream")));
        }
    }

    #[test]
    fn grants_given_at_the_same_moment_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg").join("write-access.json");
        let folders: Vec<PathBuf> = (0..16).map(|i| dir.path().join(format!("p{i}"))).collect();
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
        }
        std::thread::scope(|scope| {
            for folder in &folders {
                scope.spawn(|| set_in(&file, folder, true).unwrap());
            }
        });
        for folder in &folders {
            assert!(granted_in(&file, folder), "{}", folder.display());
        }
    }

    #[test]
    fn a_damaged_list_is_kept_beside_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("write-access.json");
        let a = dir.path().join("a");
        std::fs::create_dir(&a).unwrap();
        std::fs::write(&file, "[\"x\", ").unwrap();
        set_in(&file, &a, true).unwrap();
        assert!(granted_in(&file, &a));
        let bad = dir.path().join("write-access.json.bad");
        assert_eq!(std::fs::read_to_string(bad).unwrap(), "[\"x\", ");
    }

    #[test]
    #[cfg(unix)]
    fn a_link_to_a_sensitive_folder_asks_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::os::unix::fs::symlink(dir.path().join(".git"), dir.path().join("data")).unwrap();
        assert!(is_sensitive(dir.path(), "data/notes.txt"));
    }

    #[test]
    fn grants_persist_per_folder_and_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg").join("write-access.json");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        assert!(!granted_in(&file, &a));
        set_in(&file, &a, true).unwrap();
        set_in(&file, &a, true).unwrap();
        assert!(granted_in(&file, &a));
        assert!(!granted_in(&file, &b));
        assert!(!granted_in(&file, dir.path()));
        set_in(&file, &a, false).unwrap();
        assert!(!granted_in(&file, &a));
    }

    #[test]
    fn machines_are_kept_per_folder_and_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg").join("machine-access.json");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        set_machine_in(&file, &a, "ssh:user@10.0.0.5", true).unwrap();
        set_machine_in(&file, &a, "ssh:user@10.0.0.5", true).unwrap();
        set_machine_in(&file, &a, "desktop:10.0.0.6", true).unwrap();
        assert_eq!(
            machines_in(&file, &a),
            vec!["ssh:user@10.0.0.5", "desktop:10.0.0.6"]
        );
        assert!(machines_in(&file, &b).is_empty());
        set_machine_in(&file, &a, "ssh:user@10.0.0.5", false).unwrap();
        assert_eq!(machines_in(&file, &a), vec!["desktop:10.0.0.6"]);
        set_machine_in(&file, &a, "desktop:10.0.0.6", false).unwrap();
        assert!(load_machines(&file).is_empty());
    }

    #[test]
    fn only_single_destinations_are_kept_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("machine-access.json");
        let a = dir.path().join("a");
        std::fs::create_dir(&a).unwrap();
        for key in ["program:powershell", "ssh:", "[\"rm\",\"x\"]", "tool:web"] {
            assert!(set_machine_in(&file, &a, key, true).is_err(), "{key}");
        }
        for key in [
            "ssh:user@10.0.0.5",
            "desktop:10.0.0.6",
            "own-network:10.0.0.7",
            "own-network-send:10.0.0.7",
        ] {
            assert!(set_machine_in(&file, &a, key, true).is_ok(), "{key}");
        }
    }

    #[test]
    fn broad_folders_cannot_be_granted() {
        let home = crate::paths::home_dir().unwrap();
        for p in home.ancestors() {
            assert!(!can_grant(p, "notes.txt"), "{}", p.display());
        }
        assert!(!can_grant(Path::new(""), "notes.txt"));
    }
}
