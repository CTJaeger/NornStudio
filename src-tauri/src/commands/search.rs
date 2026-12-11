//! Workspace content search (Phase 3a): the model can regex-search the opened
//! workspace instead of reading every file to find a symbol.
//!
//! Safety posture mirrors the file tools: the search root is resolved through
//! `file_tools::resolve_in_root` (lexical + symlink guard, so a scope can never
//! leave the folder), the walk never follows symlinks, `.gitignore`/hidden
//! entries are skipped, binary files are skipped, and every bound (pattern
//! length, matches, result bytes, files scanned, per-file size) is capped so a
//! model cannot flood its own context or hang the turn on a huge tree. The
//! `regex` crate compiles patterns in linear time, so a model-supplied pattern
//! cannot trigger catastrophic backtracking.
//!
//! Read-only: search is never approval-gated (it changes nothing), unlike
//! write_file / run_command.

use std::path::Path;

use serde_json::{Value, json};

use crate::commands::file_tools::resolve_in_root;
use crate::providers::ToolSpec;

/// Longest pattern the model may supply.
const MAX_PATTERN_CHARS: usize = 512;
/// Most matching lines returned in one call.
const MAX_MATCHES: usize = 200;
/// Total returned bytes (path:line: text lines included).
const MAX_RESULT_BYTES: usize = 64 * 1024;
/// Per-file read cap; the walker skips anything larger.
const MAX_FILE_SCAN: u64 = 1024 * 1024;
/// Files inspected before the walk gives up (bounds runtime on huge trees).
const MAX_FILES_SCANNED: usize = 50_000;

/// The tool offered to the model when a workspace is open.
pub fn tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "search".to_string(),
        description: "Regex-search the opened workspace and return matching \
                      lines as `path:line: text`. `pattern` is a Rust regex; \
                      `path` optionally scopes the search to a subdirectory \
                      (relative to the workspace root); `case_insensitive` \
                      (default false) matches case-insensitively. Gitignored \
                      and hidden files are skipped. Read-only."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regex pattern to find" },
                "path": { "type": "string", "description": "Optional subdirectory to scope the search" },
                "case_insensitive": { "type": "boolean", "description": "Match ignoring case (default false)" }
            },
            "required": ["pattern"]
        }),
    }]
}

/// Executes one tool call; same shape as the file tools so the chat loop can
/// dispatch both through one branch.
pub fn execute(name: &str, arguments: &str, root: &Path) -> Result<String, String> {
    let args: Value =
        serde_json::from_str(arguments).map_err(|e| format!("invalid arguments: {e}"))?;
    match name {
        "search" => search(&args, root),
        other => Err(format!("unknown tool: {other}")),
    }
}

fn search(args: &Value, root: &Path) -> Result<String, String> {
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'pattern' argument".to_string())?;
    if pattern.is_empty() {
        return Err("pattern is empty".to_string());
    }
    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!(
            "pattern longer than {MAX_PATTERN_CHARS} characters"
        ));
    }
    let scope_rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let scope = resolve_in_root(root, scope_rel)?;
    let case_insensitive = args
        .get("case_insensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let full_pattern = if case_insensitive {
        format!("(?i){pattern}")
    } else {
        pattern.to_string()
    };
    let re = regex::Regex::new(&full_pattern).map_err(|e| format!("invalid pattern: {e}"))?;

    let walker = ignore::WalkBuilder::new(&scope)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        // The opened folder is not necessarily a git repository; without
        // this the ignore crate skips every .gitignore outside one.
        .require_git(false)
        .ignore(true)
        .hidden(true)
        .parents(true)
        .follow_links(false)
        .max_filesize(Some(MAX_FILE_SCAN))
        .build();

    let mut out = String::new();
    let mut matches = 0usize;
    let mut scanned = 0usize;
    let mut truncated_matches = false;
    let mut truncated_bytes = false;
    let mut gave_up = false;

    'files: for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        scanned += 1;
        if scanned > MAX_FILES_SCANNED {
            gave_up = true;
            break;
        }
        let path = entry.path();
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if looks_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (idx, line) in text.lines().enumerate() {
            if re.find(line).is_none() {
                continue;
            }
            matches += 1;
            let rel = path.strip_prefix(root).unwrap_or(path);
            // One spelling everywhere, the one the file tools are called with.
            let rel = rel.display().to_string();
            let rel = if cfg!(windows) {
                rel.replace('\\', "/")
            } else {
                rel
            };
            let piece = format!("{rel}:{}: {}\n", idx + 1, line.trim());
            if out.len() + piece.len() > MAX_RESULT_BYTES {
                truncated_bytes = true;
                break 'files;
            }
            out.push_str(&piece);
            if matches >= MAX_MATCHES {
                truncated_matches = true;
                break 'files;
            }
        }
    }

    if out.is_empty() {
        return Ok("(no matches)".to_string());
    }
    if truncated_matches {
        out.push_str(&format!("\n[truncated at {MAX_MATCHES} matches]"));
    }
    if truncated_bytes {
        out.push_str(&format!("\n[truncated at {MAX_RESULT_BYTES} bytes]"));
    }
    if gave_up {
        out.push_str(&format!("\n[scan gave up after {MAX_FILES_SCANNED} files]"));
    }
    Ok(out)
}

