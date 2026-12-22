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
/// Largest file edit_file changes.
const MAX_EDIT_BYTES: u64 = 5 * 1024 * 1024;
/// Directory listing cap (names only, sorted).
const MAX_LIST_ENTRIES: usize = 500;

/// The tool set offered to the model when a workspace is open.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read a text file from the opened workspace. \
                          `path` is relative to the workspace root. A long file comes in \
                          parts: `offset` is the first line to return (1-based), `limit` \
                          the number of lines."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" },
                    "offset": { "type": "integer", "description": "First line to return, from 1" },
                    "limit": { "type": "integer", "description": "Number of lines to return" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write_file".to_string(),
            description: "Create a text file in the opened workspace, or replace one \
                          completely. To change part of a file use edit_file. Parent directories are created. `path` is relative to the \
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
            name: "edit_file".to_string(),
            description: "Change part of an existing text file in the opened workspace: \
                          `old_text` is replaced by `new_text`, the rest of the file stays. \
                          `old_text` must be copied exactly, indentation included, and occur \
                          once; add surrounding lines until it does, or set `replace_all`. \
                          Read the file first."
                .to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root" },
                    "old_text": { "type": "string", "description": "The exact text to replace" },
                    "new_text": { "type": "string", "description": "The text to put in its place" },
                    "replace_all": { "type": "boolean", "description": "Replace every occurrence (default false)" }
                },
                "required": ["path", "old_text", "new_text"]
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
    // An absolute path into the workspace is taken as the relative one it
    // names; it passes every check below like any other.
    let given = given.strip_prefix(root).unwrap_or(given);
    if given.is_absolute() || given.has_root() {
        return Err(format!(
            "path must be relative to the workspace root: `{rel}` is absolute. \
             Name the file from the root, like `src/app.js`"
        ));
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
        "write_file" | "edit_file" => write_file(name, arguments, root),
        "list_dir" => list_dir(&args, root),
        other => Err(format!("unknown tool: {other}")),
    }
}

fn read_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_in_root(root, arg_path(args)?)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let first = arg_count(args, "offset").unwrap_or(1).max(1);
    let limit = arg_count(args, "limit").unwrap_or(usize::MAX).max(1);
    let total = text.lines().count();
    if first > total && first > 1 {
        return Err(format!("the file has only {total} lines"));
    }
    let mut out = String::new();
    let mut last = first - 1;
    for line in text.split_inclusive('\n').skip(first - 1).take(limit) {
        if out.len() + line.len() > MAX_READ_BYTES {
            if out.is_empty() {
                // One line longer than a whole read. Offset counts lines, so
                // the tail of this line cannot be read back; the cut says how
                // much is missing instead of pretending the line was whole.
                let cut = line.floor_char_boundary(MAX_READ_BYTES);
                out.push_str(&line[..cut]);
                out.push_str(&format!(
                    "\n[this line is {} bytes; the first {cut} are shown, \
                     the rest of the line cannot be read back]",
                    line.len()
                ));
                last += 1;
            }
            break;
        }
        out.push_str(line);
        last += 1;
    }
    if last < total {
        out.push_str(&format!(
            "\n[lines {first}-{last} of {total}; read on with offset {}]",
            last + 1
        ));
    }
    Ok(out)
}

/// A number argument; some models send it as text.
fn arg_count(args: &Value, name: &str) -> Option<usize> {
    let value = args.get(name)?;
    let n = value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())?;
    usize::try_from(n).ok()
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

/// Where a write call will land and what the file will hold then, without
/// touching the disk: the card's diff and the backup are taken from it.
pub(crate) fn write_plan(
    name: &str,
    arguments: &str,
    root: &Path,
) -> Result<(PathBuf, String), String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    let given = resolve_in_root(root, arg_path(&args)?)?;
    let path = match (given.parent() == Some(root), given.file_name()) {
        // A file that is already there is the project's own (debug.js,
        // tmpl.html): it is edited where it lies, only new scratch parks.
        (true, Some(file))
            if looks_like_scratch(&file.to_string_lossy()) && given.symlink_metadata().is_err() =>
        {
            root.join(".norn").join(file)
        }
        _ => given,
    };
    let text_arg = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing or invalid '{key}' argument"))
    };
    if name == "edit_file" {
        let size = std::fs::metadata(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?
            .len();
        if size > MAX_EDIT_BYTES {
            return Err(format!(
                "the file exceeds the {MAX_EDIT_BYTES} byte edit cap"
            ));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let old = String::from_utf8(bytes)
            .map_err(|_| "the file is not UTF-8 text and cannot be edited".to_string())?;
        let all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next = replace_in(&old, text_arg("old_text")?, text_arg("new_text")?, all)?;
        return Ok((path, next));
    }
    let content = text_arg("content")?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "content exceeds the {MAX_WRITE_BYTES} byte write cap"
        ));
    }
    // A model that read only the start of a file would drop the rest.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_READ_BYTES as u64) {
        return Err(
            "this file is too long to be replaced as a whole; change it with edit_file".to_string(),
        );
    }
    Ok((path, content.to_string()))
}

