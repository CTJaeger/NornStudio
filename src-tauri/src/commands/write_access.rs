//! Folder grants. Writing: the folders whose files the model may write without
//! an approval card. Kept in the config dir so a grant outlives the session;
//! the chat composer shows it and takes it back.
//!
//! A grant never covers files that run code on their own or steer the project
//! or its agents (see [`is_sensitive`]) — those ask every time.
//!
//! Commands: a list of its own, for the folders where project work
//! (see `command_guard::Verdict::Project`) runs without a card.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager as _};

use crate::commands::file_tools::resolve_in_root;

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
    if rel_is_sensitive(Path::new(rel)) {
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
    let mut list = load(file);
    list.retain(|k| k != &key);
    if on {
        list.push(key);
    }
    let dir = file.parent().ok_or("no config dir")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let bytes = serde_json::to_vec(&list).map_err(|e| e.to_string())?;
    let temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), bytes).map_err(|e| format!("cannot write temp file: {e}"))?;
    temp.persist(file)
        .map_err(|e| format!("cannot replace {}: {e}", file.display()))?;
    Ok(())
}

const WRITE: &str = "write-access.json";
const COMMANDS: &str = "command-access.json";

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
        ] {
            assert!(!is_sensitive(root, rel), "{rel}");
        }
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
    fn broad_folders_cannot_be_granted() {
        let home = crate::paths::home_dir().unwrap();
        for p in home.ancestors() {
            assert!(!can_grant(p, "notes.txt"), "{}", p.display());
        }
        assert!(!can_grant(Path::new(""), "notes.txt"));
    }
}