/// A NUL byte in the first chunk marks a binary file: searching it would emit
/// unreadable noise and waste the result budget.
fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// A match comes back as `path:line: text`, workspace-relative.
    #[test]
    fn finds_matching_lines() {
        let dir = ws();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "let x = 1;\nfn main() {}\n").unwrap();
        let out = execute(
            "search",
            &json!({ "pattern": "let x" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("src/a.rs:1:"), "{out}");
        assert!(out.contains("let x = 1;"));
        assert!(!out.contains("main"));
    }

    /// `.gitignore` entries are skipped, so generated/vendored noise never
    /// lands in a result.
    #[test]
    fn respects_gitignore() {
        let dir = ws();
        std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), "needle here\n").unwrap();
        std::fs::write(dir.path().join("kept.txt"), "needle here\n").unwrap();
        let out = execute(
            "search",
            &json!({ "pattern": "needle" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("kept.txt"), "{out}");
        assert!(!out.contains("ignored.txt"), "{out}");
    }

    /// Binary files are skipped, not dumped as noise.
    #[test]
    fn skips_binary_files() {
        let dir = ws();
        std::fs::write(dir.path().join("blob.bin"), [0u8, 1, 2, 0, 255]).unwrap();
        std::fs::write(dir.path().join("text.txt"), "needle\n").unwrap();
        let out = execute(
            "search",
            &json!({ "pattern": "needle" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("text.txt"), "{out}");
        assert!(!out.contains("blob.bin"), "{out}");
    }

    /// Case sensitivity is on by default and `case_insensitive` flips it.
    #[test]
    fn case_sensitivity_toggle() {
        let dir = ws();
        std::fs::write(dir.path().join("a.txt"), "Needle\n").unwrap();
        let strict = execute(
            "search",
            &json!({ "pattern": "needle" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(strict, "(no matches)");
        let loose = execute(
            "search",
            &json!({ "pattern": "needle", "case_insensitive": true }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(loose.contains("a.txt:1:"), "{loose}");
    }

    /// An invalid or oversized pattern is refused, and a traversal scope never
    /// leaves the workspace.
    #[test]
    fn refuses_bad_pattern_and_escape() {
        let dir = ws();
        assert!(execute("search", &json!({ "pattern": "[" }).to_string(), dir.path()).is_err());
        let long = "a".repeat(MAX_PATTERN_CHARS + 1);
        assert!(
            execute(
                "search",
                &json!({ "pattern": long }).to_string(),
                dir.path()
            )
            .is_err()
        );
        assert!(
            execute(
                "search",
                &json!({ "pattern": "x", "path": "../outside" }).to_string(),
                dir.path()
            )
            .is_err()
        );
    }
}
