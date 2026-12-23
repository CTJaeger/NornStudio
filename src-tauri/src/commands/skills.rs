//! Phase 1c — Skills: user-managed Markdown instruction documents injected
//! into chat.
//!
//! A *skill* is a Markdown file with a flat YAML frontmatter block
//! (`name`, `description`, optional `group`/`tags`), or a directory whose
//! `SKILL.md` carries the same frontmatter (name falls back to the directory
//! name). The user registers *sources* — directories (walked for skill
//! files) or single Markdown files — stored in a registry under the app
//! config dir (`skills/registry.json`) together with the per-skill disable
//! list. Skills are enabled by default (the rules precedent: on by default,
//! the user opts out); disabled skills never reach the model.
//!
//! A skill directory's other Markdown files (the ones next to its
//! `SKILL.md`) are its *reference documents*: not library entries, but each
//! loadable in chat under a name derived from its file name
//! (`HUNTING.md` → `hunting`), on the same enabled rule as the skill.
//!
//! Delivery is explicit: the user invokes a skill in chat with `/name`, and
//! `assemble_for_names` builds one system-section text from exactly the
//! invoked documents that `chat_stream` appends after the rules section, so
//! every provider (Anthropic system blocks, OpenAI-compat system message,
//! Gemini systemInstruction) receives identical skill content through its
//! normal system placement. Nothing is injected uninvoked — a turn with no
//! `/name` pays no skill I/O at all. An invocation lasts for the turn it was
//! typed in; later turns lean on the conversation context, where the
//! assistant already carries the skill's instructions.
//!
//! Security posture (same as `commands/fs.rs` and `commands/rules.rs`,
//! global rule §5C): frontend-supplied source paths are validated (absolute,
//! canonicalised, type-checked), every read is size-capped with `Read::take`
//! (bounded against files growing mid-read) and opened with `O_NONBLOCK` +
//! fstat so a FIFO swapped into a source cannot block the scan, discovered
//! files are canonicalised again and must resolve under the canonical source
//! root (a symlink pointing outside the source is skipped, not read), the
//! walk is depth- and file-capped, and scan problems are surfaced in the
//! report as best-effort issues instead of failing the whole scan — or the
//! turn (skill assembly degrades to "no skills" on any error).
//!
//! The frontmatter parser is deliberately NOT a YAML implementation: skill
//! frontmatter is flat `key: value` scalars plus a tags list, a format this
//! app defines, and pulling a YAML crate in for it would grow the dependency
//! tree (and the audit surface) for a subset we control. Nested structures
//! are ignored; a missing or unclosed fence means "no frontmatter". Two
//! spellings common in existing skill files are read all the same: a value
//! continued on indented lines (`description: >`) and tags as a `- item`
//! list.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::commands::rules::{cap_text, is_incomplete_tail};

/// Hard cap for a single skill file (32 KiB). Skills are instruction
/// documents, not literature; oversized files are truncated with a flag
/// rather than rejected silently.
pub const MAX_SKILL_BYTES: u64 = 32 * 1024;

/// Total cap for the assembled skills section injected into a turn (64 KiB).
/// Once the budget is spent, further skills are omitted (the report still
/// lists them with their enabled state).
pub const MAX_SKILLS_TOTAL_BYTES: u64 = 64 * 1024;

/// Walk bounds per directory source: at most this many candidate files, at
/// most this many directory levels below the source root.
const MAX_SCAN_FILES: usize = 200;
const MAX_SCAN_DEPTH: u32 = 4;

/// Directories never walked: dotfiles are config noise, the rest are build
/// and VCS trees that would dominate any skill scan.
const SKIP_DIRS: [&str; 6] = [".git", "node_modules", "target", "dist", "build", ".venv"];

/// Group bucket for skills with no frontmatter group and no topic folder.
/// The frontend maps this literal to a translated label.
pub const UNGROUPED: &str = "Ungrouped";

/// Lead-in of the injected skills section.
const SKILLS_SECTION_INTRO: &str = "# Skills\n\nThe user invoked the following skill documents for this request. Follow their instructions exactly.\n";

// ---------------------------------------------------------------------------
// Registry (persisted)
// ---------------------------------------------------------------------------

/// One registered skill source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Dir,
    File,
}

/// A registered source: canonical path plus its kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSource {
    pub path: String,
    pub kind: SourceKind,
}

/// The persisted registry (`<config>/skills/registry.json`).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct SkillsRegistry {
    #[serde(default)]
    sources: Vec<SkillSource>,
    /// Disabled skill paths. Skills are enabled by default (rules
    /// precedent), so the registry stores the exceptions only.
    #[serde(default)]
    disabled: Vec<String>,
}

// ---------------------------------------------------------------------------
// Report types (frontend contract)
// ---------------------------------------------------------------------------

/// One discovered skill: metadata only. The body is fetched on demand
/// (`skills_read`) and re-read for injection, so a scan report stays small
/// no matter how many skills are registered.
#[derive(Debug, Clone, Serialize)]
pub struct SkillEntry {
    /// Canonical file path — the identity key for enable/disable.
    pub path: String,
    pub name: String,
    /// The `/name` form of [`Self::name`] (see [`slugify`]) — what the chat
    /// picker inserts and what the registry resolves.
    pub slug: String,
    pub description: String,
    pub group: String,
    pub tags: Vec<String>,
    pub enabled: bool,
    /// Registered source this skill was discovered under.
    pub source: String,
}

/// A reference document of a skill directory: an ordinary Markdown file next
/// to the skill's `SKILL.md`. Not a library entry — loadable in chat via
/// `/name` (name derived from the file name) and inheriting the owning
/// skill's enabled state.
#[derive(Debug, Clone, Serialize)]
pub struct SkillRef {
    /// Load name, lower-cased file name without extension (`hunting`).
    pub name: String,
    /// The `/name` form of [`Self::name`] (see [`slugify`]).
    pub slug: String,
    pub path: String,
    /// Canonical path of the owning skill's `SKILL.md`.
    pub skill: String,
    pub enabled: bool,
}

/// A name `/name` can resolve to: the canonical name the assembled section
/// heads with, where the document lives, and — for skills — the description
/// repeated under the heading.
#[derive(Debug, Clone)]
struct NamedDoc {
    name: String,
    path: String,
    description: String,
}

/// One source row of the library.
#[derive(Debug, Clone, Serialize)]
pub struct SkillSourceInfo {
    pub path: String,
    pub kind: SourceKind,
    /// Skills discovered under this source (after filters and dedupe).
    pub skill_count: usize,
    /// The registered path no longer resolves — the view offers removal.
    pub stale: bool,
}

/// One scan run.
#[derive(Debug, Clone, Serialize)]
pub struct SkillsReport {
    pub skills: Vec<SkillEntry>,
    /// Reference documents of the scanned skills (not library entries).
    pub refs: Vec<SkillRef>,
    pub sources: Vec<SkillSourceInfo>,
    /// Best-effort scan problems (unreadable source, capped walk, skipped
    /// file). Non-fatal: the report carries what was found regardless.
    pub issues: Vec<String>,
    /// Epoch milliseconds when the scan completed.
    pub scanned_at: u64,
}

/// A skill body for the preview pane.
#[derive(Debug, Clone, Serialize)]
pub struct SkillBody {
    /// Body with the frontmatter stripped (trimmed); empty for a file that
    /// is all frontmatter.
    pub body: String,
    /// True when the file exceeded [`MAX_SKILL_BYTES`] and was cut.
    pub truncated: bool,
}

/// One enable/disable change of [`skills_set_enabled`]. A batch keeps a
/// group toggle to a single scan instead of one per skill.
#[derive(Debug, Clone, Deserialize)]
pub struct SkillEnableChange {
    pub path: String,
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// Frontmatter (flat key: value — not a YAML implementation, see module docs)
// ---------------------------------------------------------------------------

/// Parsed skill frontmatter.
#[derive(Debug, Default, PartialEq)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    group: Option<String>,
    tags: Vec<String>,
}

/// Strips a leading `---`-fenced frontmatter block and parses the flat
/// `key: value` pairs inside. Returns `(frontmatter, rest)` where `rest` is
/// the text after the closing fence.
///
/// A missing opening fence, an unclosed fence, or a BOM-prefixed file that
/// still opens correctly all behave as specified: only a complete block at
/// the very start of the file counts.
fn parse_frontmatter(text: &str) -> (Frontmatter, &str) {
    // A BOM would hide the opening fence from a naive starts_with check.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return (Frontmatter::default(), text);
    };
    if first.trim_end() != "---" {
        return (Frontmatter::default(), text);
    }
    let mut fm = Frontmatter::default();
    // Byte offset just past the closing fence; the body starts there.
    let mut cursor = first.len();
    // The key the previous line set, and the indentation the keys sit at: a
    // deeper line continues that key's value (`description: >` with the text
    // on the following lines, a `- tag` list) instead of being a key itself.
    let mut last: Option<FmKey> = None;
    let mut base_indent: Option<usize> = None;
    for line in lines {
        let trimmed = line.trim_end();
        if trimmed == "---" {
            return (fm, &text[cursor + line.len()..]);
        }
        let content = trimmed.trim_start();
        if !content.is_empty() {
            let indent = trimmed.len() - content.len();
            let base = *base_indent.get_or_insert(indent);
            match last {
                // YAML also allows list items at the key's own indentation.
                Some(key) if indent > base || (key == FmKey::Tags && is_list_item(content)) => {
                    continue_fm_value(key, content, &mut fm);
                }
                _ => last = parse_fm_line(content, &mut fm),
            }
        }
        cursor += line.len();
    }
    // Unclosed fence: not a frontmatter block — the whole text is the body.
    (Frontmatter::default(), text)
}

