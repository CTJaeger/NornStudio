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

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::providers::ToolSpec;

/// Read cap per tool result: enough for one source file, bounded so a model
/// cannot flood its own context (or ours) with a whole directory dump.
const MAX_READ_BYTES: usize = 64 * 1024;
/// Largest file read_file opens at all: the whole file is held in memory to
/// count its lines, so a dump of gigabytes must not get that far.
const MAX_READ_FILE_BYTES: u64 = 20 * 1024 * 1024;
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
    // An absolute path into the workspace is taken as the relative one it
    // names; it passes every check below like any other.
    let given = below_root(root, rel);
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

/// `rel` without the workspace root in front, when it starts with it. Windows
/// does not tell `d:\projects\app` from `D:\Projects\App`, so neither does
/// this.
pub(crate) fn below_root<'a>(root: &Path, rel: &'a str) -> &'a Path {
    let given = Path::new(rel);
    if let Ok(below) = given.strip_prefix(root) {
        return below;
    }
    if !cfg!(windows) {
        return given;
    }
    let mut rest = given.components();
    for part in root.components() {
        let same = rest.next().is_some_and(|mine| {
            mine.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&part.as_os_str().to_string_lossy())
        });
        if !same {
            return given;
        }
    }
    rest.as_path()
}

/// How a text file is stored, so that a write puts it back the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Charset {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// What is neither: older Windows sources (VB, C#, .ini, .bat).
    Windows1252,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextForm {
    pub charset: Charset,
    /// The file starts with a byte order mark.
    pub bom: bool,
}

impl TextForm {
    /// A new file: UTF-8 without a mark.
    pub(crate) const PLAIN: Self = Self {
        charset: Charset::Utf8,
        bom: false,
    };

    fn name(self) -> &'static str {
        match self.charset {
            Charset::Utf8 => "UTF-8",
            Charset::Utf16Le | Charset::Utf16Be => "UTF-16",
            Charset::Windows1252 => "Windows-1252",
        }
    }
}

/// The bytes 0x80–0x9F of Windows-1252. The five it leaves open map to the
/// control characters of the same number, so every byte comes back as it was.
const WINDOWS_1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}',
    '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}', '\u{178}',
];

/// A file's bytes as text, and how they were stored. Nothing is lost on the
/// way: [`encode_text`] gives the same bytes back. None for what is no text
/// (zero bytes outside UTF-16, broken UTF-16).
pub(crate) fn decode_text(bytes: &[u8]) -> Option<(String, TextForm)> {
    let form = |charset, bom| TextForm { charset, bom };
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let text = std::str::from_utf8(rest).ok()?;
        return Some((text.to_string(), form(Charset::Utf8, true)));
    }
    for (mark, charset) in [
        ([0xFF, 0xFE], Charset::Utf16Le),
        ([0xFE, 0xFF], Charset::Utf16Be),
    ] {
        if let Some(rest) = bytes.strip_prefix(&mark) {
            let (pairs, half) = rest.as_chunks::<2>();
            if !half.is_empty() {
                return None;
            }
            let units = pairs.iter().map(|pair| {
                if charset == Charset::Utf16Le {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            });
            let text: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
            return Some((text, form(charset, true)));
        }
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some((text.to_string(), TextForm::PLAIN));
    }
    if bytes.contains(&0) {
        return None;
    }
    let text = bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => WINDOWS_1252_HIGH[usize::from(b - 0x80)],
            _ => char::from(b),
        })
        .collect();
    Some((text, form(Charset::Windows1252, false)))
}

