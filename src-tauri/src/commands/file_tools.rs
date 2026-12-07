//! Workspace file tools for chat turns: the model can read, list and write
//! files inside the opened workspace folder instead of pasting code into
//! the conversation.
//!
//! Path safety: every model-supplied path is resolved LEXICALLY against the
//! workspace root — absolute paths and `..` components are rejected before
//! any filesystem call — so a turn can never read or write outside the
//! folder the user opened.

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
/// Lexical only (no symlink resolution): `..` and absolute paths are
/// rejected outright, so nothing leaves the opened folder.
fn resolve_in_root(root: &Path, rel: &str) -> Result<PathBuf, String> {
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
    Ok(out)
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

fn write_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_in_root(root, arg_path(args)?)?;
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
    Ok(format!("wrote {} bytes to {written}", content.len()))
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
        let root = Path::new("/workspace");
        assert!(resolve_in_root(root, "../etc/passwd").is_err());
        assert!(resolve_in_root(root, "/etc/passwd").is_err());
        assert!(resolve_in_root(root, "a/../../b").is_err());
        assert_eq!(
            resolve_in_root(root, "src/app.js").unwrap(),
            PathBuf::from("/workspace/src/app.js")
        );
        assert_eq!(
            resolve_in_root(root, ".").unwrap(),
            PathBuf::from("/workspace")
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
        assert!(wrote.contains("site/index.html"));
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
}