/// The frontmatter key a line set — what a following indented line continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FmKey {
    Name,
    Description,
    Group,
    Tags,
    /// A key this app does not read; its nested lines are skipped with it.
    Other,
}

/// Parses one `key: value` line into the frontmatter and names the key.
/// Unknown keys are ignored; empty values are treated as absent. A bare block
/// marker (`>`, `|`, with `-`/`+`) is an empty value: the text follows on the
/// indented lines.
fn parse_fm_line(line: &str, fm: &mut Frontmatter) -> Option<FmKey> {
    let (key, value) = line.split_once(':')?;
    let value = value.trim();
    let value = if matches!(value, ">" | "|" | ">-" | "|-" | ">+" | "|+") {
        String::new()
    } else {
        unquote(value)
    };
    Some(match key.trim() {
        "name" => {
            if !value.is_empty() {
                fm.name = Some(value);
            }
            FmKey::Name
        }
        "description" => {
            if !value.is_empty() {
                fm.description = Some(value);
            }
            FmKey::Description
        }
        "group" => {
            if !value.is_empty() {
                fm.group = Some(value);
            }
            FmKey::Group
        }
        "tags" => {
            fm.tags = parse_tags(&value);
            FmKey::Tags
        }
        _ => FmKey::Other,
    })
}

/// `- value`, one entry of a block list.
fn is_list_item(line: &str) -> bool {
    line == "-" || line.starts_with("- ")
}

/// Adds a continuation line to the value of `key`: scalar lines join with a
/// space (the description is a one-line text wherever it is shown, so folded
/// and literal blocks read the same here), `- value` lines add a tag.
fn continue_fm_value(key: FmKey, line: &str, fm: &mut Frontmatter) {
    let slot = match key {
        FmKey::Name => &mut fm.name,
        FmKey::Description => &mut fm.description,
        FmKey::Group => &mut fm.group,
        FmKey::Tags => {
            if let Some(item) = line.strip_prefix('-').filter(|_| is_list_item(line)) {
                let tag = unquote(item.trim());
                if !tag.is_empty() && !fm.tags.contains(&tag) {
                    fm.tags.push(tag);
                }
            }
            return;
        }
        FmKey::Other => return,
    };
    match slot {
        Some(text) => {
            text.push(' ');
            text.push_str(line);
        }
        None => *slot = Some(line.to_string()),
    }
}

/// Strips one matching pair of surrounding quotes (`"` or `'`).
fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

/// Tags accept `a, b` or `[a, b]`; entries may be quoted. Duplicates are
/// dropped (order preserved): the frontend keys tag chips by content, and a
/// duplicate would crash the list render.
fn parse_tags(value: &str) -> Vec<String> {
    let inner = value.trim();
    let inner = inner
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(inner);
    let mut tags: Vec<String> = Vec::new();
    for tag in inner.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let tag = unquote(tag);
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

// ---------------------------------------------------------------------------
// Bounded reads
// ---------------------------------------------------------------------------

/// Reads a skill file capped at [`MAX_SKILL_BYTES`]. Returns
/// `(text, was_truncated)`; `Ok(None)` for anything that is not a regular
/// file (FIFO, device — skipped, not read).
///
/// The open is `O_NONBLOCK` (Unix) so a FIFO swapped into a source during
/// the stat-then-open window cannot block the read — the same posture as
/// `rules.rs`, which matters here because assembly runs on every chat turn.
fn load_skill_file(path: &Path) -> Result<Option<(String, bool)>, String> {
    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK differs by platform (Linux 0x800, BSD/macOS 0x4); std
        // exposes no portable constant, and libc is not a direct dependency.
        #[cfg(target_os = "linux")]
        const O_NONBLOCK: i32 = 0x800;
        #[cfg(all(unix, not(target_os = "linux")))]
        const O_NONBLOCK: i32 = 0x4;
        open_opts.custom_flags(O_NONBLOCK);
    }
    let mut handle = open_opts
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    // fstat through the *open descriptor*: race-free, unlike a stat before
    // the open. Anything that is not a regular file is skipped.
    if !handle
        .metadata()
        .map_err(|e| format!("cannot stat opened {}: {e}", path.display()))?
        .is_file()
    {
        return Ok(None);
    }
    let mut buf: Vec<u8> = Vec::new();
    handle
        .by_ref()
        .take(MAX_SKILL_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let over_cap = buf.len() as u64 > MAX_SKILL_BYTES;
    let head = &buf[..MAX_SKILL_BYTES.min(buf.len() as u64) as usize];
    let text = match std::str::from_utf8(head) {
        Ok(s) => s.to_string(),
        // An oversized file cut mid multi-byte character: the tail is a
        // strict prefix of one sequence — a size cut, keep the valid prefix
        // (same cut-vs-corruption distinction as rules.rs).
        Err(e) if over_cap && is_incomplete_tail(&head[e.valid_up_to()..]) => {
            log::warn!(
                "skills: {} cut at a char boundary by the size cap",
                path.display()
            );
            String::from_utf8_lossy(&head[..e.valid_up_to()]).into_owned()
        }
        Err(_) => {
            return Err(format!(
                "not valid UTF-8 (binary or corrupt): {}",
                path.display()
            ));
        }
    };
    Ok(Some((text, over_cap)))
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Scan
// ---------------------------------------------------------------------------

/// Records a best-effort scan problem, capping the reported list so a
/// pathological source cannot flood the report (and the IPC payload).
fn note_issue(issues: &mut Vec<String>, msg: String) {
    const MAX_ISSUES: usize = 20;
    if issues.len() < MAX_ISSUES {
        issues.push(msg);
    } else if issues.len() == MAX_ISSUES {
        issues.push("…further issues suppressed".to_string());
    }
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
        .unwrap_or(false)
}

/// The loadable form of a skill/reference name: the character grammar the
/// chat composer's `/token` can express (lower-case alphanumerics and
/// single dashes). Names with spaces or other characters ("Email Assistant",
/// a `foo.bar.md` file) slug into it, so what the picker offers and what
/// `/name` resolves are always the same string. Empty when nothing survives
/// — such a document is not invocable. German umlauts and ß are written out
/// (`Prüfung` → `pruefung`) instead of splitting the word at them.
fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut pending_dash = false;
    for ch in name.chars().flat_map(char::to_lowercase) {
        let written_out = match ch {
            'ä' => "ae",
            'ö' => "oe",
            'ü' => "ue",
            'ß' => "ss",
            _ => "",
        };
        if ch.is_ascii_alphanumeric() || !written_out.is_empty() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            if written_out.is_empty() {
                out.push(ch);
            } else {
                out.push_str(written_out);
            }
        } else {
            pending_dash = true;
        }
    }
    out
}

/// Walk budget shared by one source's recursion.
#[derive(Default)]
struct WalkBudget {
    files: usize,
    capped: bool,
}

/// Collects candidate skill files under `root` (recursive, depth- and
/// file-capped, hidden/heavy directories skipped). Symlinked directories are
/// not followed (`DirEntry::file_type` reports the link, not its target);
/// symlinked *files* are collected here and re-checked by the caller's
/// canonicalisation guard.
fn walk_for_skills(
    root: &Path,
    depth: u32,
    candidates: &mut Vec<PathBuf>,
    issues: &mut Vec<String>,
    budget: &mut WalkBudget,
) {
    if depth >= MAX_SCAN_DEPTH {
        return;
    }
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) => {
            note_issue(issues, format!("cannot read {}: {e}", root.display()));
            return;
        }
    };
    for entry in entries {
        if budget.capped {
            return;
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Dotfiles are config noise — skipped as FILES too, not just as
        // directories, so a `.notes.md` cannot sneak in as a skill.
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if file_type.is_dir() {
            if SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            walk_for_skills(&path, depth + 1, candidates, issues, budget);
        } else if is_markdown(&path) {
            if budget.files >= MAX_SCAN_FILES {
                budget.capped = true;
                return;
            }
            budget.files += 1;
            candidates.push(path);
        }
    }
}