/// Text as the bytes of a file stored in `form`. Fails for a character the
/// file's character set does not have, instead of writing another in its
/// place.
pub(crate) fn encode_text(text: &str, form: TextForm) -> Result<Vec<u8>, String> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    match form.charset {
        Charset::Utf8 => {
            let mark: &[u8] = if form.bom { &[0xEF, 0xBB, 0xBF] } else { &[] };
            Ok([mark, text.as_bytes()].concat())
        }
        Charset::Utf16Le | Charset::Utf16Be => {
            let little = form.charset == Charset::Utf16Le;
            let mut out = if little {
                vec![0xFF, 0xFE]
            } else {
                vec![0xFE, 0xFF]
            };
            for unit in text.encode_utf16() {
                out.extend(if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            Ok(out)
        }
        Charset::Windows1252 => text
            .chars()
            .map(|c| match u32::from(c) {
                0..=0x7F | 0xA0..=0xFF => Ok(c as u8),
                _ => WINDOWS_1252_HIGH
                    .iter()
                    .position(|high| *high == c)
                    .map(|at| 0x80 + at as u8)
                    .ok_or_else(|| {
                        format!(
                            "this file is stored as Windows-1252, which has no `{c}`: \
                             leave that character out, or ask the user to convert the file to UTF-8"
                        )
                    }),
            })
            .collect(),
    }
}

/// True when every line of the text ends the Windows way.
fn crlf_only(text: &str) -> bool {
    text.contains("\r\n") && !text.replace("\r\n", "").contains('\n')
}

/// A temp file beside `target` that is to become it. On Unix a temp file is
/// the owner's alone: an existing target hands over its rights, a new file
/// gets those any new file gets (the system takes its umask off them).
pub(crate) fn temp_beside(target: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("the path has no parent directory"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(target) {
            let temp = tempfile::NamedTempFile::new_in(parent)?;
            let _ = std::fs::set_permissions(temp.path(), meta.permissions());
            return Ok(temp);
        }
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o666))
            .tempfile_in(parent)
    }
    #[cfg(not(unix))]
    tempfile::NamedTempFile::new_in(parent)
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
    let result = match name {
        "read_file" => read_file(&args, root),
        "write_file" | "edit_file" => write_file(name, arguments, root),
        "list_dir" => list_dir(&args, root),
        other => Err(format!("unknown tool: {other}")),
    };
    // A path that is not there is mostly a near miss: say what is.
    match (result, name) {
        (Err(error), "read_file" | "edit_file" | "list_dir") => {
            let hint = args["path"]
                .as_str()
                .and_then(|rel| missing_hint(root, rel))
                .map(|hint| format!("\n{hint}"))
                .unwrap_or_default();
            Err(format!("{error}{hint}"))
        }
        (result, _) => result,
    }
}

