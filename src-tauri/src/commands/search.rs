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
                      (default false) matches case-insensitively; `glob` \
                      keeps only files whose name (or, with a `/`, path) \
                      matches, e.g. `*.rs`; `context` adds up to 5 lines \
                      before and after each match (shown as `path-line- \
                      text`). Gitignored and hidden files are skipped. \
                      Read-only."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regex pattern to find" },
                "path": { "type": "string", "description": "Optional subdirectory to scope the search" },
                "case_insensitive": { "type": "boolean", "description": "Match ignoring case (default false)" },
                "glob": { "type": "string", "description": "Optional file filter, e.g. *.rs or src/**/*.ts" },
                "context": { "type": "integer", "description": "Lines shown before and after each match (0-5, default 0)" }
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

/// The text files of a folder that are the project's own.
fn files_in(scope: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(scope)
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
        // The same search gives the same answer, whatever order the file
        // system lists a folder in.
        .sort_by_file_name(|a, b| a.cmp(b))
        .build()
}

#[derive(serde::Serialize)]
pub struct FoundLine {
    line: usize,
    text: String,
}

#[derive(serde::Serialize)]
pub struct FoundFile {
    path: String,
    /// Relative to the project.
    shown: String,
    hits: Vec<FoundLine>,
}

#[derive(serde::Serialize)]
pub struct Found {
    files: Vec<FoundFile>,
    truncated: bool,
}

/// Longest line shown in the results.
const MAX_SHOWN_CHARS: usize = 300;

fn find_in_project(
    root: &Path,
    query: &str,
    match_case: bool,
    regex: bool,
) -> Result<Found, String> {
    if query.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!(
            "pattern longer than {MAX_PATTERN_CHARS} characters"
        ));
    }
    let pattern = if regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!match_case)
        .build()
        .map_err(|e| e.to_string())?;
    let mut found = Found {
        files: Vec::new(),
        truncated: false,
    };
    let mut left = MAX_MATCHES * 5;
    let files = files_in(root)
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()));
    for (n, entry) in files.enumerate() {
        if left == 0 || n == MAX_FILES_SCANNED {
            found.truncated = true;
            break;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        let Some(text) = text_of(&bytes) else {
            continue;
        };
        let hits: Vec<FoundLine> = text
            .lines()
            .enumerate()
            .filter(|(_, text)| re.is_match(text))
            .take(left)
            .map(|(i, text)| FoundLine {
                line: i + 1,
                text: text.trim().chars().take(MAX_SHOWN_CHARS).collect(),
            })
            .collect();
        if hits.is_empty() {
            continue;
        }
        left -= hits.len();
        found.files.push(FoundFile {
            path: crate::commands::fs::plain_path(entry.path()),
            shown: crate::commands::changes::shown_path(root, entry.path()),
            hits,
        });
    }
    found.files.sort_by(|a, b| a.shown.cmp(&b.shown));
    Ok(found)
}

/// The user's search through the open project.
#[tauri::command]
pub async fn project_search(
    root: String,
    query: String,
    match_case: bool,
    regex: bool,
) -> Result<Found, String> {
    tokio::task::spawn_blocking(move || {
        let root = crate::commands::fs::validate_path(&root)?;
        find_in_project(&root, &query, match_case, regex)
    })
    .await
    .map_err(|e| e.to_string())?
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
    let glob = match args.get("glob").and_then(Value::as_str).map(str::trim) {
        Some(g) if !g.is_empty() => Some(glob_regex(g)?),
        _ => None,
    };
    let context = args
        .get("context")
        .and_then(Value::as_u64)
        .map_or(0, |n| n.min(MAX_CONTEXT_LINES) as usize);

    let walker = files_in(&scope);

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
        let rel = path.strip_prefix(root).unwrap_or(path);
        // One spelling everywhere, the one the file tools are called with.
        let rel = rel.display().to_string();
        let rel = if cfg!(windows) {
            rel.replace('\\', "/")
        } else {
            rel
        };
        if let Some((glob, whole_path)) = &glob {
            let name = if *whole_path {
                rel.as_str()
            } else {
                rel.rsplit('/').next().unwrap_or(&rel)
            };
            if !glob.is_match(name) {
                continue;
            }
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let Some(text) = text_of(&bytes) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        // First line of this file that is not in the output yet.
        let mut next = 0usize;
        for (idx, line) in lines.iter().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            matches += 1;
            let from = idx.saturating_sub(context).max(next);
            let mut piece = String::new();
            if context > 0 && !out.is_empty() && (next == 0 || from > next) {
                piece.push_str("--\n");
            }
            for (i, before) in lines.iter().enumerate().take(idx).skip(from) {
                piece.push_str(&format!("{rel}-{}- {}\n", i + 1, shorten(before)));
            }
            piece.push_str(&format!("{rel}:{}: {}\n", idx + 1, shorten(line)));
            next = idx + 1;
            // The lines after, up to the next match: that one is shown as a
            // match of its own.
            for (i, after) in lines.iter().enumerate().skip(idx + 1).take(context) {
                if re.is_match(after) {
                    break;
                }
                piece.push_str(&format!("{rel}-{}- {}\n", i + 1, shorten(after)));
                next = i + 1;
            }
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

    if matches == 0 {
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

/// Most context lines per side the model may ask for.
const MAX_CONTEXT_LINES: u64 = 5;

/// A line as the model's result shows it: one minified line must not use up
/// the whole result (or, longer than it, hide every match).
fn shorten(line: &str) -> String {
    let line = line.trim();
    let mut out: String = line.chars().take(MAX_SHOWN_CHARS).collect();
    if out.len() < line.len() {
        out.push('…');
    }
    out
}

/// A file filter as a regex, and whether it is matched against the whole
/// relative path (it names a folder) or the file name alone. `*` and `?`
/// stay inside one path part, `**` crosses folders.
fn glob_regex(glob: &str) -> Result<(regex::Regex, bool), String> {
    if glob.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!("glob longer than {MAX_PATTERN_CHARS} characters"));
    }
    let glob = glob.replace('\\', "/");
    let glob = glob.trim_start_matches("./");
    let mut re = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    re.push_str("(?:.*/)?");
                } else {
                    re.push_str(".*");
                }
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            c => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    re.push('$');
    let re = regex::RegexBuilder::new(&re)
        .case_insensitive(cfg!(windows))
        .build()
        .map_err(|e| format!("invalid glob: {e}"))?;
    Ok((re, glob.contains('/')))
}