/// Resolves a skill's group: frontmatter `group` wins; otherwise the topic
/// folder — the parent of the skill directory for a `SKILL.md` skill, the
/// containing folder for a loose file — when that is not the source root
/// itself; otherwise [`UNGROUPED`].
fn resolve_group(fm: &Frontmatter, file: &Path, source_root: &Path, is_dir_skill: bool) -> String {
    if let Some(group) = fm.group.as_deref().map(str::trim)
        && !group.is_empty()
    {
        return group.to_string();
    }
    let topic = if is_dir_skill {
        // The skill IS the file's directory; its topic is where that
        // directory lives — unless the directory (or its parent) is the
        // source root, which has no topic of its own.
        let skill_dir = file.parent();
        match skill_dir {
            Some(d) if d != source_root => match d.parent() {
                Some(t) if t != source_root => Some(t),
                _ => None,
            },
            _ => None,
        }
    } else {
        let parent = file.parent();
        match parent {
            Some(d) if d != source_root => Some(d),
            _ => None,
        }
    };
    topic
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| UNGROUPED.to_string())
}

/// One scan run over all sources.
struct ScanOutcome {
    skills: Vec<SkillEntry>,
    /// Reference documents of the scanned skills (not library entries).
    refs: Vec<SkillRef>,
    sources: Vec<SkillSourceInfo>,
    /// Best-effort problems, capped by [`note_issue`].
    issues: Vec<String>,
    /// Paths of sources that did NOT scan cleanly (stale, or any issue).
    /// Pruning must not drop disabled entries under these — a transient
    /// failure (unmounted volume, permissions) is not a deletion.
    unclean: Vec<String>,
    /// `/name` lookup: lower-cased name → document, ENABLED entries only
    /// (a disabled skill or reference must never resolve). Skills win over
    /// reference names on a collision.
    name_index: HashMap<String, NamedDoc>,
}

/// Folds one source's issues into the capped global list and records the
/// source as unclean when it produced any.
fn finish_source(
    source_path: &str,
    source_issues: Vec<String>,
    issues: &mut Vec<String>,
    unclean: &mut Vec<String>,
) {
    if source_issues.is_empty() {
        return;
    }
    unclean.push(source_path.to_string());
    for issue in source_issues {
        note_issue(issues, issue);
    }
}

/// Scans every registered source. Pure of Tauri state beyond the registry
/// input, so the walk/grouping/dedupe logic is unit-testable.
///
/// Skills are sorted by (group, name) for a deterministic order.
fn scan_sources(registry: &SkillsRegistry) -> ScanOutcome {
    let mut skills: Vec<SkillEntry> = Vec::new();
    let mut refs: Vec<SkillRef> = Vec::new();
    let mut source_infos = Vec::with_capacity(registry.sources.len());
    let mut issues = Vec::new();
    let mut unclean: Vec<String> = Vec::new();
    // Dedupe across sources (overlapping registrations): first source wins.
    let mut seen: HashSet<String> = HashSet::new();
    let disabled: HashSet<&str> = registry.disabled.iter().map(String::as_str).collect();

    // File sources are scanned before directory sources, whatever order they
    // were registered in: a file the user registered explicitly is a skill
    // of its own, and a directory scan reaching it first would file it as a
    // reference document of the SKILL.md beside it (the dedupe then skipped
    // the file source, which showed "0 skills").
    let mut order: Vec<usize> = (0..registry.sources.len()).collect();
    order.sort_by_key(|&i| matches!(registry.sources[i].kind, SourceKind::Dir));
    for &idx in &order {
        let source = &registry.sources[idx];
        // Issues are collected per source: a source that produced any (or is
        // stale) is recorded as unclean, and the local list is folded into
        // the capped global one at the end of its block.
        let mut source_issues: Vec<String> = Vec::new();
        let root = Path::new(&source.path);
        let stale = match source.kind {
            SourceKind::Dir => !root.is_dir(),
            SourceKind::File => !root.is_file(),
        };
        if stale {
            source_infos.push(SkillSourceInfo {
                path: source.path.clone(),
                kind: source.kind,
                skill_count: 0,
                stale: true,
            });
            source_issues.push(format!("source missing or unreadable: {}", source.path));
            finish_source(&source.path, source_issues, &mut issues, &mut unclean);
            continue;
        }
        // Canonical root: every discovered file is checked against it below
        // (the symlink-escape guard).
        let canon_root = match root.canonicalize() {
            Ok(c) => c,
            Err(e) => {
                source_infos.push(SkillSourceInfo {
                    path: source.path.clone(),
                    kind: source.kind,
                    skill_count: 0,
                    stale: true,
                });
                source_issues.push(format!("cannot resolve source {}: {e}", source.path));
                finish_source(&source.path, source_issues, &mut issues, &mut unclean);
                continue;
            }
        };

        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut budget = WalkBudget::default();
        match source.kind {
            SourceKind::Dir => {
                walk_for_skills(
                    &canon_root,
                    0,
                    &mut candidates,
                    &mut source_issues,
                    &mut budget,
                );
                if budget.capped {
                    source_issues.push(format!(
                        "scan capped at {MAX_SCAN_FILES} files for source {}",
                        source.path
                    ));
                }
            }
            SourceKind::File => candidates.push(canon_root.clone()),
        }

        let mut skill_count = 0usize;
        let mut ref_pending: Vec<(String, PathBuf, PathBuf)> = Vec::new();
        // Per-directory cache of the owning skill file lookup below.
        let mut owner_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        // Reference docs only apply to directory scans: a single-file source
        // the user registered explicitly stays a skill even when its folder
        // happens to contain a SKILL.md.
        let dir_scan = matches!(source.kind, SourceKind::Dir);
        for candidate in candidates {
            // Escape guard: a symlinked file (or a link planted mid-scan)
            // must resolve under the canonical source root, or it is skipped
            // with a visible issue — never read from outside the source.
            let canon = match candidate.canonicalize() {
                Ok(c) => c,
                Err(e) => {
                    source_issues.push(format!("skipping {}: {e}", candidate.display()));
                    continue;
                }
            };
            if !canon.starts_with(&canon_root) {
                source_issues.push(format!(
                    "skipping {} — resolves outside the source",
                    candidate.display()
                ));
                continue;
            }
            if !seen.insert(canon.to_string_lossy().into_owned()) {
                continue;
            }
            // A loose Markdown file sitting next to a SKILL.md is one of that
            // skill's reference documents: no frontmatter needed, name derived
            // from the file name, resolved against the owning skill below.
            // The name test is case-insensitive so `skill.md` on a
            // case-insensitive filesystem cannot become a ref of itself.
            let fname = candidate
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            // The owner is found by listing the directory, NOT by joining a
            // literal `SKILL.md`: on a case-insensitive filesystem the real
            // file may be spelled `skill.md`, and the skill entry keeps the
            // actual casing, so an exact-path join would never match it and
            // the ref would be silently dropped.
            let owner = dir_scan
                .then(|| {
                    let dir = canon.parent()?;
                    if let Some(hit) = owner_cache.get(dir) {
                        return hit.clone();
                    }
                    let found = std::fs::read_dir(dir)
                        .ok()
                        .and_then(|entries| {
                            entries.flatten().find(|e| {
                                e.file_name()
                                    .to_string_lossy()
                                    .eq_ignore_ascii_case("skill.md")
                            })
                        })
                        .map(|e| e.path());
                    owner_cache.insert(dir.to_path_buf(), found.clone());
                    found
                })
                .flatten();
            if fname != "skill.md"
                && let Some(owner) = owner
                && let Some(stem) = candidate.file_stem()
            {
                ref_pending.push((stem.to_string_lossy().to_lowercase(), canon, owner));
                continue;
            }
            let is_dir_skill = fname == "skill.md";
            let loaded = match load_skill_file(&canon) {
                Ok(Some(l)) => l,
                Ok(None) => continue, // not a regular file
                Err(e) => {
                    source_issues.push(e);
                    continue;
                }
            };
            let (fm, _) = parse_frontmatter(&loaded.0);
            // A loose Markdown file only counts as a skill when it carries a
            // frontmatter `name` — a README in a skills folder must not
            // become one. A SKILL.md always does (name falls back to the
            // directory name).
            let name = match fm.name.as_deref() {
                Some(n) => n.to_string(),
                None if is_dir_skill => match candidate.parent().and_then(|p| p.file_name()) {
                    Some(n) => n.to_string_lossy().into_owned(),
                    None => continue,
                },
                None => continue,
            };
            // Borrowed before the fields are moved out below.
            let group = resolve_group(&fm, &canon, &canon_root, is_dir_skill);
            let description = fm.description.clone().unwrap_or_default();
            let enabled = !disabled.contains(canon.to_string_lossy().as_ref());
            let path = canon.to_string_lossy().into_owned();
            let slug = slugify(&name);
            skills.push(SkillEntry {
                path: path.clone(),
                name,
                slug,
                description,
                group,
                tags: fm.tags,
                enabled,
                source: source.path.clone(),
            });
            skill_count += 1;
        }
        // Reference documents resolve against the owning skill found in this
        // scan (a dedupe may have placed the skill under an earlier source,
        // so the lookup spans the global skills list). A ref whose skill was
        // not discovered (e.g. its SKILL.md failed to load) is skipped.
        for (name, path, owner) in ref_pending {
            let owner_str = owner.to_string_lossy().into_owned();
            let Some(entry) = skills.iter().find(|s| s.path == owner_str) else {
                continue;
            };
            // Existence is probed (a vanished ref surfaces as an issue) but
            // NO content is read: the assembly reads only the documents a
            // turn actually invoked, not every enabled file.
            match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => {}
                Ok(_) => continue,
                Err(e) => {
                    source_issues.push(format!("reference {}: {e}", path.display()));
                    continue;
                }
            }
            let ref_path = path.to_string_lossy().into_owned();
            refs.push(SkillRef {
                slug: slugify(&name),
                name,
                path: ref_path,
                skill: owner_str,
                enabled: entry.enabled,
            });
        }
        source_infos.push(SkillSourceInfo {
            path: source.path.clone(),
            kind: source.kind,
            skill_count,
            stale: false,
        });
        finish_source(&source.path, source_issues, &mut issues, &mut unclean);
    }

    // Every pass above pushed exactly one row: back into registration order,
    // the order the library lists its sources in.
    let mut indexed: Vec<(usize, SkillSourceInfo)> = order.into_iter().zip(source_infos).collect();
    indexed.sort_by_key(|(idx, _)| *idx);
    let source_infos: Vec<SkillSourceInfo> = indexed.into_iter().map(|(_, info)| info).collect();

    skills.sort_by(|a, b| {
        (a.group.as_str(), a.name.as_str()).cmp(&(b.group.as_str(), b.name.as_str()))
    });
    // /name collision rule: enabled skill slugs win over reference slugs,
    // and on a duplicate reference slug the lexicographically first path
    // wins (see the sort below). A DISABLED skill does not claim its slug —
    // hiding a skill must not also block a same-named reference document
    // from resolving.
    let mut used_names: HashSet<String> = skills
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.slug.clone())
        .collect();
    // Deterministic /name resolution: without a sort, a slug shared by two
    // reference docs would resolve to whichever the filesystem's read_dir
    // order returned first — possibly a different one per machine. The path
    // tiebreaker makes the order total even when one skill dir holds two
    // files whose slugs collide (`HUNTING.md` vs `hunting.md`).
    refs.sort_by(|a, b| {
        (a.skill.as_str(), a.slug.as_str(), a.path.as_str()).cmp(&(
            b.skill.as_str(),
            b.slug.as_str(),
            b.path.as_str(),
        ))
    });
    // Only ENABLED references claim a slug (same rule as for skills above): a
    // switched-off skill's `reference.md` must not block the same-named one
    // of a skill that is on. A disabled reference stays in the list for the
    // library, once per (skill, slug) — the view keys them by slug per skill.
    let mut shown_disabled: HashSet<(&str, &str)> = HashSet::new();
    let keep: Vec<bool> = refs
        .iter()
        .map(|r| {
            if r.slug.is_empty() {
                false
            } else if r.enabled {
                used_names.insert(r.slug.clone())
            } else {
                shown_disabled.insert((r.skill.as_str(), r.slug.as_str()))
            }
        })
        .collect();
    let mut keep = keep.into_iter();
    refs.retain(|_| keep.next().unwrap_or(false));
    // The lookup index holds ENABLED entries only — a disabled skill or
    // reference must never resolve through /name.
    let mut name_index: HashMap<String, NamedDoc> = HashMap::new();
    for s in &skills {
        if s.enabled && !s.slug.is_empty() {
            name_index
                .entry(s.slug.clone())
                .or_insert_with(|| NamedDoc {
                    name: s.name.clone(),
                    path: s.path.clone(),
                    description: s.description.clone(),
                });
        }
    }
    for r in &refs {
        if r.enabled && !r.slug.is_empty() {
            name_index
                .entry(r.slug.clone())
                .or_insert_with(|| NamedDoc {
                    name: r.name.clone(),
                    path: r.path.clone(),
                    description: String::new(),
                });
        }
    }
    ScanOutcome {
        skills,
        refs,
        sources: source_infos,
        issues,
        unclean,
        name_index,
    }
}

