//! Workspace file tools for chat turns: the model can read, list and write
//! files inside the opened workspace folder instead of pasting code into
//! the conversation.
//!
//! Path safety: every model-supplied path is resolved LEXICALLY against the
//! workspace root — absolute paths and `..` components are rejected before
//! any filesystem call — and then checked against the filesystem: the target
//! (or, for a write target that does not exist yet, its deepest existing
//! ancestor) must resolve inside the workspace, and the target itself must
//! not be a symlink. A planted link like `docs/secret -> /etc` therefore
//! cannot make a turn read or write outside the folder the user opened.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::providers::ToolSpec;

/// Read cap per tool result: enough for one source file, bounded so a model
/// cannot flood its own context (or ours) with a whole directory dump.
const MAX_READ_BYTES: usize = 64 * 1024;
/// Write cap: a single generated source file, not a blob dump.
const MAX_WRITE_BYTES: usize = 1024 * 1024;
/// Directory listing cap (names only, sorted).
const MAX_LIST_ENTRIES: usize = 500;

/// The tool set offered to the model when a workspace is open.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read a text file from the opened workspace. \
                          `path` is relative to the workspace root."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write_file".to_string(),
            description: "Create or overwrite a text file in the opened workspace. \
                          Parent directories are created. `path` is relative to the \
                          workspace root; `content` is the full file content."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" },
                    "content": { "type": "string", "description": "Full file content" }
                },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "list_dir".to_string(),
            description: "List the entries of a directory in the opened workspace. \
                          `path` is relative to the workspace root (\".\" for the root)."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory relative to the workspace root" }
                },
                "required": ["path"]
            }),
        },
    ]
}

/// Resolve a model-supplied relative path inside the workspace root.
/// Lexical first (`..` and absolute paths are rejected outright), then a
/// filesystem guard: the target — or its deepest existing ancestor when the
/// target does not exist yet — must canonicalise inside the workspace, and
/// the target itself must not be a symlink.
///
/// `pub(crate)`: the Phase 3a search tool scopes its walk through the same
/// gate, so a search root can never leave the opened folder either.
pub(crate) fn resolve_in_root(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let given = Path::new(rel);
    if given.is_absolute() {
        return Err("path must be relative to the workspace root".to_string());
    }
    let mut out = PathBuf::from(root);
    for component in given.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => return Err("path must not contain '..'".to_string()),
            _ => return Err("unsupported path component".to_string()),
        }
    }
    // A symlink target is refused outright: following it would let a planted
    // link inside the workspace read or write through it. (The root itself
    // may be a symlink — the user chose to open it that way.)
    if out != root
        && out
            .symlink_metadata()
            .map(|m| m.is_symlink())
            .unwrap_or(false)
    {
        return Err(format!(
            "path {rel} is a symlink — symlinks are not followed"
        ));
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("cannot resolve the workspace root: {e}"))?;
    let mut probe = out.as_path();
    loop {
        if let Ok(canon) = probe.canonicalize() {
            if !canon.starts_with(&root_canon) {
                return Err(format!("path {rel} leaves the workspace"));
            }
            return Ok(out);
        }
        // Not on disk yet (a write target): check the deepest existing
        // ancestor instead, which is where create_dir_all would start.
        match probe.parent() {
            Some(parent) if parent != probe => {
                // A symlink component on the way — even a dangling one — is
                // refused: writes through it could land outside the workspace.
                if probe
                    .symlink_metadata()
                    .map(|m| m.is_symlink())
                    .unwrap_or(false)
                {
                    return Err(format!(
                        "path {rel} is a symlink — symlinks are not followed"
                    ));
                }
                probe = parent;
            }
            _ => return Err(format!("cannot resolve path {rel}")),
        }
    }
}

fn arg_path(args: &Value) -> Result<&str, String> {
    args.get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'path' argument".to_string())
}

/// Executes one tool call; the returned string is fed back to the model as
/// the tool result (errors included, as text — the loop keeps going).
pub fn execute(name: &str, arguments: &str, root: &Path) -> Result<String, String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    match name {
        "read_file" => read_file(&args, root),
        "write_file" => write_file(&args, root),
        "list_dir" => list_dir(&args, root),
        other => Err(format!("unknown tool: {other}")),
    }
}

fn read_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_in_root(root, arg_path(args)?)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut text = bytes;
    let truncated = text.len() > MAX_READ_BYTES;
    if truncated {
        text.truncate(MAX_READ_BYTES);
    }
    let body = String::from_utf8_lossy(&text).into_owned();
    Ok(if truncated {
        format!("{body}\n[truncated at {MAX_READ_BYTES} bytes]")
    } else {
        body
    })
}