/// A NUL byte in the first chunk marks a binary file: searching it would emit
/// unreadable noise and waste the result budget.
fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// A file's text, or None for a binary file. UTF-16 is read by its byte-order
/// mark (it is full of NUL bytes and would count as binary otherwise); bytes
/// that are no UTF-8 are read as Windows-1252, the encoding of older Windows
/// sources, so their umlauts can be found.
pub(crate) fn text_of(bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| unit(*pair))
            .collect();
        let text = String::from_utf16_lossy(&units);
        (!text.chars().take(8192).any(|c| c == '\0')).then_some(Cow::Owned(text))
    };
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return utf16(rest, u16::from_be_bytes);
    }
    if looks_binary(bytes) {
        return None;
    }
    Some(match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(windows_1252(bytes)),
    })
}

/// Windows-1252 as text. It equals ISO-8859-1 outside 0x80..0x9f; the five
/// bytes the code page leaves undefined stay as their control characters.
pub(crate) fn windows_1252(bytes: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9f => HIGH[usize::from(b - 0x80)],
            _ => char::from(b),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// A match comes back as `path:line: text`, workspace-relative.
    #[test]
    fn the_project_search_takes_text_as_typed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.txt"), "x\n  Foo(1)\nfoo(1)\n").unwrap();
        let find = |q: &str, case: bool, re: bool| find_in_project(dir.path(), q, case, re);
        let found = find("foo(1", false, false).unwrap();
        assert_eq!(found.files[0].shown, "src/a.txt");
        assert_eq!(found.files[0].hits.len(), 2);
        assert_eq!(found.files[0].hits[0].text, "Foo(1)");
        assert_eq!(found.files[0].hits[0].line, 2);
        assert_eq!(find("foo(1", true, false).unwrap().files[0].hits.len(), 1);
        assert!(find("foo(1", false, true).is_err());
        assert!(find("nothing", false, false).unwrap().files.is_empty());
    }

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

    /// A match in a very long line (minified code) is shown shortened, and
    /// the search goes on to the files after it.
    #[test]
    fn a_long_line_neither_hides_matches_nor_ends_the_search() {
        let dir = ws();
        let long = format!("{}needle{}", "x".repeat(40_000), "y".repeat(40_000));
        std::fs::write(dir.path().join("a.min.js"), long).unwrap();
        std::fs::write(dir.path().join("b.txt"), "needle\n").unwrap();
        let out = execute(
            "search",
            &json!({ "pattern": "needle" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("a.min.js:1: xxx"), "{}", &out[..80]);
        assert!(out.contains("b.txt:1: needle"));
        assert!(out.len() < 2000);
    }

    /// UTF-16 files are text, and umlauts in Windows-1252 files are found.
    #[test]
    fn other_encodings_are_searched() {
        let dir = ws();
        let mut utf16 = vec![0xff, 0xfe];
        for unit in "Titel\r\nGröße = 3\r\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(dir.path().join("wide.rc"), utf16).unwrap();
        std::fs::write(dir.path().join("ansi.bas"), b"Dim Gr\xf6\xdfe As Integer\n").unwrap();
        let out = execute(
            "search",
            &json!({ "pattern": "Größe" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("wide.rc:2: Größe = 3"), "{out}");
        assert!(out.contains("ansi.bas:1: Dim Größe As Integer"), "{out}");
        let found = find_in_project(dir.path(), "größe", false, false).unwrap();
        assert_eq!(found.files.len(), 2);
        assert_eq!(windows_1252(b"\x80 \x93x\x94"), "€ “x”");
    }

    /// `glob` narrows the files, `context` adds the lines around a match.
    #[test]
    fn glob_and_context() {
        let dir = ws();
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        std::fs::write(dir.path().join("src/deep/a.rs"), "one\ntwo\nneedle\nfour\n").unwrap();
        std::fs::write(dir.path().join("src/a.txt"), "needle\n").unwrap();
        let run = |args: Value| execute("search", &args.to_string(), dir.path()).unwrap();
        let out = run(json!({ "pattern": "needle", "glob": "*.rs" }));
        assert!(
            out.contains("src/deep/a.rs:3: needle") && !out.contains("a.txt"),
            "{out}"
        );
        let out = run(json!({ "pattern": "needle", "glob": "src/*.txt" }));
        assert!(
            out.contains("src/a.txt:1:") && !out.contains("a.rs"),
            "{out}"
        );
        let out = run(json!({ "pattern": "needle", "glob": "src/**/*.rs" }));
        assert!(out.contains("src/deep/a.rs:3:"), "{out}");
        let out = run(json!({ "pattern": "needle|one", "glob": "*.rs", "context": 1 }));
        assert_eq!(
            out,
            "src/deep/a.rs:1: one\nsrc/deep/a.rs-2- two\nsrc/deep/a.rs:3: needle\nsrc/deep/a.rs-4- four\n"
        );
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