/// How alike two names are, 0 to 1: the share of letter pairs they have in
/// common (Dice). Cheap, and it forgives what a model gets wrong in a name
/// or a line: a letter, an ending, the case.
fn likeness(a: &str, b: &str) -> f64 {
    let pairs = |s: &str| -> Vec<(char, char)> {
        let chars: Vec<char> = s.to_lowercase().chars().collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (a, mut b) = (pairs(a), pairs(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let total = (a.len() + b.len()) as f64;
    let mut shared = 0usize;
    for pair in a {
        if let Some(at) = b.iter().position(|other| *other == pair) {
            b.swap_remove(at);
            shared += 1;
        }
    }
    2.0 * shared as f64 / total
}

/// For a path that does not exist: the files it most likely means, or the
/// first folder of it that is missing. None when the path is there, or when
/// it is no plain path below the root.
fn missing_hint(root: &Path, rel: &str) -> Option<String> {
    /// Entries looked at before the search gives up: a hint must stay cheap.
    const MAX_WALK: usize = 20_000;
    const MAX_SHOWN: usize = 3;
    let given = below_root(root, rel);
    if given.is_absolute()
        || !given
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let target = root.join(given);
    if target.symlink_metadata().is_ok() {
        return None;
    }
    let name = given.file_name()?.to_string_lossy().to_string();
    let shown = |path: &Path| {
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    };
    // The same name elsewhere, then names that are close to it.
    let mut scored: Vec<(f64, String)> = Vec::new();
    let walk = ignore::WalkBuilder::new(root)
        .require_git(false)
        .hidden(false)
        .build();
    for entry in walk.filter_map(Result::ok).take(MAX_WALK) {
        if entry.depth() == 0 {
            continue;
        }
        let found = entry.file_name().to_string_lossy();
        let score = if found.eq_ignore_ascii_case(&name) {
            1.0
        } else {
            likeness(&found, &name)
        };
        if score >= 0.5 {
            scored.push((score, shown(entry.path())));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())));
    scored.truncate(MAX_SHOWN);
    if !scored.is_empty() {
        let names: Vec<String> = scored.into_iter().map(|(_, path)| path).collect();
        return Some(format!("Did you mean: {}", names.join(", ")));
    }
    // Nothing alike: name the first folder that is missing.
    let mut parent = root.to_path_buf();
    for part in given.parent()?.components() {
        let next = parent.join(part);
        if !next.is_dir() {
            let within = if parent == root {
                "the workspace root".to_string()
            } else {
                format!("`{}`", shown(&parent))
            };
            return Some(format!(
                "The folder `{}` does not exist; the nearest one that does is {within}.",
                shown(&next)
            ));
        }
        parent = next;
    }
    None
}

fn read_file(args: &Value, root: &Path) -> Result<String, String> {
    let path = resolve_in_root(root, arg_path(args)?)?;
    let fail = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
    let too_large = |size: u64| {
        format!(
            "{} is {size} bytes, more than read_file opens ({MAX_READ_FILE_BYTES} bytes); \
             search it for what you need instead",
            path.display()
        )
    };
    let size = std::fs::metadata(&path).map_err(fail)?.len();
    if size > MAX_READ_FILE_BYTES {
        return Err(too_large(size));
    }
    // Bounded, so a file that grows while it is read stays under the cap.
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .map_err(fail)?
        .take(MAX_READ_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    if bytes.len() as u64 > MAX_READ_FILE_BYTES {
        return Err(too_large(bytes.len() as u64));
    }
    let binary = || format!("{} is no text file (binary data)", path.display());
    let (text, form) = decode_text(&bytes).ok_or_else(binary)?;
    let utf16 = matches!(form.charset, Charset::Utf16Le | Charset::Utf16Be);
    if !utf16 && bytes[..bytes.len().min(8192)].contains(&0) {
        return Err(binary());
    }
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
    // Read without loss; the model should know a write keeps it that way.
    if form.charset != Charset::Utf8 {
        out.push_str(&format!(
            "\n[stored as {}; edit_file and write_file keep that]",
            form.name()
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
    if n.starts_with(SCRATCH_PREFIX) {
        return true;
    }
    // The word, then the name's end, a dot, a digit, `_` or `-`: `debug3.rs`
    // and `tmp_out.json`, but not `debugger.ts`, `tmpl.html` or `probes.rs`.
    ["debug", "scratch", "probe", "tmp"].iter().any(|word| {
        n.strip_prefix(word).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_digit() || ".-_".contains(c))
        })
    })
}

/// Append `.norn/` to the project's .gitignore once, so the scratch dir
/// never dirties `git status`; a missing .gitignore gets one created with
/// just that entry. Only where git looks at the folder: a project without a
/// repository gets no `.gitignore` out of nowhere.
fn ensure_norn_gitignored(root: &Path) -> Result<(), String> {
    if !root.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(());
    }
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
        // tmp_data.json): it is edited where it lies, only new scratch
        // parks.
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
        let (old, form) = decode_text(&bytes)
            .ok_or_else(|| "the file is not text and cannot be edited".to_string())?;
        let all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next = replace_in(&old, text_arg("old_text")?, text_arg("new_text")?, all)?;
        // Before the card: what the file's character set cannot hold.
        encode_text(&next, form)?;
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
    // Models write plain line feeds; a Windows file keeps its own line ends
    // and its character set.
    if let Some((old, form)) = std::fs::read(&path).ok().and_then(|b| decode_text(&b)) {
        let content = if crlf_only(&old) {
            content.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            content.to_string()
        };
        encode_text(&content, form)?;
        return Ok((path, content));
    }
    Ok((path, content.to_string()))
}

fn replace_in(text: &str, old: &str, new: &str, all: bool) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_text is empty".to_string());
    }
    // Models write plain line feeds; a Windows file keeps its own line ends.
    let windows = crlf_only(text);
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
        0 => replace_across_line_ends(text, &old, &new, all)
            .or_else(|| replace_lookalikes(text, &old, &new, all))
            .or_else(|| replace_but_line_ends(text, &old, &new, all))
            .unwrap_or_else(|| Err(not_found(text, &old))),
        n if n > 1 && !all => Err(format!(
            "old_text occurs {n} times in the file (at {}); add surrounding lines or set \
             replace_all",
            lines_of(text.match_indices(&old).map(|(at, _)| at), text)
        )),
        _ => Ok(text.replace(&old, &new)),
    }
}

/// "line 3, 17 and 40" for the places given as byte offsets.
fn lines_of(places: impl Iterator<Item = usize>, text: &str) -> String {
    const SHOWN: usize = 10;
    let lines: Vec<String> = places
        .map(|at| (text[..at].matches('\n').count() + 1).to_string())
        .collect();
    let more = lines.len().saturating_sub(SHOWN);
    let mut out = format!("line {}", lines[..lines.len() - more].join(", "));
    if more > 0 {
        out.push_str(&format!(" and {more} more"));
    }
    out
}