/// The scratch prefix agent working files carry (plans, probes, workflow
/// JSON, notes). A write whose target sits DIRECTLY at the workspace root
/// with this prefix — or another scratch-looking name (below) — is
/// redirected into `<root>/.norn/` so the project itself stays clean (user
/// ask 2026-12-10); deeper paths are real project files and stay put.
const SCRATCH_PREFIX: &str = ".agent-";

/// True when a root-level file name looks like agent scratch rather than a
/// project file: the `.agent-` prefix, plus the debug/probe/tmp names a
/// debugging model keeps writing next to the project (debug3.rs landed at
/// the root — user report 2026-12-10). Only ever checked for names sitting
/// DIRECTLY at the workspace root, never for subdirectory files.
fn looks_like_scratch(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with(SCRATCH_PREFIX)
        || n.starts_with("debug")
        || n.starts_with("scratch")
        || n.starts_with("probe")
        || n.starts_with("tmp")
}

/// Redirect one scratch write out of the workspace root into `.norn/`,
/// making sure the directory and its `.gitignore` entry exist. Returns the
/// redirected path.
fn park_scratch(root: &Path, name: &str) -> Result<PathBuf, String> {
    let norn = root.join(".norn");
    std::fs::create_dir_all(&norn).map_err(|e| format!("cannot create {}: {e}", norn.display()))?;
    ensure_norn_gitignored(root)?;
    Ok(norn.join(name))
}

/// Append `.norn/` to the project's .gitignore once, so the scratch dir
/// never dirties `git status`; a missing .gitignore gets one created with
/// just that entry.
fn ensure_norn_gitignored(root: &Path) -> Result<(), String> {
    let path = root.join(".gitignore");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let has_entry = existing
        .lines()
        .map(str::trim)
        .any(|l| l == ".norn/" || l == ".norn" || l == "/.norn" || l == "/.norn/");
    if has_entry {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".norn/\n");
    std::fs::write(&path, updated).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Where a write_file call will land and what it will write, without touching
/// the disk: the backup of the old version is taken from there.
pub(crate) fn write_plan(arguments: &str, root: &Path) -> Result<(PathBuf, String), String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    let given = resolve_in_root(root, arg_path(&args)?)?;
    let path = match (given.parent() == Some(root), given.file_name()) {
        (true, Some(name)) if looks_like_scratch(&name.to_string_lossy()) => {
            root.join(".norn").join(name)
        }
        _ => given,
    };
    let content = args.get("content").and_then(Value::as_str).unwrap_or("");
    Ok((path, content.to_string()))
}

fn write_file(args: &Value, root: &Path) -> Result<String, String> {
    let given = resolve_in_root(root, arg_path(args)?)?;
    let mut redirected_from: Option<PathBuf> = None;
    let path = match (given.parent() == Some(root), given.file_name()) {
        (true, Some(name)) if looks_like_scratch(&name.to_string_lossy()) => {
            let parked = park_scratch(root, &name.to_string_lossy())?;
            redirected_from = Some(given.clone());
            parked
        }
        _ => given,
    };
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'content' argument".to_string())?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "content exceeds the {MAX_WRITE_BYTES} byte write cap"
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    // Atomic: write a sibling temp file, then rename over the target, so a
    // crash mid-write cannot leave a half-written source file.
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(root))
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), content)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let written = path.display().to_string();
    temp.persist(path)
        .map_err(|e| format!("cannot replace {written}: {e}"))?;
    let note = match &redirected_from {
        Some(orig) => format!(
            " (scratch write redirected from {} to .norn/ — keep future \
             working files in .norn/)",
            orig.display()
        ),
        None => String::new(),
    };
    Ok(format!("wrote {} bytes to {written}{note}", content.len()))
}