fn replace_in(text: &str, old: &str, new: &str, all: bool) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_text is empty".to_string());
    }
    // Models write plain line feeds; a Windows file keeps its own line ends.
    let windows = text.contains("\r\n") && !text.replace("\r\n", "").contains('\n');
    let fit = |s: &str| {
        if windows {
            s.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            s.to_string()
        }
    };
    let (old, new) = (fit(old), fit(new));
    if old == new {
        return Err("old_text and new_text are the same".to_string());
    }
    match text.matches(&old).count() {
        0 => Err(
            "old_text was not found in the file; read it again and copy the text exactly"
                .to_string(),
        ),
        n if n > 1 && !all => Err(format!(
            "old_text occurs {n} times in the file; add surrounding lines or set replace_all"
        )),
        _ => Ok(text.replace(&old, &new)),
    }
}

fn write_file(name: &str, arguments: &str, root: &Path) -> Result<String, String> {
    let (path, content) = write_plan(name, arguments, root)?;
    let scratch = path.parent() == Some(root.join(".norn").as_path())
        && path
            .file_name()
            .is_some_and(|f| looks_like_scratch(&f.to_string_lossy()));
    if scratch && let Some(file) = path.file_name() {
        park_scratch(root, &file.to_string_lossy())?;
    }
    let parent = path.parent().unwrap_or(root);
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    // Atomic: write a sibling temp file, then rename over the target, so a
    // crash mid-write cannot leave a half-written source file.
    let temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), &content)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    // A script stays executable.
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(&path) {
        let _ = std::fs::set_permissions(temp.path(), meta.permissions());
    }
    let written = path.display().to_string();
    temp.persist(&path)
        .map_err(|e| format!("cannot replace {written}: {e}"))?;
    let note = if scratch {
        " (scratch files belong in .norn/ — keep future working files in .norn/)"
    } else {
        ""
    };
    Ok(if name == "edit_file" {
        format!("changed {written}{note}")
    } else {
        format!("wrote {} bytes to {written}{note}", content.len())
    })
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
        assert!(resolve_in_root(root, "/workspace/src/app.js").is_err());
        // An absolute path into the workspace names the same file.
        let inside = root.join("src").join("app.js");
        assert_eq!(
            resolve_in_root(root, inside.to_str().unwrap()).unwrap(),
            inside
        );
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

    #[test]
    fn an_edit_changes_one_place_and_keeps_the_line_ends() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "eins\r\nzwei ü\r\ndrei\r\nzwei ü\r\n").unwrap();
        let edit = |old: &str, new: &str, all: bool| {
            let args =
                json!({ "path": "a.txt", "old_text": old, "new_text": new, "replace_all": all });
            execute("edit_file", &args.to_string(), dir.path())
        };
        edit("eins\nzwei ü", "eins\nneu\n2", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "eins\r\nneu\r\n2\r\ndrei\r\nzwei ü\r\n"
        );
        assert!(edit("fehlt", "x", false).unwrap_err().contains("not found"));
        assert!(edit("i", "x", false).unwrap_err().contains("times"));
        assert!(edit("", "x", false).is_err());
        edit("ei", "EI", true).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("EIns\r\n"));
        let gone = json!({ "path": "b.txt", "old_text": "a", "new_text": "b" });
        assert!(execute("edit_file", &gone.to_string(), dir.path()).is_err());
    }

    #[test]
    fn a_long_file_is_read_in_parts_and_not_replaced_blindly() {
        let dir = tempfile::tempdir().unwrap();
        let text: String = (1..=20_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.path().join("long.txt"), &text).unwrap();
        let read = |args: Value| execute("read_file", &args.to_string(), dir.path());
        let part = read(json!({ "path": "long.txt", "offset": 5, "limit": "2" })).unwrap();
        assert!(part.starts_with("line 5\nline 6\n\n[lines 5-6 of 20000; read on with offset 7]"));
        let mut seen = 0;
        while seen < 20_000 {
            let part = read(json!({ "path": "long.txt", "offset": seen + 1 })).unwrap();
            seen += part.lines().filter(|l| l.starts_with("line ")).count();
        }
        assert_eq!(seen, 20_000);
        assert!(read(json!({ "path": "long.txt", "offset": 30_000 })).is_err());
        let write = json!({ "path": "long.txt", "content": "x" });
        let err = execute("write_file", &write.to_string(), dir.path()).unwrap_err();
        assert!(err.contains("edit_file"), "{err}");
    }

    #[test]
    fn a_line_longer_than_a_whole_read_is_cut_on_a_char_boundary() {
        let dir = tempfile::tempdir().unwrap();
        // 65535 ASCII bytes, then a two-byte character: the cut at 65536 must
        // land before the character, not inside it.
        let text = format!("{}ü\nsecond\n", "a".repeat(MAX_READ_BYTES - 1));
        std::fs::write(dir.path().join("cut.txt"), &text).unwrap();
        let out = execute(
            "read_file",
            &json!({ "path": "cut.txt" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.starts_with(&"a".repeat(MAX_READ_BYTES - 1)));
        assert!(!out.contains('\u{fffd}'));
        // The cut says what is missing; the continuation still reaches line 2.
        assert!(out.contains("cannot be read back"));
        assert!(out.contains("read on with offset 2"));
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

        // A root file with a scratch-looking name that already exists is a
        // project file: written and edited in place.
        std::fs::write(root.join("debug.js"), "old").unwrap();
        execute(
            "edit_file",
            &json!({ "path": "debug.js", "old_text": "old", "new_text": "new" }).to_string(),
            root,
        )
        .unwrap();
        execute(
            "write_file",
            &json!({ "path": "tmpl.html", "content": "first" }).to_string(),
            root,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("debug.js")).unwrap(),
            "new"
        );
        assert!(!root.join(".norn").join("debug.js").exists());
        assert!(root.join(".norn").join("tmpl.html").exists());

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