/// A file with both kinds of line ends: `old` may span lines that end either
/// way. None when the file is not mixed or the text is not there either.
fn replace_across_line_ends(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
) -> Option<Result<String, String>> {
    let mixed = text.contains("\r\n") && !crlf_only(text);
    if !mixed || !old.contains('\n') {
        return None;
    }
    let pattern = old
        .replace("\r\n", "\n")
        .split('\n')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join("\r?\n");
    let pattern = regex::Regex::new(&pattern).ok()?;
    let places: Vec<usize> = pattern.find_iter(text).map(|m| m.start()).collect();
    match places.len() {
        0 => None,
        n if n > 1 && !all => Some(Err(format!(
            "old_text occurs {n} times in the file (at {}); add surrounding lines or set \
             replace_all",
            lines_of(places.into_iter(), text)
        ))),
        _ => Some(Ok(pattern
            .replace_all(text, regex::NoExpand(new))
            .into_owned())),
    }
}

/// A character a model writes in place of the one in the file, or the other
/// way round: curly quotes for straight ones, the dashes, the blanks that
/// are no plain space. One character for one, so places stay the same.
fn plain_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{2032}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => '"',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2007}' | '\u{2009}' | '\u{202F}' => ' ',
        other => other,
    }
}

/// `old` is in the file but for such characters. Only a single place counts
/// (or all of them with `all`): the text there is replaced as it stands.
fn replace_lookalikes(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
) -> Option<Result<String, String>> {
    let plain = |s: &str| s.chars().map(plain_char).collect::<Vec<char>>();
    let (have, want) = (plain(text), plain(old));
    if want.is_empty() || have.len() < want.len() {
        return None;
    }
    let mut places = Vec::new();
    let mut at = 0;
    while at + want.len() <= have.len() {
        if have[at..at + want.len()] == want[..] {
            places.push(at);
            at += want.len();
        } else {
            at += 1;
        }
    }
    match places.len() {
        0 => None,
        n if n > 1 && !all => None,
        _ => {
            let chars: Vec<char> = text.chars().collect();
            let mut out = String::with_capacity(text.len());
            let mut from = 0;
            for place in places {
                out.extend(&chars[from..place]);
                out.push_str(new);
                from = place + want.len();
            }
            out.extend(&chars[from..]);
            Some(Ok(out))
        }
    }
}

/// `old` is in the file but for blanks at the ends of lines, which nobody
/// sees. Only whole lines, and only a single place.
fn replace_but_line_ends(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
) -> Option<Result<String, String>> {
    let _ = all;
    let want: Vec<&str> = old.lines().map(str::trim_end).collect();
    if want.is_empty() || want.iter().all(|line| line.is_empty()) {
        return None;
    }
    // Each line with where it starts and where its text ends.
    let mut lines: Vec<(usize, usize, &str)> = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let body = piece.trim_end_matches(['\n', '\r']);
        lines.push((start, start + body.len(), body.trim_end()));
        start += piece.len();
    }
    if lines.len() < want.len() {
        return None;
    }
    let mut places = (0..=lines.len() - want.len()).filter(|&at| {
        lines[at..at + want.len()]
            .iter()
            .zip(&want)
            .all(|((_, _, line), wanted)| line == wanted)
    });
    let (Some(at), None) = (places.next(), places.next()) else {
        return None;
    };
    let (from, to) = (lines[at].0, lines[at + want.len() - 1].1);
    // The line end after the passage stays the file's own.
    let new = new
        .strip_suffix("\r\n")
        .or(new.strip_suffix('\n'))
        .unwrap_or(new);
    Some(Ok(format!("{}{}{}", &text[..from], new, &text[to..])))
}

/// The passage of the file most like `old`, with its line numbers, when one
/// is alike enough to be what was meant.
fn nearest_passage(text: &str, old: &str) -> Option<String> {
    const MIN_LIKENESS: f64 = 0.6;
    const MAX_LINES: usize = 12;
    const MAX_SCANNED: usize = 20_000;
    const MAX_LINE: usize = 200;
    let want: Vec<&str> = old.lines().collect();
    let have: Vec<&str> = text.lines().collect();
    if want.is_empty() || have.len() < want.len() {
        return None;
    }
    let key = |lines: &[&str]| {
        lines
            .iter()
            .map(|line| line.trim())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let wanted = key(&want);
    if wanted.chars().count() < 8 {
        return None;
    }
    let last = (have.len() - want.len()).min(MAX_SCANNED);
    let (mut best, mut best_at) = (0.0, 0);
    for at in 0..=last {
        let score = likeness(&key(&have[at..at + want.len()]), &wanted);
        if score > best {
            (best, best_at) = (score, at);
        }
    }
    if best < MIN_LIKENESS {
        return None;
    }
    let shown = want.len().min(MAX_LINES);
    let lines: Vec<String> = have[best_at..best_at + shown]
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let cut: String = line.chars().take(MAX_LINE).collect();
            format!("{}: {cut}", best_at + i + 1)
        })
        .collect();
    Some(format!(
        "old_text was not found in the file. The closest passage is at lines {}-{}:\n{}\n\
         Copy the text from there exactly.",
        best_at + 1,
        best_at + want.len(),
        lines.join("\n")
    ))
}