/// Deletion sync: drops disabled entries whose skill files are gone, so the
/// registry does not accumulate paths for deleted skills.
///
/// An entry is kept when its file was discovered this scan, and when its
/// owning source is still registered but scanned uncleanly — a transient
/// failure must never silently re-enable user-disabled skills. It dies only
/// for a real deletion under a clean source, or when its owning source was
/// removed from the registry. Returns whether anything changed (the caller
/// persists only then).
fn prune_disabled(
    registry: &mut SkillsRegistry,
    skills: &[SkillEntry],
    unclean: &[String],
) -> bool {
    let discovered: HashSet<&str> = skills.iter().map(|s| s.path.as_str()).collect();
    let before = registry.disabled.len();
    registry.disabled.retain(|p| {
        if discovered.contains(p.as_str()) {
            return true;
        }
        let path = Path::new(p);
        // Owned by a registered source?
        let owned = registry
            .sources
            .iter()
            .any(|s| path.starts_with(Path::new(&s.path)));
        if !owned {
            return false; // owning source removed: the entry is orphaned
        }
        // Still registered: the file was not discovered, so under a CLEAN
        // source it is genuinely gone — prune. Under an unclean source the
        // scan cannot verify, so keep (a transient failure must never
        // silently re-enable a user-disabled skill).
        unclean.iter().any(|root| path.starts_with(Path::new(root)))
    });
    registry.disabled.len() != before
}

// ---------------------------------------------------------------------------
// Assembly (the injection path)
// ---------------------------------------------------------------------------

/// Builds the skills system section from the documents one turn invoked:
/// heading, description (skills only), body. The section is capped at
/// [`MAX_SKILLS_TOTAL_BYTES`] — once the budget is spent, further documents
/// are omitted.
///
/// Pure of disk and Tauri state, so the ordering/budget logic is
/// unit-testable. Empty string when nothing is included.
#[cfg(test)]
fn assemble_chunks(items: &[(String, String, String)]) -> String {
    assemble_chunks_noting(items).0
}

/// As [`assemble_chunks`], plus the names that did not go in whole: cut at
/// the budget, or left out because it was spent.
fn assemble_chunks_noting(items: &[(String, String, String)]) -> (String, Vec<String>) {
    let mut short: Vec<String> = Vec::new();
    let mut out = String::from(SKILLS_SECTION_INTRO);
    let mut budget = MAX_SKILLS_TOTAL_BYTES.saturating_sub(out.len() as u64);
    let mut included = 0usize;
    for (at, (name, description, body)) in items.iter().enumerate() {
        if budget == 0 {
            short.extend(items[at..].iter().map(|(n, _, _)| n.clone()));
            break;
        }
        let mut chunk = format!("\n## {name}\n\n");
        if !description.is_empty() {
            chunk.push_str(&format!("{description}\n\n"));
        }
        chunk.push_str(body);
        chunk.push('\n');
        // Cap the whole chunk (header + description + body) at the remaining
        // budget; a cut chunk ends the section.
        let (chunk, cut) = cap_text(&chunk, budget);
        out.push_str(&chunk);
        budget = budget.saturating_sub(chunk.len() as u64);
        included += 1;
        if cut {
            short.extend(items[at..].iter().map(|(n, _, _)| n.clone()));
            break;
        }
    }
    if included == 0 {
        (String::new(), short)
    } else {
        (out, short)
    }
}

/// What one turn gets from the skills it invoked.
pub struct Assembled {
    /// The system section; empty when nothing is included.
    pub text: String,
    /// Invoked skills the model does not get, or not whole: the file could
    /// not be read or is empty, or the section's budget was spent. The user
    /// is told — a skill that silently stops applying is the worst case.
    pub short: Vec<String>,
}

/// Assembles the skills section for one chat turn: the documents the user
/// invoked by name (`/name`), in invocation order, deduplicated. Fresh
/// bounded scan; only enabled documents resolve, so a disabled skill or
/// reference never reaches the model. Unknown names are skipped with a warn.
/// Read-only, so it takes no [`REGISTRY_MUTEX`]: persists are atomic renames
/// and a reader always sees a whole snapshot.
///
/// Best-effort by contract — `chat_stream` degrades any error to "no skills"
/// (warn + empty) so a broken source never fails a turn.
pub fn assemble_for_names(app: &tauri::AppHandle, names: &[String]) -> Result<Assembled, String> {
    let nothing = || Assembled {
        text: String::new(),
        short: Vec::new(),
    };
    // No invoked name: no scan, no I/O — a turn without /name costs nothing.
    if names.is_empty() {
        return Ok(nothing());
    }
    let registry = load_registry(app)?;
    if registry.sources.is_empty() {
        return Ok(nothing());
    }
    let mut unread: Vec<String> = Vec::new();
    let outcome = scan_sources(&registry);
    for issue in &outcome.issues {
        log::warn!("skills: {issue}");
    }
    let mut items: Vec<(String, String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for name in names {
        // The typed token is slugged before lookup: the picker inserts the
        // slug grammar, but a hand-typed token may carry case or stray
        // characters the slug absorbs.
        let key = slugify(name);
        if key.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        let Some(doc) = outcome.name_index.get(&key) else {
            log::warn!("skills: no skill named {name}");
            continue;
        };
        // The scan already read every skill file's frontmatter to build the
        // name index; here only the INVOKED documents are read again — once
        // per name — because the scan never retained their bodies.
        let text = match load_skill_file(Path::new(&doc.path)) {
            Ok(Some((text, _))) => text,
            Ok(None) => {
                unread.push(doc.name.clone());
                continue;
            }
            Err(e) => {
                log::warn!("skills: cannot read invoked {}: {e}", doc.path);
                unread.push(doc.name.clone());
                continue;
            }
        };
        let (_fm, rest) = parse_frontmatter(&text);
        let body = rest.trim();
        // A document with no body contributes a heading and nothing else —
        // skip it instead of spending section budget on it.
        if body.is_empty() {
            unread.push(doc.name.clone());
            continue;
        }
        items.push((doc.name.clone(), doc.description.clone(), body.to_string()));
    }
    let (text, mut short) = assemble_chunks_noting(&items);
    unread.append(&mut short);
    Ok(Assembled {
        text,
        short: unread,
    })
}

// ---------------------------------------------------------------------------
// Registry persistence
// ---------------------------------------------------------------------------

fn registry_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("skills").join("registry.json"))
}