fn list_dir(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_in_root(root, arg_path(args)?)?;
    let entries =
        std::fs::read_dir(&path).map_err(|e| format!("cannot list {}: {e}", path.display()))?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| {
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                format!("{}/", e.file_name().to_string_lossy())
            } else {
                e.file_name().to_string_lossy().into_owned()
            }
        })
        .collect();
    names.sort();
    names.truncate(MAX_LIST_ENTRIES);
    if names.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    Ok(names.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path gate is the only thing between a model and the rest of the
    /// disk: pin the rejects and the accepts.
    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(resolve_in_root(root, "../etc/passwd").is_err());
        assert!(resolve_in_root(root, "/etc/passwd").is_err());
        assert!(resolve_in_root(root, "a/../../b").is_err());
        assert_eq!(
            resolve_in_root(root, "src/app.js").unwrap(),
            root.join("src/app.js")
        );
        assert_eq!(resolve_in_root(root, ".").unwrap(), PathBuf::from(root));
    }

    /// A symlink planted inside the workspace must never carry a model-supplied
    /// path outside it — read, list or write (Phase 2f review).
    #[test]
    #[cfg(unix)]
    fn planted_symlinks_cannot_escape_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        let outside = dir.path().join("outside");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "crown jewels").unwrap();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("docs/leak")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("docs/dirlink")).unwrap();
        // Dangling symlink: refused even though it does not resolve yet.
        std::os::unix::fs::symlink("/nope/nowhere", root.join("docs/dangling")).unwrap();

        assert!(
            execute(
                "read_file",
                &json!({ "path": "docs/leak" }).to_string(),
                &root
            )
            .unwrap_err()
            .contains("symlink")
        );
        assert!(
            execute(
                "list_dir",
                &json!({ "path": "docs/dirlink" }).to_string(),
                &root
            )
            .is_err()
        );
        assert!(
            execute(
                "write_file",
                &json!({ "path": "docs/dirlink/evil.sh", "content": "#!/bin/sh" }).to_string(),
                &root
            )
            .is_err()
        );
        assert!(
            execute(
                "write_file",
                &json!({ "path": "docs/dangling/x", "content": "x" }).to_string(),
                &root
            )
            .is_err()
        );
        // Inside the workspace still works through the same call shape.
        std::fs::write(root.join("docs/ok.txt"), "fine").unwrap();
        assert_eq!(
            execute(
                "read_file",
                &json!({ "path": "docs/ok.txt" }).to_string(),
                &root
            )
            .unwrap(),
            "fine"
        );
    }

    /// write_file creates parent dirs and persists content readable by
    /// read_file — the round trip a generation turn relies on.
    #[test]
    fn write_then_read_roundtrip_creates_parents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let args = json!({ "path": "site/index.html", "content": "<h1>hi</h1>" });
        let wrote = execute("write_file", &args.to_string(), root).unwrap();
        assert!(wrote.replace('\\', "/").contains("site/index.html"));
        let read = execute(
            "read_file",
            &json!({ "path": "site/index.html" }).to_string(),
            root,
        )
        .unwrap();
        assert_eq!(read, "<h1>hi</h1>");
        let listed = execute("list_dir", &json!({ "path": "site" }).to_string(), root).unwrap();
        assert_eq!(listed, "index.html");
    }

    /// Scratch writes at the workspace root park in `.norn/` (and the git
    /// ignore entry lands once); real project files stay where they are.
    #[test]
    fn scratch_writes_park_in_norn_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let wrote = execute(
            "write_file",
            &json!({ "path": ".agent-plan.md", "content": "plan" }).to_string(),
            root,
        )
        .unwrap();
        assert!(wrote.contains(".norn/"));
        assert!(root.join(".norn").join(".agent-plan.md").exists());
        assert!(!root.join(".agent-plan.md").exists());
        assert!(
            std::fs::read_to_string(root.join(".gitignore"))
                .unwrap()
                .contains(".norn/")
        );

        execute(
            "write_file",
            &json!({ "path": "src/lib.rs", "content": "x" }).to_string(),
            root,
        )
        .unwrap();
        assert!(root.join("src").join("lib.rs").exists());

        // The gitignore entry is idempotent across scratch writes.
        execute(
            "write_file",
            &json!({ "path": ".agent-two.md", "content": "y" }).to_string(),
            root,
        )
        .unwrap();
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(gi.matches(".norn/").count(), 1);
    }

    #[test]
    fn scratch_names_cover_debug_files_at_the_root() {
        assert!(looks_like_scratch(".agent-plan.md"));
        assert!(looks_like_scratch("debug3.rs"));
        assert!(looks_like_scratch("DEBUG.log"));
        assert!(looks_like_scratch("scratch.rs"));
        assert!(looks_like_scratch("probe.py"));
        assert!(looks_like_scratch("tmp_out.json"));
        // Real project files keep their root names.
        assert!(!looks_like_scratch("main.rs"));
        assert!(!looks_like_scratch("Cargo.toml"));
        assert!(!looks_like_scratch("README.md"));
    }
}