/// Why `old` was not found. The usual miss is the indentation (tabs for
/// spaces) or blanks at a line's end: when the lines are there but for that,
/// the answer shows them as they stand, so the file need not be read again.
fn not_found(text: &str, old: &str) -> String {
    const PLAIN: &str =
        "old_text was not found in the file; read it again and copy the text exactly";
    /// Longest passage handed back.
    const MAX_SHOWN: usize = 4 * 1024;
    let want: Vec<&str> = old.lines().map(str::trim).collect();
    if want.iter().all(|line| line.is_empty()) {
        return PLAIN.to_string();
    }
    let have: Vec<&str> = text.lines().collect();
    if have.len() < want.len() {
        return PLAIN.to_string();
    }
    let mut places = (0..=have.len() - want.len()).filter(|&at| {
        have[at..at + want.len()]
            .iter()
            .zip(&want)
            .all(|(line, wanted)| line.trim() == *wanted)
    });
    let (Some(at), None) = (places.next(), places.next()) else {
        return nearest_passage(text, old).unwrap_or_else(|| PLAIN.to_string());
    };
    let found = have[at..at + want.len()].join("\n");
    let (from, to) = (at + 1, at + want.len());
    if found.len() > MAX_SHOWN {
        return format!(
            "old_text was not found exactly: lines {from}-{to} differ from it only in spaces or \
             tabs; read those lines again and copy them as they are"
        );
    }
    format!(
        "old_text was not found exactly: lines {from}-{to} differ from it only in spaces or \
         tabs. They read:\n{found}\nCopy them as they are."
    )
}