/// Loads the registry. A missing file is the default (no sources); a
/// corrupt file is an ERROR, never silently reset — persisted data must not
/// disappear without the user seeing why (commands surface it; chat
/// assembly degrades to "no skills").
fn load_registry(app: &tauri::AppHandle) -> Result<SkillsRegistry, String> {
    let path = registry_path(app)?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("skills registry is corrupt ({}): {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SkillsRegistry::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Persists the registry atomically (temp file + rename), so a crash mid-
/// write cannot leave a half-written registry behind.
fn persist_registry(app: &tauri::AppHandle, registry: &SkillsRegistry) -> Result<(), String> {
    let path = registry_path(app)?;
    let dir = path
        .parent()
        .ok_or_else(|| "registry path has no parent".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let temp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create temp file in {}: {e}", dir.display()))?;
    let json = serde_json::to_vec_pretty(registry)
        .map_err(|e| format!("cannot serialize registry: {e}"))?;
    std::fs::write(temp.path(), json).map_err(|e| format!("cannot write temp registry: {e}"))?;
    temp.persist(&path)
        .map_err(|e| format!("cannot replace {}: {e}", path.display()))?;
    Ok(())
}

/// Canonicalises a path, falling back to the raw string when it no longer
/// resolves (removing a stale source must still match its stored entry).
fn canonical_or_raw(raw: &str) -> String {
    Path::new(raw)
        .canonicalize()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| raw.to_string())
}

/// Validates a frontend-supplied source path: absolute, canonicalisable,
/// and of the declared kind (a file source must be a Markdown file).
fn validate_source_path(raw: &str, kind: SourceKind) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    let canon = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve path {raw}: {e}"))?;
    match kind {
        SourceKind::Dir if !canon.is_dir() => return Err(format!("not a directory: {raw}")),
        SourceKind::File => {
            if !canon.is_file() {
                return Err(format!("not a file: {raw}"));
            }
            if !is_markdown(&canon) {
                return Err(format!(
                    "skill files must be Markdown (.md/.markdown): {raw}"
                ));
            }
        }
        SourceKind::Dir => {}
    }
    Ok(canon)
}

/// Scans, syncs (deletion pruning + persist), and builds the report. Shared
/// by every command that returns one, so all of them report the same state.
/// Callers hold [`REGISTRY_MUTEX`]: the prune step persists what it loaded,
/// so it must not interleave with another command's load-modify-persist.
fn scan_into_report(
    app: &tauri::AppHandle,
    registry: &mut SkillsRegistry,
) -> Result<SkillsReport, String> {
    let outcome = scan_sources(registry);
    if prune_disabled(registry, &outcome.skills, &outcome.unclean) {
        persist_registry(app, registry)?;
    }
    Ok(build_report(outcome))
}

/// A path as the report shows it: without the `\\?\` prefix Windows'
/// `canonicalize` adds. The registry keeps the canonical spelling.
fn shown_path(path: &str) -> String {
    crate::commands::fs::plain_path(Path::new(path))
}

/// Whether two spellings (canonical or as shown) name the same entry: the
/// view sends back the shown spelling, and a path that no longer resolves
/// cannot be canonicalised again to match the stored one.
fn same_path(a: &str, b: &str) -> bool {
    a == b || shown_path(a) == shown_path(b)
}

/// The scan as the frontend gets it. Paths are rewritten here, after the
/// registry sync, so matching against the stored canonical paths is done.
fn build_report(outcome: ScanOutcome) -> SkillsReport {
    SkillsReport {
        skills: outcome
            .skills
            .into_iter()
            .map(|s| SkillEntry {
                path: shown_path(&s.path),
                source: shown_path(&s.source),
                ..s
            })
            .collect(),
        refs: outcome
            .refs
            .into_iter()
            .map(|r| SkillRef {
                path: shown_path(&r.path),
                skill: shown_path(&r.skill),
                ..r
            })
            .collect(),
        sources: outcome
            .sources
            .into_iter()
            .map(|s| SkillSourceInfo {
                path: shown_path(&s.path),
                ..s
            })
            .collect(),
        issues: outcome.issues,
        scanned_at: now_millis(),
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Serialises every registry load-modify-persist. Tauri runs commands
/// concurrently, and two overlapping commands (e.g. the startup scan and a
/// user toggle seconds later) would otherwise each persist a snapshot
/// loaded before the other's change — a silent lost update. Held across the
/// whole load→modify→persist→scan of each command; the read-only injection
/// path (`assemble_for_names`) does NOT take it: persists are atomic renames,
/// so a reader always sees a whole snapshot.
static REGISTRY_MUTEX: Mutex<()> = Mutex::new(());

/// Locks the registry for one command; a poisoned lock means an earlier
/// command panicked mid-update — fail visibly rather than risk the lost
/// update the mutex exists to prevent.
fn lock_registry() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    REGISTRY_MUTEX
        .lock()
        .map_err(|_| "skills registry lock poisoned".to_string())
}

/// Scans all registered sources, syncs the registry (deletion pruning), and
/// returns the library state. Async on the blocking pool: the walk does
/// file I/O and must not freeze the UI thread.
#[tauri::command]
pub async fn skills_scan(app: tauri::AppHandle) -> Result<SkillsReport, String> {
    tokio::task::spawn_blocking(move || {
        let _registry_lock = lock_registry()?;
        let mut registry = load_registry(&app)?;
        scan_into_report(&app, &mut registry)
    })
    .await
    .map_err(|e| format!("skills scan task failed: {e}"))?
}

/// Registers a source (a directory to walk, or a single Markdown file) and
/// rescans. Duplicate registrations are ignored (canonical path dedupe).
#[tauri::command]
pub async fn skills_add_source(
    app: tauri::AppHandle,
    path: String,
    kind: SourceKind,
) -> Result<SkillsReport, String> {
    tokio::task::spawn_blocking(move || {
        let _registry_lock = lock_registry()?;
        let canon = validate_source_path(&path, kind)?;
        let mut registry = load_registry(&app)?;
        let entry = SkillSource {
            path: canon.to_string_lossy().into_owned(),
            kind,
        };
        if !registry.sources.contains(&entry) {
            registry.sources.push(entry);
            persist_registry(&app, &registry)?;
        }
        scan_into_report(&app, &mut registry)
    })
    .await
    .map_err(|e| format!("skills add-source task failed: {e}"))?
}

/// Unregisters a source (and with it, on the next scan, its skills) and
/// rescans.
#[tauri::command]
pub async fn skills_remove_source(
    app: tauri::AppHandle,
    path: String,
) -> Result<SkillsReport, String> {
    tokio::task::spawn_blocking(move || {
        let _registry_lock = lock_registry()?;
        let key = canonical_or_raw(&path);
        let mut registry = load_registry(&app)?;
        let before = registry.sources.len();
        registry.sources.retain(|s| !same_path(&s.path, &key));
        if registry.sources.len() == before {
            return Err(format!("source not registered: {path}"));
        }
        persist_registry(&app, &registry)?;
        scan_into_report(&app, &mut registry)
    })
    .await
    .map_err(|e| format!("skills remove-source task failed: {e}"))?
}

/// Applies enable/disable changes (a batch — a group toggle is one call)
/// and rescans, so the returned report reflects the new state.
#[tauri::command]
pub async fn skills_set_enabled(
    app: tauri::AppHandle,
    changes: Vec<SkillEnableChange>,
) -> Result<SkillsReport, String> {
    tokio::task::spawn_blocking(move || {
        let _registry_lock = lock_registry()?;
        let mut registry = load_registry(&app)?;
        // Persist only on an actual mutation: a no-op batch (empty list, or
        // a toggle already in the desired state) must not rewrite the file.
        let mut mutated = false;
        for change in &changes {
            let key = canonical_or_raw(&change.path);
            if change.enabled {
                let before = registry.disabled.len();
                registry.disabled.retain(|p| !same_path(p, &key));
                mutated |= registry.disabled.len() != before;
            } else if !registry.disabled.iter().any(|p| same_path(p, &key)) {
                registry.disabled.push(key);
                mutated = true;
            }
        }
        if mutated {
            persist_registry(&app, &registry)?;
        }
        scan_into_report(&app, &mut registry)
    })
    .await
    .map_err(|e| format!("skills set-enabled task failed: {e}"))?
}

/// Reads one skill's body (frontmatter stripped, capped) for the preview
/// pane. Validation posture as `fs.rs`: absolute + canonicalisable + a
/// regular file.
#[tauri::command]
pub async fn skills_read(app: tauri::AppHandle, path: String) -> Result<SkillBody, String> {
    tokio::task::spawn_blocking(move || {
        let p = Path::new(&path);
        if !p.is_absolute() {
            return Err(format!("path must be absolute: {path}"));
        }
        let canon = p
            .canonicalize()
            .map_err(|e| format!("cannot resolve path {path}: {e}"))?;
        if !canon.is_file() {
            return Err(format!("not a file: {path}"));
        }
        // Type gate: the scan only ever discovers Markdown, so the preview
        // must not surface other file types that happen to sit in a source.
        if !is_markdown(&canon) {
            return Err(format!("not a Markdown file: {path}"));
        }
        // Posture: the preview reads ONLY inside registered sources — the
        // same escape guard the scan applies — so a preview call can never
        // surface an arbitrary file from outside the user-chosen directories.
        let registry = load_registry(&app)?;
        let inside = registry.sources.iter().any(|s| {
            Path::new(&s.path)
                .canonicalize()
                .map(|root| canon.starts_with(&root))
                .unwrap_or(false)
        });
        if !inside {
            return Err(format!("not inside a registered skills source: {path}"));
        }
        let Some((text, truncated)) = load_skill_file(&canon)? else {
            return Err(format!("not a regular file: {path}"));
        };
        let (_fm, rest) = parse_frontmatter(&text);
        Ok(SkillBody {
            body: rest.trim().to_string(),
            truncated,
        })
    })
    .await
    .map_err(|e| format!("skills read task failed: {e}"))?
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(dir: &Path, rel: &str, content: &str) -> PathBuf {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    // -- frontmatter ---------------------------------------------------------

    #[test]
    fn frontmatter_parses_flat_keys_and_tags() {
        let text = "---\nname: My Skill\ndescription: \"Does things\"\ngroup: writing\ntags: [alpha, beta]\n---\nBody here\n";
        let (fm, rest) = parse_frontmatter(text);
        assert_eq!(fm.name.as_deref(), Some("My Skill"));
        assert_eq!(fm.description.as_deref(), Some("Does things"));
        assert_eq!(fm.group.as_deref(), Some("writing"));
        assert_eq!(fm.tags, vec!["alpha".to_string(), "beta".to_string()]);
        assert_eq!(rest.trim(), "Body here");
    }

    #[test]
    fn frontmatter_accepts_comma_tags_and_single_quotes() {
        let text = "---\nname: x\ntags: 'one', two\n---\nbody";
        let (fm, _) = parse_frontmatter(text);
        assert_eq!(fm.tags, vec!["one".to_string(), "two".to_string()]);
    }

    #[test]
    fn duplicate_tags_are_deduped() {
        let text = "---\nname: x\ntags: [a, b, a]\n---\nbody";
        let (fm, _) = parse_frontmatter(text);
        assert_eq!(fm.tags, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn frontmatter_without_opening_fence_is_ignored() {
        let (fm, rest) = parse_frontmatter("# Just markdown\nname: nope\n");
        assert_eq!(fm, Frontmatter::default());
        assert!(rest.starts_with("# Just markdown"));
    }

    #[test]
    fn frontmatter_with_unclosed_fence_is_ignored() {
        let (fm, rest) = parse_frontmatter("---\nname: x\nno closing fence\n");
        assert_eq!(fm, Frontmatter::default());
        assert!(rest.starts_with("---"));
    }

    #[test]
    fn frontmatter_behind_bom_is_still_parsed() {
        let (fm, _) = parse_frontmatter("\u{feff}---\nname: bom\n---\nbody");
        assert_eq!(fm.name.as_deref(), Some("bom"));
    }

    #[test]
    fn unknown_frontmatter_keys_are_ignored() {
        let (fm, _) = parse_frontmatter("---\nname: x\nlicense: MIT\n---\nbody");
        assert_eq!(fm.name.as_deref(), Some("x"));
        assert_eq!(fm.tags, Vec::<String>::new());
    }

    // -- scanning ------------------------------------------------------------

    #[test]
    fn loose_file_without_name_is_not_a_skill() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "README.md", "# Not a skill\n");
        write_file(dir.path(), "real.md", "---\nname: Real\n---\nBody\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "Real");
    }

    #[test]
    fn skill_md_name_falls_back_to_directory() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "email/SKILL.md",
            "Just a body, no frontmatter.\n",
        );
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "email");
        assert_eq!(skills[0].group, UNGROUPED); // skill dir sits at the source root
    }

    #[test]
    fn group_falls_back_to_topic_folder() {
        let dir = tempfile::tempdir().unwrap();
        // Frontmatter group wins.
        write_file(
            dir.path(),
            "writing/a.md",
            "---\nname: A\ngroup: custom\n---\nbody\n",
        );
        // Topic folder for a loose file.
        write_file(dir.path(), "writing/b.md", "---\nname: B\n---\nbody\n");
        // Topic folder for a SKILL.md is the parent of the skill dir.
        write_file(
            dir.path(),
            "writing/email/SKILL.md",
            "---\nname: Email\n---\nbody\n",
        );
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        let by_name: Vec<(&str, &str)> = skills
            .iter()
            .map(|s| (s.name.as_str(), s.group.as_str()))
            .collect();
        assert!(by_name.contains(&("A", "custom")));
        assert!(by_name.contains(&("B", "writing")));
        assert!(by_name.contains(&("Email", "writing")));
    }

    #[test]
    fn hidden_and_heavy_dirs_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), ".git/x.md", "---\nname: Git\n---\n");
        write_file(dir.path(), "node_modules/y.md", "---\nname: Nm\n---\n");
        write_file(dir.path(), ".notes.md", "---\nname: Dot\n---\n");
        write_file(dir.path(), "ok/z.md", "---\nname: Ok\n---\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "Ok");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_outside_the_source_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = write_file(outside.path(), "secret.md", "---\nname: Secret\n---\n");
        std::os::unix::fs::symlink(target, dir.path().join("linked.md")).unwrap();
        write_file(dir.path(), "ok.md", "---\nname: Ok\n---\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        let issues = outcome.issues;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "Ok");
        assert!(issues.iter().any(|i| i.contains("outside the source")));
    }

    #[test]
    fn file_source_reads_the_single_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = write_file(dir.path(), "one.md", "---\nname: One\n---\nbody\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: file.to_string_lossy().into_owned(),
                kind: SourceKind::File,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        let sources = outcome.sources;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "One");
        assert_eq!(sources[0].skill_count, 1);
        assert!(!sources[0].stale);
    }

    #[test]
    fn stale_source_is_flagged() {
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: "/nonexistent/skills".to_string(),
                kind: SourceKind::Dir,
            }],
            disabled: Vec::new(),
        };
        let outcome = scan_sources(&registry);
        let sources = outcome.sources;
        let issues = outcome.issues;
        assert!(sources[0].stale);
        assert!(issues.iter().any(|i| i.contains("missing or unreadable")));
        // A stale source is unclean: pruning must keep its disabled entries.
        assert_eq!(outcome.unclean, vec!["/nonexistent/skills"]);
    }

    #[test]
    fn disabled_skills_are_marked() {
        let dir = tempfile::tempdir().unwrap();
        let file = write_file(dir.path(), "a.md", "---\nname: A\n---\nbody\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![canonical_or_raw(&file.to_string_lossy())],
        };
        let outcome = scan_sources(&registry);
        let skills = outcome.skills;
        assert!(!skills[0].enabled);
        // A hidden skill must not resolve through /name.
        assert!(!outcome.name_index.contains_key("a"));
    }

    #[test]
    fn pruning_drops_disabled_entries_for_deleted_files() {
        let dir = tempfile::tempdir().unwrap();
        let gone = write_file(dir.path(), "gone.md", "---\nname: Gone\n---\n");
        let mut registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![
                gone.to_string_lossy().into_owned(),
                "/still/here.md".to_string(),
            ],
        };
        // Clean source, nothing discovered: the deleted file's entry AND
        // the orphan (no registered source owns it) are pruned.
        assert!(prune_disabled(&mut registry, &[], &[]));
        assert!(registry.disabled.is_empty());
        // Nothing to prune: no change, no persist needed.
        assert!(!prune_disabled(&mut registry, &[], &[]));
    }

    #[test]
    fn pruning_keeps_entries_under_unclean_sources() {
        let dir = tempfile::tempdir().unwrap();
        let gone = write_file(dir.path(), "gone.md", "---\nname: Gone\n---\n");
        let mut registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![gone.to_string_lossy().into_owned()],
        };
        // The source scanned uncleanly (e.g. an unmounted volume): the
        // entry survives — a transient failure must never silently
        // re-enable a user-disabled skill.
        let unclean = vec![dir.path().to_string_lossy().into_owned()];
        assert!(!prune_disabled(&mut registry, &[], &unclean));
        assert_eq!(registry.disabled.len(), 1);
    }

    #[test]
    fn oversized_skill_is_truncated_and_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let mut content = String::from("---\nname: Big\n---\n");
        content.push_str(&"x".repeat((MAX_SKILL_BYTES + 1024) as usize));
        let path = write_file(dir.path(), "big.md", &content);
        let (text, truncated) = load_skill_file(&path).unwrap().unwrap();
        assert!(truncated);
        assert_eq!(text.len() as u64, MAX_SKILL_BYTES);
    }

    // -- assembly --------------------------------------------------------------

    #[test]
    fn oversized_utf8_cut_mid_char_is_truncated_not_rejected() {
        let dir = tempfile::tempdir().unwrap();
        // A 4-byte emoji straddling the cap: the cut backs off to the char
        // boundary instead of rejecting the whole valid file.
        let mut content = String::from("---\nname: Big\n---\n");
        content.push_str(&"a".repeat(MAX_SKILL_BYTES as usize - content.len() - 2));
        content.push('🦀');
        content.push_str("tail filler to push the file over the cap");
        let path = write_file(dir.path(), "big.md", &content);
        let (text, truncated) = load_skill_file(&path).unwrap().unwrap();
        assert!(truncated);
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
        assert!(text.starts_with("---\nname: Big\n---\naaa"));
    }

    #[test]
    fn oversized_corrupt_file_is_rejected_not_silently_cut() {
        let dir = tempfile::tempdir().unwrap();
        let mut content = vec![b'a'; MAX_SKILL_BYTES as usize + 100];
        // Genuine corruption in the MIDDLE of the cap region: not a cut,
        // so the file is rejected instead of quietly half-accepted.
        content[MAX_SKILL_BYTES as usize / 2] = 0xFF;
        let path = dir.path().join("corrupt.md");
        std::fs::write(&path, &content).unwrap();
        assert!(load_skill_file(&path).is_err());
    }

    #[test]
    fn assembly_includes_invoked_documents_in_order() {
        let items = vec![
            (
                "Alpha".to_string(),
                "desc a".to_string(),
                "body of Alpha".to_string(),
            ),
            (
                "Gamma".to_string(),
                String::new(),
                "body of Gamma".to_string(),
            ),
        ];
        let text = assemble_chunks(&items);
        assert!(text.contains("Alpha"));
        assert!(text.contains("Gamma"));
        let ai = text.find("Alpha").unwrap();
        let gi = text.find("Gamma").unwrap();
        assert!(ai < gi);
    }

    #[test]
    fn assembly_is_empty_without_invoked_documents() {
        assert!(assemble_chunks(&[]).is_empty());
        // What does not fit is named: the one cut at the budget and the one
        // after it; a section that fits names nothing.
        let big = "x".repeat(MAX_SKILLS_TOTAL_BYTES as usize);
        let item = |name: &str, body: &str| (name.to_string(), String::new(), body.to_string());
        let (_, short) = assemble_chunks_noting(&[
            item("first", "short"),
            item("second", &big),
            item("third", "never reached"),
        ]);
        assert_eq!(short, ["second", "third"]);
        assert!(assemble_chunks_noting(&[item("only", "fits")]).1.is_empty());
    }

    #[test]
    fn assembly_stops_at_the_total_budget() {
        let big = "x".repeat((MAX_SKILLS_TOTAL_BYTES / 2) as usize);
        let items = vec![
            ("First".to_string(), String::new(), big.clone()),
            ("Second".to_string(), String::new(), big.clone()),
            ("Third".to_string(), String::new(), big),
        ];
        let text = assemble_chunks(&items);
        assert!(text.contains("First"));
        // The second chunk exceeds the remaining budget: it is cut (its
        // header may survive) and the section ends — the third never joins.
        assert!(!text.contains("Third"));
        assert!(text.len() as u64 <= MAX_SKILLS_TOTAL_BYTES);
    }

    // -- reference documents ----------------------------------------------------

    #[test]
    fn ref_docs_next_to_skill_md_are_collected_not_listed_as_skills() {
        let dir = tempfile::tempdir().unwrap();
        // Canonicalised: the scan reports canonical paths, and a temp dir can
        // sit behind a symlink (macOS /var -> /private/var).
        let skill = write_file(
            dir.path(),
            "topic/mine/SKILL.md",
            "---\nname: mine\n---\nmain body\n",
        )
        .canonicalize()
        .unwrap();
        write_file(
            dir.path(),
            "topic/mine/HUNTING.md",
            "# Hunting\n\nhow to hunt\n",
        );
        write_file(
            dir.path(),
            "topic/mine/NOTES.markdown",
            "# Notes\n\nside notes\n",
        );
        // A README OUTSIDE the skill directory stays noise.
        write_file(dir.path(), "topic/README.md", "# Readme\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        // Exactly one library entry: the SKILL.md.
        assert_eq!(outcome.skills.len(), 1);
        let mut names: Vec<&str> = outcome.refs.iter().map(|r| r.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["hunting", "notes"]);
        for r in &outcome.refs {
            assert!(r.enabled);
            assert_eq!(r.skill, skill.to_string_lossy());
        }
        // Enabled refs are loadable through /name.
        assert!(outcome.name_index.contains_key("hunting"));
    }

    #[test]
    fn refs_resolve_beside_a_lowercased_skill_md() {
        // A case-insensitive filesystem accepts `skill.md` as the skill file;
        // the owner lookup must find it regardless of casing, or the refs
        // beside it are silently dropped.
        let dir = tempfile::tempdir().unwrap();
        let skill = write_file(dir.path(), "mine/skill.md", "---\nname: mine\n---\nmain\n")
            .canonicalize()
            .unwrap();
        write_file(dir.path(), "mine/HUNTING.md", "# Hunting\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        assert_eq!(outcome.skills.len(), 1);
        let r = outcome.refs.iter().find(|r| r.name == "hunting").unwrap();
        assert_eq!(r.skill, skill.to_string_lossy());
        assert!(outcome.name_index.contains_key("hunting"));
    }

    #[test]
    fn ref_name_colliding_with_a_skill_name_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        // A real skill named "hunting" elsewhere...
        write_file(
            dir.path(),
            "elsewhere/hunting.md",
            "---\nname: hunting\n---\nskill\n",
        );
        // ...and a reference doc that would derive the same name.
        write_file(dir.path(), "mine/SKILL.md", "---\nname: mine\n---\nmain\n");
        write_file(dir.path(), "mine/HUNTING.md", "# Hunting\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        assert!(outcome.skills.iter().any(|s| s.name == "hunting"));
        assert!(!outcome.refs.iter().any(|r| r.name == "hunting"));
        // The skill keeps the name in the index.
        assert_eq!(
            outcome.name_index.get("hunting").map(|d| d.path.clone()),
            Some(
                outcome
                    .skills
                    .iter()
                    .find(|s| s.name == "hunting")
                    .unwrap()
                    .path
                    .clone()
            )
        );
    }

    #[test]
    fn duplicate_ref_slugs_in_one_dir_resolve_by_path_not_read_dir_order() {
        // `HUNTING.md` and `hunting.md` derive the same slug; the lexicographically
        // first path must win on every machine, not whichever read_dir returned.
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "mine/SKILL.md", "---\nname: mine\n---\nmain\n");
        let upper = write_file(dir.path(), "mine/HUNTING.md", "# Upper\n");
        write_file(dir.path(), "mine/hunting.md", "# lower\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        let r = outcome.refs.iter().find(|r| r.name == "hunting").unwrap();
        assert_eq!(r.path, upper.canonicalize().unwrap().to_string_lossy());
    }

    #[test]
    fn disabled_skill_makes_its_refs_unloadable() {
        let dir = tempfile::tempdir().unwrap();
        // Canonicalised: the disable list is matched against the scan's
        // canonical paths (temp dirs can sit behind a symlink).
        let skill = write_file(dir.path(), "mine/SKILL.md", "---\nname: mine\n---\nmain\n")
            .canonicalize()
            .unwrap();
        write_file(dir.path(), "mine/HUNTING.md", "# Hunting\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![skill.to_string_lossy().into_owned()],
        };
        let outcome = scan_sources(&registry);
        let r = outcome.refs.iter().find(|r| r.name == "hunting").unwrap();
        assert!(!r.enabled);
        assert!(!outcome.name_index.contains_key("hunting"));
    }

    #[test]
    fn spaced_names_and_dotted_files_slugify_for_the_token() {
        let dir = tempfile::tempdir().unwrap();
        write_file(
            dir.path(),
            "Email Assistant/SKILL.md",
            "---\nname: Email Assistant\n---\nmain\n",
        );
        write_file(dir.path(), "Email Assistant/HUNTING NOTES.md", "# Notes\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        // The library keeps the readable name; the token form is the slug.
        let s = outcome
            .skills
            .iter()
            .find(|s| s.slug == "email-assistant")
            .unwrap();
        assert_eq!(s.name, "Email Assistant");
        let r = outcome
            .refs
            .iter()
            .find(|r| r.slug == "hunting-notes")
            .unwrap();
        assert_eq!(r.name, "hunting notes");
        // Both resolve through /name.
        assert!(outcome.name_index.contains_key("email-assistant"));
        assert!(outcome.name_index.contains_key("hunting-notes"));
    }

    #[test]
    fn file_source_stays_a_skill_even_beside_a_skill_md() {
        let dir = tempfile::tempdir().unwrap();
        // The sibling SKILL.md exists, but the source is the FILE the user
        // registered explicitly: it must stay a library skill, not be
        // demoted to a reference document.
        write_file(dir.path(), "SKILL.md", "---\nname: Sibling\n---\nsibling\n");
        let file = write_file(dir.path(), "chosen.md", "---\nname: Chosen\n---\nbody\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: file.to_string_lossy().into_owned(),
                kind: SourceKind::File,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        assert_eq!(outcome.skills.len(), 1);
        assert_eq!(outcome.skills[0].name, "Chosen");
        assert!(outcome.refs.is_empty());
    }

    #[test]
    fn skill_md_itself_is_never_a_ref_of_itself() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "mine/SKILL.md", "---\nname: mine\n---\nmain\n");
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        assert!(outcome.refs.is_empty());
    }

    #[test]
    fn cap_respects_char_boundaries() {
        // 4-byte emoji straddling the cap: the cut backs off to the boundary.
        let text = format!("{}🦀{}", "a".repeat(10), "b".repeat(10));
        let (capped, cut) = cap_text(&text, 12);
        assert!(cut);
        assert_eq!(capped, "a".repeat(10));
        assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
    }

    // -- registry / validation ---------------------------------------------------

    #[test]
    fn registry_roundtrips_through_json() {
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: "/tmp/skills".to_string(),
                kind: SourceKind::Dir,
            }],
            disabled: vec!["/tmp/skills/a.md".to_string()],
        };
        let json = serde_json::to_vec_pretty(&registry).unwrap();
        let back: SkillsRegistry = serde_json::from_slice(&json).unwrap();
        assert_eq!(back.sources, registry.sources);
        assert_eq!(back.disabled, registry.disabled);
    }

    #[test]
    fn missing_registry_fields_default() {
        let back: SkillsRegistry = serde_json::from_slice(b"{}").unwrap();
        assert!(back.sources.is_empty());
        assert!(back.disabled.is_empty());
    }

    #[test]
    fn source_validation_rejects_bad_paths() {
        let err = validate_source_path("relative/path", SourceKind::Dir).unwrap_err();
        assert!(err.contains("absolute"));
        let missing = tempfile::tempdir().unwrap().path().join("x");
        let err = validate_source_path(&missing.to_string_lossy(), SourceKind::Dir).unwrap_err();
        assert!(err.contains("cannot resolve"));
    }

    #[test]
    fn source_validation_checks_kind_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        let file = write_file(dir.path(), "notes.txt", "x");
        // A file as a dir source: rejected.
        let err = validate_source_path(&file.to_string_lossy(), SourceKind::Dir).unwrap_err();
        assert!(err.contains("not a directory"));
        // A non-Markdown file source: rejected.
        let err = validate_source_path(&file.to_string_lossy(), SourceKind::File).unwrap_err();
        assert!(err.contains("Markdown"));
        // A directory as a file source: rejected.
        let err =
            validate_source_path(&dir.path().to_string_lossy(), SourceKind::File).unwrap_err();
        assert!(err.contains("not a file"));
        // A Markdown file: accepted.
        let md = write_file(dir.path(), "skill.md", "---\nname: x\n---\n");
        assert!(validate_source_path(&md.to_string_lossy(), SourceKind::File).is_ok());
    }

    // -- review fixes --------------------------------------------------------

    #[test]
    fn frontmatter_reads_block_description_and_list_tags() {
        let text = "---\nname: Mail\ndescription: >\n  Writes mails\n  in the house style.\ntags:\n  - mail\n  - \"style\"\n  - mail\ngroup: writing\n---\nbody\n";
        let (fm, rest) = parse_frontmatter(text);
        assert_eq!(fm.name.as_deref(), Some("Mail"));
        assert_eq!(
            fm.description.as_deref(),
            Some("Writes mails in the house style.")
        );
        assert_eq!(fm.tags, vec!["mail".to_string(), "style".to_string()]);
        assert_eq!(fm.group.as_deref(), Some("writing"));
        assert_eq!(rest.trim(), "body");
    }

    #[test]
    fn frontmatter_reads_unindented_list_and_literal_block() {
        let text = "---\nname: x\ntags:\n- a\n- b\ndescription: |-\n  One\n  two\n---\n";
        let (fm, _) = parse_frontmatter(text);
        assert_eq!(fm.tags, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(fm.description.as_deref(), Some("One two"));
    }

    #[test]
    fn nested_frontmatter_keys_are_not_read_as_top_level() {
        // `name` under an unknown key belongs to that key, not to the skill.
        let text = "---\nmetadata:\n  name: inner\n  tags: [x]\nname: outer\n---\n";
        let (fm, _) = parse_frontmatter(text);
        assert_eq!(fm.name.as_deref(), Some("outer"));
        assert!(fm.tags.is_empty());
    }

    #[test]
    fn slug_writes_out_umlauts() {
        assert_eq!(slugify("Prüfung"), "pruefung");
        assert_eq!(slugify("Größen Übersicht"), "groessen-uebersicht");
        assert_eq!(slugify("Email Assistant"), "email-assistant");
        assert_eq!(slugify("日本語"), "");
    }

    #[test]
    fn disabled_skills_ref_does_not_block_an_enabled_one() {
        let dir = tempfile::tempdir().unwrap();
        // `a` sorts first and is switched off; both carry a reference.md.
        let off = write_file(dir.path(), "a/SKILL.md", "---\nname: Alpha\n---\nmain\n")
            .canonicalize()
            .unwrap();
        write_file(dir.path(), "a/reference.md", "# off\n");
        write_file(dir.path(), "b/SKILL.md", "---\nname: Beta\n---\nmain\n");
        let on_ref = write_file(dir.path(), "b/reference.md", "# on\n")
            .canonicalize()
            .unwrap();
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: dir.path().to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![off.to_string_lossy().into_owned()],
        };
        let outcome = scan_sources(&registry);
        assert_eq!(
            outcome.name_index.get("reference").map(|d| d.path.clone()),
            Some(on_ref.to_string_lossy().into_owned())
        );
        // Both stay listed: the enabled one loadable, the other shown as off.
        let listed: Vec<bool> = outcome
            .refs
            .iter()
            .filter(|r| r.slug == "reference")
            .map(|r| r.enabled)
            .collect();
        assert_eq!(listed.len(), 2);
        assert!(listed.contains(&true) && listed.contains(&false));
    }

    #[test]
    fn file_source_is_a_skill_whatever_the_registration_order() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "mail/SKILL.md", "---\nname: Mail\n---\nmain\n");
        let file = write_file(
            dir.path(),
            "mail/chosen.md",
            "---\nname: Chosen\n---\nbody\n",
        );
        // The directory was registered FIRST, the file second.
        let registry = SkillsRegistry {
            sources: vec![
                SkillSource {
                    path: dir.path().to_string_lossy().into_owned(),
                    kind: SourceKind::Dir,
                },
                SkillSource {
                    path: file.to_string_lossy().into_owned(),
                    kind: SourceKind::File,
                },
            ],
            disabled: vec![],
        };
        let outcome = scan_sources(&registry);
        assert!(outcome.skills.iter().any(|s| s.name == "Chosen"));
        assert!(outcome.refs.is_empty());
        // The rows keep the registration order, each with its own count.
        assert_eq!(outcome.sources[0].kind, SourceKind::Dir);
        assert_eq!(outcome.sources[0].skill_count, 1);
        assert_eq!(outcome.sources[1].kind, SourceKind::File);
        assert_eq!(outcome.sources[1].skill_count, 1);
    }

    #[test]
    fn report_paths_carry_no_verbatim_prefix_and_still_match_each_other() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "mine/SKILL.md", "---\nname: mine\n---\nmain\n");
        write_file(dir.path(), "mine/NOTES.md", "# notes\n");
        // Stored the way `skills_add_source` stores it: canonical.
        let canon = dir.path().canonicalize().unwrap();
        let registry = SkillsRegistry {
            sources: vec![SkillSource {
                path: canon.to_string_lossy().into_owned(),
                kind: SourceKind::Dir,
            }],
            disabled: vec![],
        };
        let report = build_report(scan_sources(&registry));
        let all = [
            &report.skills[0].path,
            &report.skills[0].source,
            &report.refs[0].path,
            &report.refs[0].skill,
            &report.sources[0].path,
        ];
        for path in all {
            assert!(!path.starts_with(r"\\?\"), "{path}");
        }
        assert_eq!(report.skills[0].source, report.sources[0].path);
        assert_eq!(report.refs[0].skill, report.skills[0].path);
        // What the view sends back still finds the stored canonical entry.
        assert!(same_path(
            &registry.sources[0].path,
            &report.sources[0].path
        ));
        assert!(!same_path(&report.skills[0].path, &report.refs[0].path));
    }
}