fn write_file(name: &str, arguments: &str, root: &Path) -> Result<String, String> {
    let (path, content) = write_plan(name, arguments, root)?;
    let norn = root.join(".norn");
    let scratch = path.parent() == Some(norn.as_path())
        && path
            .file_name()
            .is_some_and(|f| looks_like_scratch(&f.to_string_lossy()));
    // Whatever lands in `.norn/`, redirected or written there directly: git
    // is told once to leave the folder alone.
    if path.starts_with(&norn) {
        ensure_norn_gitignored(root)?;
    }
    // How the file is stored now is how it is stored next.
    let form = std::fs::read(&path)
        .ok()
        .and_then(|bytes| decode_text(&bytes))
        .map_or(TextForm::PLAIN, |(_, form)| form);
    let bytes = encode_text(&content, form)?;
    let parent = path.parent().unwrap_or(root);
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    // Atomic: write a sibling temp file, then rename over the target, so a
    // crash mid-write cannot leave a half-written source file. A script
    // stays executable (see `temp_beside`).
    let temp = temp_beside(&path).map_err(|e| format!("cannot create temp file: {e}"))?;
    std::fs::write(temp.path(), &bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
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
        format!("wrote {} bytes to {written}{note}", bytes.len())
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
    let left_out = names.len().saturating_sub(MAX_LIST_ENTRIES);
    names.truncate(MAX_LIST_ENTRIES);
    if names.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    // A file that read_file returns only in parts says so, with its size.
    for name in &mut names {
        if !name.ends_with('/')
            && let Ok(meta) = std::fs::metadata(path.join(name.as_str()))
            && meta.len() > MAX_READ_BYTES as u64
        {
            name.push_str(&format!("  [{} bytes]", meta.len()));
        }
    }
    let mut out = names.join("\n");
    // The model would take a cut list for the whole folder.
    if left_out > 0 {
        out.push_str(&format!(
            "\n[{left_out} more entries are not listed; search for a name instead]"
        ));
    }
    Ok(out)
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
        std::fs::create_dir(root.join(".git")).unwrap();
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
            &json!({ "path": "tmp.html", "content": "first" }).to_string(),
            root,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("debug.js")).unwrap(),
            "new"
        );
        assert!(!root.join(".norn").join("debug.js").exists());
        assert!(root.join(".norn").join("tmp.html").exists());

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

    /// The ignore entry belongs to git: a folder without a repository gets
    /// no `.gitignore`, and a note written straight into `.norn/` is covered
    /// like a redirected one.
    #[test]
    fn the_ignore_entry_is_written_for_a_repository_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |path: &str| {
            execute(
                "write_file",
                &json!({ "path": path, "content": "x" }).to_string(),
                root,
            )
            .unwrap()
        };
        write(".agent-plan.md");
        assert!(root.join(".norn").join(".agent-plan.md").exists());
        assert!(!root.join(".gitignore").exists());
        std::fs::create_dir(root.join(".git")).unwrap();
        write(".norn/notes.md");
        assert_eq!(
            std::fs::read_to_string(root.join(".gitignore")).unwrap(),
            ".norn/\n"
        );
    }

    #[test]
    fn a_file_too_large_or_not_text_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| {
            execute(
                "read_file",
                &json!({ "path": name }).to_string(),
                dir.path(),
            )
        };
        // Only its length is set: nothing of that size is written.
        std::fs::File::create(dir.path().join("dump.log"))
            .unwrap()
            .set_len(MAX_READ_FILE_BYTES + 1)
            .unwrap();
        let err = read("dump.log").unwrap_err();
        assert!(err.contains("more than read_file opens"), "{err}");
        std::fs::write(dir.path().join("data.bin"), b"PK\x03\x04\x00\x00text").unwrap();
        let err = read("data.bin").unwrap_err();
        assert!(err.contains("no text file"), "{err}");
    }

    #[test]
    fn text_comes_back_as_the_bytes_it_was() {
        for bytes in [
            &b"plain \xc3\xbc\n"[..],
            b"\xef\xbb\xbfmarked\r\n",
            b"\xff\xfea\x00\xfc\x00\x3d\xd8\x00\xde",
            b"\xfe\xff\x00a\x00\xfc",
            // Every byte Windows-1252 knows, and the five it leaves open.
            b"f\xfcr \x80 \x81\x8d\x8f\x90\x9d \x9f\xff\r\n",
        ] {
            let (text, form) = decode_text(bytes).unwrap();
            assert_eq!(encode_text(&text, form).unwrap(), bytes, "{text:?}");
        }
        let (text, form) = decode_text(b"f\xfcr \x80").unwrap();
        assert_eq!(
            (text.as_str(), form.charset),
            ("für €", Charset::Windows1252)
        );
        assert_eq!(decode_text(b"\xef\xbb\xbfa").unwrap().0, "a");
        // No text: zero bytes outside UTF-16, half a UTF-16 pair.
        assert!(decode_text(b"\x00\xff\x01").is_none());
        assert!(decode_text(b"\xff\xfea").is_none());
        assert!(encode_text("\u{2192}", form).is_err());
        assert!(encode_text("\u{80}", form).is_err());
    }

    /// The report of 2026-12-22: read_file handed a Windows-1252 file over
    /// with replacement characters, and write_file then stored those.
    #[test]
    fn a_windows_1252_file_is_read_and_written_without_loss() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Form1.vb");
        std::fs::write(&file, b"' Gr\xf6\xdfe\r\nDim a = 1\r\n").unwrap();
        let call = |name: &str, args: Value| execute(name, &args.to_string(), dir.path());
        let read = call("read_file", json!({ "path": "Form1.vb" })).unwrap();
        assert!(read.starts_with("' Größe\r\nDim a = 1\r\n"), "{read}");
        assert!(read.contains("[stored as Windows-1252;"), "{read}");
        call(
            "edit_file",
            json!({ "path": "Form1.vb", "old_text": "Dim a = 1", "new_text": "Dim ä = 2" }),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"' Gr\xf6\xdfe\r\nDim \xe4 = 2\r\n"
        );
        // Replaced as a whole: still Windows-1252, still Windows line ends.
        call(
            "write_file",
            json!({ "path": "Form1.vb", "content": "' Größe\nDim ü = 3\n" }),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"' Gr\xf6\xdfe\r\nDim \xfc = 3\r\n"
        );
        // What the character set does not have is refused, the file stays.
        let err = call(
            "write_file",
            json!({ "path": "Form1.vb", "content": "' Größe → 4\n" }),
        )
        .unwrap_err();
        assert!(err.contains("Windows-1252"), "{err}");
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"' Gr\xf6\xdfe\r\nDim \xfc = 3\r\n"
        );
    }

    #[test]
    fn a_replaced_file_keeps_its_mark_and_its_line_ends() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.cs");
        std::fs::write(&file, b"\xef\xbb\xbfone\r\ntwo\r\n").unwrap();
        let args = json!({ "path": "a.cs", "content": "one\n2\n" }).to_string();
        // The card's diff is taken from the plan: no line reads as changed
        // for its line end alone.
        let (_, planned) = write_plan("write_file", &args, dir.path()).unwrap();
        assert_eq!(planned, "one\r\n2\r\n");
        execute("write_file", &args, dir.path()).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"\xef\xbb\xbfone\r\n2\r\n");
        // The mark is not part of the text the model works on.
        let read = execute(
            "read_file",
            &json!({ "path": "a.cs" }).to_string(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(read, "one\r\n2\r\n");
        // A file with plain line feeds stays that way.
        std::fs::write(dir.path().join("b.txt"), "one\ntwo\n").unwrap();
        let args = json!({ "path": "b.txt", "content": "1\n2\n" }).to_string();
        execute("write_file", &args, dir.path()).unwrap();
        assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"1\n2\n");
    }

    #[test]
    fn a_missed_edit_says_where_the_text_nearly_is() {
        let text = "fn a() {\n\tlet x = 1;  \n\treturn x;\n}\nlet y;\nlet y;\n";
        // Tabs for spaces, a blank at the line's end: the lines as they are.
        let err = replace_in(text, "    let x = 1;\n    return x;", "x", false).unwrap_err();
        assert!(err.contains("lines 2-3"), "{err}");
        assert!(err.contains("\tlet x = 1;  \n\treturn x;"), "{err}");
        // Not there at all, or nearly there more than once: the plain answer.
        for old in ["let z;", "  let y;  ", "\n \n"] {
            let err = replace_in(text, old, "x", false).unwrap_err();
            assert!(err.contains("read it again"), "{err}");
        }
        // Several places are named by their lines.
        let err = replace_in(text, "let y;", "x", false).unwrap_err();
        assert!(
            err.contains("2 times") && err.contains("line 5, 6"),
            "{err}"
        );
    }

    #[test]
    fn an_edit_spans_lines_that_end_either_way() {
        let text = "one\r\ntwo\nthree\r\nfour\n";
        assert_eq!(
            replace_in(text, "two\nthree\nfour", "2\n3", false).unwrap(),
            "one\r\n2\n3\n"
        );
        assert_eq!(
            replace_in(text, "one\ntwo", "$1", false).unwrap(),
            "$1\nthree\r\nfour\n"
        );
        assert!(replace_in(text, "one\nthree", "x", false).is_err());
    }

    #[test]
    fn a_listing_says_what_it_leaves_out_and_which_files_are_long() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_LIST_ENTRIES + 7 {
            std::fs::write(dir.path().join(format!("f{i:04}.txt")), "").unwrap();
        }
        std::fs::write(
            dir.path().join("a-long.log"),
            vec![b'x'; MAX_READ_BYTES + 1],
        )
        .unwrap();
        let listed = execute("list_dir", &json!({ "path": "." }).to_string(), dir.path()).unwrap();
        let lines: Vec<&str> = listed.lines().collect();
        assert_eq!(lines.len(), MAX_LIST_ENTRIES + 1);
        assert_eq!(
            lines[0],
            format!("a-long.log  [{} bytes]", MAX_READ_BYTES + 1)
        );
        assert_eq!(lines[1], "f0000.txt");
        assert_eq!(
            lines[MAX_LIST_ENTRIES],
            "[8 more entries are not listed; search for a name instead]"
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_absolute_path_into_the_workspace_may_be_spelled_in_any_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let spelled = root
            .join("Src")
            .join("App.js")
            .to_string_lossy()
            .to_uppercase();
        assert_eq!(
            resolve_in_root(root, &spelled).unwrap(),
            root.join("SRC").join("APP.JS")
        );
        // Another folder that only starts alike is still outside.
        let beside = format!("{}2\\x.js", root.to_string_lossy());
        assert!(resolve_in_root(root, &beside).is_err());
    }

    #[test]
    fn scratch_names_cover_debug_files_at_the_root() {
        assert!(looks_like_scratch(".agent-plan.md"));
        assert!(looks_like_scratch("debug3.rs"));
        assert!(looks_like_scratch("DEBUG.log"));
        assert!(looks_like_scratch("scratch.rs"));
        assert!(looks_like_scratch("probe.py"));
        assert!(looks_like_scratch("tmp_out.json"));
        // Real project files keep their root names, also those that only
        // start like a scratch word.
        for name in ["debugger.ts", "tmpl.html", "probes.rs", "scratchpad.md"] {
            assert!(!looks_like_scratch(name), "{name}");
        }
        assert!(looks_like_scratch("tmp-1.txt"));
        assert!(looks_like_scratch("probe"));
        assert!(!looks_like_scratch("main.rs"));
        assert!(!looks_like_scratch("Cargo.toml"));
        assert!(!looks_like_scratch("README.md"));
    }
    #[test]
    fn lookalike_characters_do_not_hide_the_place() {
        // The file has the curly ones, the model wrote the plain ones.
        let text = "say \u{201C}hi\u{201D} \u{2013} it\u{2019}s\u{00A0}fine\nnext\n";
        assert_eq!(
            replace_in(text, "say \"hi\" - it's fine", "done", false).unwrap(),
            "done\nnext\n"
        );
        // And the other way round.
        assert_eq!(
            replace_in("a 'b' c\n", "a \u{2018}b\u{2019} c", "x", false).unwrap(),
            "x\n"
        );
        // Two such places are no place.
        assert!(replace_in("it\u{2019}s\nit\u{2019}s\n", "it's", "x", false).is_err());
        assert_eq!(
            replace_in("it\u{2019}s\nit\u{2019}s\n", "it's", "x", true).unwrap(),
            "x\nx\n"
        );
    }

    #[test]
    fn blanks_at_line_ends_do_not_hide_the_place() {
        let text = "fn a() {   \n    let x = 1;\t\n}\nrest\n";
        assert_eq!(
            replace_in(text, "fn a() {\n    let x = 1;\n}", "fn b() {}", false).unwrap(),
            "fn b() {}\nrest\n"
        );
        // The model's own blanks at the end count as little.
        assert_eq!(
            replace_in("one\ntwo\n", "one  \ntwo  \n", "1\n", false).unwrap(),
            "1\n"
        );
        // Windows line ends stay.
        assert_eq!(
            replace_in("one  \r\ntwo\r\n", "one\ntwo", "1\n2", false).unwrap(),
            "1\r\n2\r\n"
        );
        // The indentation still has to be right: that miss gets its hint.
        assert!(replace_in("    one  \n", "one", "x", false).is_ok());
        assert!(replace_in("    one  \ntwo\n", "  one\ntwo", "x", false).is_err());
    }

    #[test]
    fn a_miss_names_the_closest_passage() {
        let text =
            "alpha\nfn compute_total(items: &[Item]) -> u64 {\n    items.len() as u64\n}\nomega\n";
        let err = replace_in(
            text,
            "fn compute_totals(items: &[Item]) -> u32 {\n    items.len() as u32\n}",
            "x",
            false,
        )
        .unwrap_err();
        assert!(err.contains("lines 2-4"), "{err}");
        assert!(
            err.contains("2: fn compute_total(items: &[Item]) -> u64 {"),
            "{err}"
        );
        // Nothing alike: the plain answer.
        let err = replace_in(text, "completely different words here", "x", false).unwrap_err();
        assert!(err.contains("read it again"), "{err}");
    }

    #[test]
    fn a_missing_path_names_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/lib")).unwrap();
        std::fs::write(root.join("src/lib/Settings.ts"), "x").unwrap();
        std::fs::write(root.join("src/main.ts"), "x").unwrap();
        let read = |path: &str| {
            execute("read_file", &json!({ "path": path }).to_string(), root).unwrap_err()
        };
        // The right name in another folder, whatever its case.
        assert!(read("src/settings.ts").contains("Did you mean: src/lib/Settings.ts"));
        // A name that is close.
        assert!(read("src/mian.ts").contains("Did you mean: src/main.ts"));
        // Nothing alike: the first folder that is missing.
        let err = read("app/core/zzzz.qq");
        assert!(err.contains("The folder `app` does not exist"), "{err}");
        assert!(err.contains("the workspace root"), "{err}");
        // A file that is there gets no hint, whatever else fails.
        assert!(missing_hint(root, "src/main.ts").is_none());
        assert!(missing_hint(root, "../outside.ts").is_none());
    }
}
