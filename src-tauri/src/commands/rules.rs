//! Phase 1e — Rules: global / project / provider instructions for chat.
//!
//! Three scopes, combined in order (global → project → provider; later wins
//! on conflict, all are sent):
//! - **global**: the user-level agent rules file `~/.agents/AGENTS.md` —
//!   the same cross-tool convention as the project scope (moved off the app
//!   config dir on 2026-12-10; the old `rules/global.md` is migrated once).
//!   Edited from the chat strip's rules menu or the Rules page (the user
//!   asked 2026-12-06 that rules stay out of Settings — they are always on).
//! - **project**: `AGENTS.md` (the emerging cross-tool standard) and
//!   `NORN.md` recognised at the opened workspace root — direct children
//!   only, never a recursive scan.
//! - **provider**: per-provider instructions carried on the provider record
//!   (`ProviderConfig.instructions`), e.g. "answer in this model's house
//!   style".
//!
//! Security posture (same as `commands/fs.rs`, global rule §5C): every
//! frontend-supplied path is validated (absolute + canonicalisable), all file
//! reads are size-capped with `Read::take` (bounded against files growing
//! mid-read), oversized files are truncated with an explicit flag rather than
//! rejected silently, symlinked rule files are refused (a cloned repo must
//! not be able to point a scope at a file outside the workspace), read
//! failures are surfaced in the report rather than skipped silently, and rule
//! content is only ever read from the configured scopes — never from an
//! arbitrary path.
//!
//! The assembled text is injected as the system-prompt section of a turn
//! (Anthropic `system` blocks, OpenAI-compat system message, Gemini
//! `systemInstruction`) — the Phase 1c injection path, seeded here.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::Manager;

/// Hard cap for a single rule source (128 KiB). Files above the cap are
/// truncated at the cap and flagged, so one oversized file cannot starve the
/// context window or the IPC bridge.
pub const MAX_RULE_SOURCE_BYTES: u64 = 128 * 1024;

/// Project rule file names recognised at the workspace root (direct children
/// only — a recursive scan would be a path-confinement risk and a perf trap).
pub const PROJECT_RULE_NAMES: [&str; 2] = ["AGENTS.md", "NORN.md"];

/// Read in their place where a project has neither: many projects carry
/// their rules under this name only, and without it the model works there
/// with none.
pub const PROJECT_RULE_FALLBACK: &str = "CLAUDE.md";

/// Per-scope enable flags as sent from the frontend. All scopes default to
/// enabled: rules are on by default, the user opts out (roadmap 1e "Controls").
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RulesEnabled {
    #[serde(default = "yes")]
    pub global: bool,
    #[serde(default = "yes")]
    pub project: bool,
    #[serde(default = "yes")]
    pub provider: bool,
}

fn yes() -> bool {
    true
}

impl Default for RulesEnabled {
    fn default() -> Self {
        Self {
            global: true,
            project: true,
            provider: true,
        }
    }
}

/// The three rule scopes, in delivery order (later wins on conflict).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleScope {
    Global,
    Project,
    Provider,
}

/// What the frontend renders per scope: the strip's chips and the Settings
/// preview both read this, so "which rules are active" has one source.
#[derive(Debug, Clone, Serialize)]
pub struct RuleScopeReport {
    pub scope: RuleScope,
    /// Source file path for the disk-backed scopes; null for provider.
    pub path: Option<String>,
    /// Characters of rule text this scope contributes (0 when off/absent).
    pub chars: usize,
    /// True when the source exceeded [`MAX_RULE_SOURCE_BYTES`] and was cut.
    pub truncated: bool,
    /// Set when the scope is enabled but its source could not be read (corrupt
    /// bytes, permissions, symlink). The scope then contributes nothing and
    /// the UI must show the failure — silently skipping would let a user's
    /// rules stop applying with no cue.
    pub error: Option<String>,
    pub enabled: bool,
}

/// Assembled rules for one turn / the Settings preview.
#[derive(Debug, Clone, Serialize)]
pub struct RulesReport {
    pub scopes: Vec<RuleScopeReport>,
    /// The exact text the provider bus injects; empty when nothing is active.
    pub text: String,
    /// True when any scope was truncated (the UI warns explicitly).
    pub truncated: bool,
    /// True when this report performed the one-time move of the old
    /// config-dir global rules file to ~/.agents/AGENTS.md (the UI says so).
    pub global_migrated: bool,
}

/// What `chat_stream` receives for one turn: where project rules live and
/// which scopes are on. Provider instructions travel on the ProviderConfig.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatRulesRequest {
    /// Opened workspace root, or null when no folder is open.
    #[serde(default)]
    pub project_root: Option<String>,
    #[serde(default)]
    pub enabled: RulesEnabled,
}

/// User-level agent rules file: `~/.agents/AGENTS.md`, the same convention
/// other agent tools read (and the same file the user's standing rules for
/// their assistants live in). Moved off the app config dir on 2026-12-10;
/// the old location is migrated once (see [`migrate_legacy_global`]).
fn global_rules_path() -> Result<PathBuf, String> {
    let home =
        crate::paths::home_dir().ok_or_else(|| "cannot resolve home directory".to_string())?;
    Ok(home.join(".agents").join("AGENTS.md"))
}

/// The pre-migration location: the app config dir. Kept as the migration
/// source only — nothing writes here anymore.
fn legacy_global_rules_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    Ok(dir.join("rules").join("global.md"))
}

/// One-time move of the old config-dir global rules file to `~/.agents/
/// AGENTS.md`: copies the content when the new file is absent and the old
/// one exists with content. The old file is NEVER deleted (the user's data
/// stays where it was); the report flags the migration so the UI says so.
fn migrate_legacy_global(app: &tauri::AppHandle) -> bool {
    let legacy = match legacy_global_rules_path(app) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let target = match global_rules_path() {
        Ok(p) => p,
        Err(_) => return false,
    };
    migrate_legacy_file(&legacy, &target)
}

/// The migration itself, on plain paths. "Once" is recorded in a marker file
/// beside the old one: with "the new file is absent" as the only condition, a
/// user who deleted `~/.agents/AGENTS.md` to have no global rules got the old
/// ones copied back — and sent to the model — on the next turn.
fn migrate_legacy_file(legacy: &Path, target: &Path) -> bool {
    let marker = legacy.with_file_name("global.md.migrated");
    if marker.exists() || !legacy.is_file() {
        return false;
    }
    if target.exists() {
        // Settled already (migrated by an earlier build, or the user had the
        // new file all along): record it, so deleting the new file later
        // does not bring the old rules back.
        let _ = std::fs::write(&marker, b"");
        return false;
    }
    let content = match std::fs::read(legacy) {
        Ok(c) => c,
        Err(_) => return false,
    };
    if content.is_empty() {
        return false;
    }
    if let Some(dir) = target.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    if std::fs::write(target, content).is_err() {
        return false;
    }
    // After the copy, never before: a marker without the copy would drop the
    // user's rules for good.
    let _ = std::fs::write(&marker, b"");
    true
}

/// One loaded rule source: text plus whether the cap cut it.
#[derive(Debug)]
struct LoadedRule {
    text: String,
    path: Option<String>,
    truncated: bool,
}

/// Caps `text` at `max_bytes`, backing off to the nearest UTF-8 char
/// boundary. Returns `(capped text, was truncated)`.
///
/// Shared by the rules and skills size caps so the two subtle boundary
/// paths can never drift (the skills module caps its injected chunks and
/// provider-instruction-style texts with the same posture).
pub(crate) fn cap_text(text: &str, max_bytes: u64) -> (String, bool) {
    if text.len() as u64 <= max_bytes {
        return (text.to_string(), false);
    }
    let head = &text.as_bytes()[..max_bytes as usize];
    let end = match std::str::from_utf8(head) {
        Ok(_) => head.len(),
        Err(e) => {
            // The cut landed mid multi-byte character: `valid_up_to` is the
            // char boundary, so the lossy decode is a no-op on the valid
            // prefix (a valid file must not break every turn).
            log::warn!("text cut at a char boundary by the size cap");
            e.valid_up_to()
        }
    };
    (String::from_utf8_lossy(&head[..end]).into_owned(), true)
}

/// Caps decoded rule text at [`MAX_RULE_SOURCE_BYTES`].
///
/// Shared by the file-read and provider-instruction paths so the two caps
/// can never diverge.
fn cap_rule_text(text: &str) -> (String, bool) {
    cap_text(text, MAX_RULE_SOURCE_BYTES)
}

/// True when `tail` — the invalid bytes at the end of the cap region — is a
/// strict *prefix* of one valid UTF-8 sequence, i.e. the size cap cut
/// mid-character. Anything else (an invalid lead byte, a wrong continuation,
/// a complete-looking sequence) is genuine corruption.
///
/// The previous `valid_up_to() + 3 >= head.len()` guard misclassified
/// corruption whenever the bad byte fell in the last three bytes of the cap
/// region as a size cut; its rationale was also wrong —
/// Unicode scalar values span up to **4** bytes, not 3.
///
/// Shared with `skills.rs` (same cap posture, same cut-vs-corruption
/// distinction).
pub(crate) fn is_incomplete_tail(tail: &[u8]) -> bool {
    let Some(&lead) = tail.first() else {
        return false;
    };
    // Sequence length and the allowed range of the second byte (the first
    // byte narrows some ranges to keep overlong forms and surrogates out).
    let (expected, second_min, second_max) = match lead {
        0xC2..=0xDF => (2, 0x80, 0xBF),
        0xE0 => (3, 0xA0, 0xBF),
        0xE1..=0xEC => (3, 0x80, 0xBF),
        0xED => (3, 0x80, 0x9F), // excludes surrogates D800..DFFF
        0xEE..=0xEF => (3, 0x80, 0xBF),
        0xF0 => (4, 0x90, 0xBF),
        0xF1..=0xF3 => (4, 0x80, 0xBF),
        0xF4 => (4, 0x80, 0x8F),
        // 0x00..=0xC1, 0xF5..=0xFF: never a valid lead byte.
        _ => return false,
    };
    // A complete sequence here would have decoded validly (valid_up_to is
    // the longest valid prefix), so anything at least `expected` bytes long
    // is corruption, not a cut.
    if tail.len() >= expected {
        return false;
    }
    // The bytes present must still be valid prefixes of the sequence.
    for (i, b) in tail[1..].iter().enumerate() {
        let (min, max) = if i == 0 {
            (second_min, second_max)
        } else {
            (0x80, 0xBF)
        };
        if *b < min || *b > max {
            return false;
        }
    }
    true
}

/// Re-verifies an opened rule file against symlink redirection through the
/// *open descriptor*, closing the stat-then-open TOCTOU window the plain
/// `symlink_metadata` check leaves: between the two calls a
/// concurrent process could swap the file for a symlink pointing outside the
/// workspace. On Linux/macOS the fd resolves to its target via
/// `/proc/self/fd` (resp. `/dev/fd`); if the target is not the file's own
/// name inside its canonicalised parent directory, the open went through a
/// symlink and the read is refused — fail closed, including when the fd
/// cannot be verified.
///
/// Other platforms (notably Windows) keep the best-effort `symlink_metadata`
/// check only: std exposes no `O_NOFOLLOW`. The residual window there needs
/// an attacker with write access to the workspace *during* a turn, who could
/// otherwise plant the very same content directly.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_open_target(file: &std::fs::File, path: &Path) -> Result<(), String> {
    use std::os::unix::io::AsRawFd;
    let fd_dir = if cfg!(target_os = "macos") {
        "/dev/fd"
    } else {
        "/proc/self/fd"
    };
    let target = std::fs::read_link(format!("{fd_dir}/{}", file.as_raw_fd()))
        .map_err(|e| format!("cannot verify {}: {e}", path.display()))?;
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent: {}", path.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("path has no file name: {}", path.display()))?;
    // The parent is canonicalised (a symlinked *directory* above the file is
    // fine); only the final component must not be a symlink.
    let expected = parent
        .canonicalize()
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?
        .join(name);
    if target != expected {
        return Err(format!("refusing symlinked rule file: {}", path.display()));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_open_target(_file: &std::fs::File, _path: &Path) -> Result<(), String> {
    Ok(()) // see docs: best-effort symlink_metadata check only on these platforms
}

/// Reads a rule file capped at [`MAX_RULE_SOURCE_BYTES`].
///
/// A missing file yields `Ok(None)` (scopes are optional); an unreadable one
/// is an error surfaced to the user. The read is bounded with `take`, closing
/// the stat-then-read TOCTOU gap for files growing while we read.
fn read_rule_file(path: &Path) -> Result<Option<LoadedRule>, String> {
    // `symlink_metadata` on purpose, not `metadata`: a symlinked
    // AGENTS.md/NORN.md would let a cloned repo point "project rules" at any
    // readable file outside the workspace (e.g. ~/.ssh/id_rsa) and have its
    // contents auto-sent to the provider every turn. The
    // link itself is rejected as an error so the report shows it, instead of
    // silently reading through or silently skipping.
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlinked rule file: {}", path.display()));
    }
    if !meta.is_file() {
        return Ok(None); // a directory named like a rule file is not one
    }
    // Open with O_NONBLOCK (Unix): a FIFO or device swapped in during the
    // stat-then-open window would otherwise block `open(2)` forever on a
    // read-only FIFO — leaking a blocking-pool thread per turn until the
    // pool exhausts. With O_NONBLOCK the open returns at
    // once and the fstat below rejects the non-regular file. `custom_flags`
    // is OR-ed into std's own flags, so regular files are unaffected.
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
    // fstat through the *open descriptor*: race-free (the fd refers to the
    // opened inode, which cannot be swapped afterwards), unlike the stat
    // above. Anything that is not a regular file — FIFO, device, socket —
    // is refused instead of read.
    if !handle
        .metadata()
        .map_err(|e| format!("cannot stat opened {}: {e}", path.display()))?
        .is_file()
    {
        return Err(format!("not a regular file: {}", path.display()));
    }
    // Close the stat-then-open symlink race through the open descriptor
    //; no-op on platforms without an fd-resolvable path.
    verify_open_target(&handle, path)?;
    let mut buf: Vec<u8> = Vec::new();
    handle
        .by_ref()
        .take(MAX_RULE_SOURCE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let over_cap = buf.len() as u64 > MAX_RULE_SOURCE_BYTES;
    // Decode only the cap region: invalid bytes BEYOND the cap are irrelevant
    // (the file gets cut there anyway), while invalid bytes INSIDE it are
    // corruption — mislabeling those as "truncated at the cap" would send the
    // user resizing the wrong thing.
    let head = &buf[..MAX_RULE_SOURCE_BYTES.min(buf.len() as u64) as usize];
    let text = match std::str::from_utf8(head) {
        Ok(s) => {
            // One shared capping pass for file and provider paths (the region
            // is exactly at the cap when over_cap, so this trims any
            // mid-character tail uniformly).
            if over_cap {
                cap_rule_text(s).0
            } else {
                s.to_string()
            }
        }
        Err(e) if over_cap && is_incomplete_tail(&head[e.valid_up_to()..]) => {
            // The cap cut mid multi-byte character: the tail is a strict
            // prefix of one sequence, so this is a size cut, not corruption.
            log::warn!(
                "rules: {} cut at a char boundary by the size cap",
                path.display()
            );
            String::from_utf8_lossy(&buf[..e.valid_up_to()]).into_owned()
        }
        Err(_) => {
            return Err(format!(
                "not valid UTF-8 (binary or corrupt): {}",
                path.display()
            ));
        }
    };
    Ok(Some(LoadedRule {
        text,
        path: Some(path.to_string_lossy().into_owned()),
        truncated: over_cap,
    }))
}

/// Validates a frontend-supplied workspace root for project-rule discovery.
/// Same posture as `fs.rs::validate_path`: absolute, canonicalisable, and
/// must be a directory.
fn validate_workspace_root(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("path must be absolute: {raw}"));
    }
    let canon = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve path {raw}: {e}"))?;
    if !canon.is_dir() {
        return Err(format!("not a directory: {raw}"));
    }
    Ok(canon)
}

/// Gathers the enabled rule sources in delivery order.
///
/// Pure of Tauri state beyond the already-resolved global path, so the
/// ordering/truncation logic is unit-testable. Provider instructions are
/// capped like files (the provider record is frontend-persisted data and is
/// not trusted to stay small).
fn gather_rules(
    enabled: &RulesEnabled,
    global: Option<&LoadedRule>,
    // Read error of the global file (if any): surfaced in the report so a
    // corrupt/unreadable global file is visible in the UI, not just a log
    // line nobody sees in release builds.
    global_error: Option<&str>,
    // Reported even when the file does not exist yet, so the UI can offer
    // to create/open it at a known location.
    global_path: &str,
    project_root: Option<&Path>,
    // Workspace-root resolution error (stale/deleted folder), surfaced like
    // a file error so the chip never silently claims "no project rules".
    root_error: Option<&str>,
    provider_instructions: Option<&str>,
) -> (Vec<RuleScopeReport>, String, bool) {
    let mut reports = Vec::with_capacity(3);
    let mut sections: Vec<String> = Vec::new();
    let mut any_truncated = false;

    // -- global -------------------------------------------------------------
    {
        let loaded = if enabled.global { global } else { None };
        let (text, truncated) = match loaded {
            Some(l) => (l.text.clone(), l.truncated),
            None => (String::new(), false),
        };
        if truncated {
            any_truncated = true;
        }
        // `chars` counts what actually reaches the model: the delivered
        // section is `trim_end`ed, so trailing whitespace must not inflate
        // the count, and a whitespace-only file contributes no section at
        // all (must report 0) — otherwise the strip chip would disagree with
        // the delivery.
        let contributes = !text.trim().is_empty();
        let delivered = text.trim_end();
        if contributes {
            sections.push(format!("## Global rules\n{delivered}"));
        }
        reports.push(RuleScopeReport {
            scope: RuleScope::Global,
            path: Some(global_path.to_string()),
            chars: if contributes {
                delivered.chars().count()
            } else {
                0
            },
            truncated,
            // Only meaningful when the scope is on; an error on a disabled
            // scope would be noise.
            error: enabled
                .global
                .then(|| global_error.map(str::to_string))
                .flatten(),
            enabled: enabled.global,
        });
    }

    // -- project: AGENTS.md + NORN.md, direct children of the root only ----
    {
        let mut project_text = String::new();
        let mut project_path: Option<String> = None;
        let mut project_truncated = false;
        let mut project_error: Option<String> = None;
        // Body text only — the section headers this scope adds must not count
        // toward `chars`, or the same content would report different numbers
        // than the global/provider scopes.
        let mut project_body_chars = 0usize;
        if enabled.project
            && let Some(root) = project_root
        {
            for name in PROJECT_RULE_NAMES
                .into_iter()
                .chain([PROJECT_RULE_FALLBACK])
            {
                if name == PROJECT_RULE_FALLBACK && project_path.is_some() {
                    continue;
                }
                let candidate = root.join(name);
                // Discovery is best-effort — one odd file must not fail the
                // turn — but failures are recorded for the report, never
                // dropped silently.
                match read_rule_file(&candidate) {
                    Ok(Some(loaded)) => {
                        if loaded.truncated {
                            project_truncated = true;
                        }
                        // Record the path for any readable candidate, even one
                        // that contributes no text — the report contract is
                        // "source file path", not "file with content".
                        if project_path.is_none() {
                            project_path = loaded.path.clone();
                        }
                        if !loaded.text.trim().is_empty() {
                            // Count the delivered (trimmed) text, not the raw
                            // source — trailing whitespace never reaches the
                            // model.
                            project_body_chars += loaded.text.trim_end().chars().count();
                            project_text.push_str(&format!(
                                "{}\n{}",
                                if project_text.is_empty() {
                                    format!("## Project rules ({name})")
                                } else {
                                    format!("\n### {name}")
                                },
                                loaded.text.trim_end()
                            ));
                        }
                    }
                    Ok(None) => {} // absent: normal for most projects
                    Err(e) => {
                        log::warn!("rules: skipping project rule file: {e}");
                        if project_error.is_none() {
                            project_error = Some(e);
                        }
                    }
                }
            }
        }
        if project_truncated {
            any_truncated = true;
        }
        if !project_text.is_empty() {
            sections.push(project_text);
        }
        reports.push(RuleScopeReport {
            scope: RuleScope::Project,
            path: project_path,
            chars: project_body_chars,
            truncated: project_truncated,
            // A failed workspace-root resolution surfaces here too — the
            // caller (load_and_assemble) passes it in as `root_error`.
            error: root_error
                .map(str::to_string)
                .or(project_error)
                .filter(|_| enabled.project),
            enabled: enabled.project,
        });
    }

    // -- provider: instructions on the provider record -----------------------
    {
        let raw = if enabled.provider {
            provider_instructions
        } else {
            None
        };
        // Same shared cap as the file paths: the provider
        // record is frontend-persisted data and is not trusted to stay small.
        let (text, truncated) = match raw {
            Some(raw) => cap_rule_text(raw),
            None => (String::new(), false),
        };
        if truncated {
            any_truncated = true;
        }
        // Same contributes-only rule as the other scopes, and `chars` counts
        // the delivered (trimmed) text, not the raw source.
        let contributes = !text.trim().is_empty();
        let delivered = text.trim_end();
        if contributes {
            sections.push(format!("## Provider instructions\n{delivered}"));
        }
        reports.push(RuleScopeReport {
            scope: RuleScope::Provider,
            path: None,
            chars: if contributes {
                delivered.chars().count()
            } else {
                0
            },
            truncated,
            error: None, // instructions come from the provider record; they cannot fail to read
            enabled: enabled.provider,
        });
    }

    (reports, sections.join("\n\n"), any_truncated)
}

/// Builds the report from already-loaded sources (testable core).
// Seven parameters, but each is a distinct input the tests exercise
// independently; grouping them into a struct would only move the noise.
#[allow(clippy::too_many_arguments)]
fn build_report(
    enabled: &RulesEnabled,
    global: Option<&LoadedRule>,
    global_error: Option<&str>,
    global_path: &str,
    project_root: Option<&Path>,
    root_error: Option<&str>,
    provider_instructions: Option<&str>,
) -> RulesReport {
    let (scopes, text, truncated) = gather_rules(
        enabled,
        global,
        global_error,
        global_path,
        project_root,
        root_error,
        provider_instructions,
    );
    RulesReport {
        scopes,
        text,
        truncated,
        // Pure assembler: the migration flag is stamped by the caller that
        // had the app handle (load_and_assemble).
        global_migrated: false,
    }
}

/// Loads every enabled scope from disk/inputs and assembles them.
///
/// Shared by `rules_report` (strip chips) and `chat_stream` (the text
/// actually injected), so what the UI shows and what the model receives can
/// never drift apart.
pub fn load_and_assemble(
    app: &tauri::AppHandle,
    project_root: Option<&str>,
    provider_instructions: Option<&str>,
    enabled: &RulesEnabled,
) -> Result<RulesReport, String> {
    let migrated = migrate_legacy_global(app);
    let path = global_rules_path()?;
    // The global load is best-effort: a corrupt or
    // over-cap global file must not null the whole report — that would hide
    // the only in-app repair path (the strip's "Open global rules file",
    // which opens the file through the generic editor fs commands). The
    // error travels on in the report so the UI can show it (a log::warn
    // alone is invisible in release builds). It is also skipped entirely
    // when the scope is off, so "disable all rules" really costs no disk
    // I/O per turn.
    let (global, global_error) = if enabled.global {
        match read_rule_file(&path) {
            Ok(g) => (g, None),
            Err(e) => {
                log::warn!("rules: ignoring unreadable global rules file: {e}");
                (None, Some(e))
            }
        }
    } else {
        (None, None)
    };
    // Project scope is best-effort: a stale workspace path —
    // the folder was deleted/renamed while open, and the UI never clears
    // `workspacePath` — must degrade to "no project rules", not hard-fail
    // every chat turn until restart. As with the global file, the failure is
    // surfaced in the report, not only logged. The whole resolution is also
    // skipped when the scope is off: canonicalising a stale
    // or network-mounted root for a report that discards the result anyway
    // would pay syscalls per turn for nothing.
    let (root, root_error) = if enabled.project {
        match project_root {
            Some(raw) => match validate_workspace_root(raw) {
                Ok(p) => (Some(p), None),
                Err(e) => {
                    log::warn!("rules: ignoring unreadable workspace root: {e}");
                    (None, Some(e))
                }
            },
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let report = build_report(
        enabled,
        global.as_ref(),
        global_error.as_deref(),
        &path.to_string_lossy(),
        root.as_deref(),
        root_error.as_deref(),
        provider_instructions,
    );
    Ok(RulesReport {
        global_migrated: migrated,
        ..report
    })
}

/// Creates the global rules file empty if it does not exist yet, and returns
/// its path.
///
/// One round trip replaces a get-then-create dance that could not tell
/// "absent" from "exists and empty". Creation is
/// race-free: `create_new` (O_EXCL) fails with AlreadyExists instead of
/// overwriting, so two concurrent callers — or an external editor creating
/// the file at the same instant — cannot clobber freshly written content
///. An already-existing file is left untouched.
#[tauri::command]
pub fn rules_global_ensure(_app: tauri::AppHandle) -> Result<String, String> {
    let path = global_rules_path()?;
    let dir = path
        .parent()
        .ok_or_else(|| "global rules path has no parent".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(_) => {} // created empty; the editor fills it in
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot create {}: {e}", path.display())),
    }
    Ok(path.to_string_lossy().into_owned())
}

/// The global rules file path. Resolvable independently of any report, so
/// the chat strip's "Open global rules file" never dead-ends — even when the
/// file is corrupt/oversized or the last report failed.
#[tauri::command]
pub fn rules_global_path(_app: tauri::AppHandle) -> Result<String, String> {
    Ok(global_rules_path()?.to_string_lossy().into_owned())
}

/// Assembled rules report for the strip chips. Reads the same sources
/// `chat_stream` will, so the chips are exact.
///
/// Async on the blocking pool for the same reason as `chat_stream`: the
/// refresh runs on every workspace change, provider switch and toggle, and a
/// hung network-mounted rule file must not freeze the UI thread.
#[tauri::command]
pub async fn rules_report(
    app: tauri::AppHandle,
    project_root: Option<String>,
    provider_instructions: Option<String>,
    enabled: RulesEnabled,
) -> Result<RulesReport, String> {
    tokio::task::spawn_blocking(move || {
        load_and_assemble(
            &app,
            project_root.as_deref(),
            provider_instructions.as_deref(),
            &enabled,
        )
    })
    .await
    .map_err(|e| format!("rules report task failed: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(text: &str) -> LoadedRule {
        LoadedRule {
            text: text.to_string(),
            path: Some("/x/global.md".into()),
            truncated: false,
        }
    }

    /// Ordering contract (roadmap 1e): global → project → provider, all sent,
    /// `CLAUDE.md` stands in only where the project has no rule file of
    /// its own.
    #[test]
    fn claude_md_is_read_only_without_the_project_files() {
        let enabled = RulesEnabled::default();
        let report = |dir: &Path| {
            build_report(&enabled, None, None, "/x/global.md", Some(dir), None, None).text
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "claude body").unwrap();
        let alone = report(dir.path());
        assert!(alone.contains("## Project rules (CLAUDE.md)"), "{alone}");
        assert!(alone.contains("claude body"));
        std::fs::write(dir.path().join("NORN.md"), "norn body").unwrap();
        let both = report(dir.path());
        assert!(
            both.contains("norn body") && !both.contains("claude body"),
            "{both}"
        );
    }

    /// later wins on conflict — which only works if later text comes later.
    #[test]
    fn sections_are_ordered_global_project_provider() {
        let enabled = RulesEnabled::default();
        let g = loaded("global body");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "project body").unwrap();
        let report = build_report(
            &enabled,
            Some(&g),
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            Some("provider body"),
        );
        assert!(!report.text.is_empty());
        let gi = report.text.find("Global rules").unwrap();
        let pi = report.text.find("Project rules").unwrap();
        let vi = report.text.find("Provider instructions").unwrap();
        assert!(gi < pi && pi < vi, "wrong section order: {}", report.text);
        assert!(!report.truncated);
        assert_eq!(report.scopes.len(), 3);
        // The global scope always reports its file path, even before the
        // file exists — the UI offers to create/open it from there.
        let global = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Global)
            .unwrap();
        assert_eq!(global.path.as_deref(), Some("/x/global.md"));
    }

    /// A disabled scope contributes nothing, and the report says so.
    #[test]
    fn disabled_scopes_are_excluded() {
        let enabled = RulesEnabled {
            global: false,
            project: true,
            provider: false,
        };
        let g = loaded("global body");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("NORN.md"), "project body").unwrap();
        let report = build_report(
            &enabled,
            Some(&g),
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            Some("provider body"),
        );
        assert!(!report.text.contains("global body"));
        assert!(!report.text.contains("provider body"));
        assert!(report.text.contains("project body"));
        let global = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Global)
            .unwrap();
        assert!(!global.enabled && global.chars == 0);
    }

    /// Nothing enabled/absent → empty text, no sections.
    #[test]
    fn empty_when_nothing_active() {
        let enabled = RulesEnabled {
            global: false,
            project: false,
            provider: false,
        };
        let report = build_report(&enabled, None, None, "/x/global.md", None, None, None);
        assert!(report.text.is_empty());
        assert!(!report.truncated);
        // Path still reported with the file absent (UI creates it on demand).
        let global = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Global)
            .unwrap();
        assert_eq!(global.path.as_deref(), Some("/x/global.md"));
        assert_eq!(global.chars, 0);
    }

    /// Project discovery only recognises the two known names at the root.
    #[test]
    fn only_known_project_names_are_picked_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "a").unwrap();
        std::fs::write(dir.path().join("OTHER.md"), "b").unwrap();
        let report = build_report(
            &RulesEnabled {
                global: false,
                project: true,
                provider: false,
            },
            None,
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            None,
        );
        assert!(report.text.contains("a"));
        assert!(!report.text.contains('b'));
    }

    /// The wire shape of `RulesEnabled` is a frontend contract: absent fields
    /// must default to enabled, and the JSON keys are the camelCase-free
    /// field names (`global`/`project`/`provider`).
    #[test]
    fn rules_enabled_defaults_to_all_on() {
        let parsed: RulesEnabled = serde_json::from_str("{}").unwrap();
        assert!(parsed.global && parsed.project && parsed.provider);
        let partial: RulesEnabled = serde_json::from_str(r#"{"project":false}"#).unwrap();
        assert!(partial.global && !partial.project && partial.provider);
    }

    /// Regression: `chars` counts delivered text only. A
    /// whitespace-only source must report 0 so the strip chip never claims a
    /// scope is active while nothing reaches the model.
    #[test]
    fn whitespace_only_sources_report_zero_chars() {
        let enabled = RulesEnabled::default();
        let g = loaded("   \n\n  ");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "\n\n").unwrap();
        let report = build_report(
            &enabled,
            Some(&g),
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            Some("   "),
        );
        assert!(report.text.is_empty());
        for scope_report in &report.scopes {
            assert_eq!(
                scope_report.chars, 0,
                "{:?} reported chars",
                scope_report.scope
            );
        }
    }

    /// Regression: invalid UTF-8 inside the cap region is
    /// corruption, not cap truncation — it must error, not be silently cut
    /// at the first bad byte and labelled "truncated at the size cap".
    #[test]
    fn corrupt_utf8_over_cap_is_an_error_not_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        // Valid prefix, one invalid byte, then padding past the cap.
        let mut bytes = vec![b'a'; 1024];
        bytes.push(0xFF);
        bytes.extend(std::iter::repeat_n(b'b', MAX_RULE_SOURCE_BYTES as usize));
        std::fs::write(&path, bytes).unwrap();
        assert!(read_rule_file(&path).is_err());
    }

    /// Regression: a corrupt byte landing in the last bytes
    /// of the cap region is corruption, not a size cut — the old
    /// `valid_up_to() + 3 >= head.len()` guard mislabelled exactly this case.
    #[test]
    fn corrupt_byte_near_cap_end_is_an_error_not_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        // Valid prefix, invalid byte 2 bytes before the cap, padding beyond.
        let mut bytes = vec![b'a'; MAX_RULE_SOURCE_BYTES as usize - 2];
        bytes.push(0xFF);
        bytes.extend(std::iter::repeat_n(b'b', 64));
        std::fs::write(&path, bytes).unwrap();
        assert!(read_rule_file(&path).is_err());
    }

    /// A cut landing mid 4-byte character (the old "at most 3 bytes" rationale
    /// was wrong — Unicode scalars span up to 4 bytes) is still a size cut.
    #[test]
    fn over_cap_file_cut_mid_4byte_char_is_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        // Two offset bytes so the cap cut lands 2 bytes into a 4-byte char.
        let chars = (MAX_RULE_SOURCE_BYTES as usize - 2) / 4 + 10;
        std::fs::write(&path, format!("ab{}", "😀".repeat(chars))).unwrap();
        let loaded = read_rule_file(&path).unwrap().unwrap();
        assert!(loaded.truncated);
        // The offset prefix survives; the mid-character tail is cut away.
        assert!(loaded.text.starts_with("ab"));
        assert!(loaded.text[2..].chars().all(|c| c == '😀'));
    }

    /// The incomplete-tail classifier: only strict prefixes of one valid
    /// sequence count as a size cut; invalid leads, wrong continuations,
    /// surrogate ranges and complete sequences are corruption.
    #[test]
    fn incomplete_tail_classification() {
        // Strict prefixes of valid sequences → size cut.
        assert!(is_incomplete_tail(&[0xE4])); // 3-byte lead alone
        assert!(is_incomplete_tail(&[0xF0, 0x9F])); // 4-byte lead + 1 valid
        assert!(is_incomplete_tail(&[0xC2])); // 2-byte lead alone
        // Everything else → corruption.
        assert!(!is_incomplete_tail(&[]));
        assert!(!is_incomplete_tail(&[0xFF])); // never a lead byte
        assert!(!is_incomplete_tail(&[0xC0, 0x80])); // overlong lead
        assert!(!is_incomplete_tail(&[0xE0, 0x41])); // wrong continuation
        assert!(!is_incomplete_tail(&[0xED, 0xA0])); // surrogate range
        assert!(!is_incomplete_tail(&[0xF0, 0x9F, 0x98, 0x80])); // complete seq
    }

    /// Regression: a valid UTF-8 file over the cap whose cut
    /// lands mid multi-byte character is truncated at the char boundary and
    /// flagged — never failed.
    #[test]
    fn over_cap_file_cut_mid_char_is_truncated_not_failed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("AGENTS.md");
        // 3-byte chars; the cap (131072) is not a multiple of 3, so the cut
        // lands mid character.
        let chars = MAX_RULE_SOURCE_BYTES as usize / 3 + 100;
        std::fs::write(&path, "世".repeat(chars)).unwrap();
        let loaded = read_rule_file(&path).unwrap().unwrap();
        assert!(loaded.truncated);
        assert!(loaded.text.len() as u64 <= MAX_RULE_SOURCE_BYTES);
        assert!(loaded.text.chars().all(|c| c == '世'));
    }

    /// Regression: a symlinked rule file is rejected, not
    /// read through — a cloned repo must not be able to point "project rules"
    /// at an arbitrary readable file outside the workspace and have its
    /// contents auto-sent to the provider.
    #[cfg(unix)]
    #[test]
    fn symlinked_rule_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        std::fs::write(&secret, "do not leak").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join("AGENTS.md")).unwrap();
        let err = read_rule_file(&dir.path().join("AGENTS.md")).unwrap_err();
        assert!(err.contains("symlink"), "unexpected error: {err}");
        // And the failure surfaces in the report instead of being skipped.
        let report = build_report(
            &RulesEnabled {
                global: false,
                project: true,
                provider: false,
            },
            None,
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            None,
        );
        let project = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Project)
            .unwrap();
        assert!(project.error.is_some());
        assert!(!report.text.contains("do not leak"));
    }

    /// Regression: source read failures travel on the report
    /// (global file error, stale workspace root), so the UI can show them —
    /// a log::warn alone is invisible in release builds.
    #[test]
    fn scope_read_errors_surface_in_report() {
        let enabled = RulesEnabled::default();
        let report = build_report(
            &enabled,
            None,
            Some("not valid UTF-8 (binary or corrupt)"),
            "/x/global.md",
            None,
            Some("cannot resolve path /gone"),
            None,
        );
        let global = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Global)
            .unwrap();
        assert_eq!(
            global.error.as_deref(),
            Some("not valid UTF-8 (binary or corrupt)")
        );
        let project = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Project)
            .unwrap();
        assert_eq!(project.error.as_deref(), Some("cannot resolve path /gone"));
        // Errors on a disabled scope are noise, not signal: with every scope
        // off, nothing may report an error even if the inputs carry one.
        let off = RulesEnabled {
            global: false,
            project: false,
            provider: false,
        };
        let report = build_report(
            &off,
            None,
            Some("boom"),
            "/x/global.md",
            None,
            Some("boom"),
            None,
        );
        for scope_report in &report.scopes {
            assert!(
                scope_report.error.is_none(),
                "{:?} reported an error while disabled",
                scope_report.scope
            );
        }
    }

    /// Regression: the project report carries the source
    /// path for any readable candidate file, even one contributing no text —
    /// the contract is "source file path", consistent with the global scope.
    #[test]
    fn whitespace_project_file_still_reports_its_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "  \n ").unwrap();
        let report = build_report(
            &RulesEnabled {
                global: false,
                project: true,
                provider: false,
            },
            None,
            None,
            "/x/global.md",
            Some(dir.path()),
            None,
            None,
        );
        let project = report
            .scopes
            .iter()
            .find(|s| s.scope == RuleScope::Project)
            .unwrap();
        assert_eq!(
            project.path.as_deref(),
            Some(dir.path().join("AGENTS.md").to_string_lossy().as_ref())
        );
        assert_eq!(project.chars, 0);
    }

    #[test]
    fn legacy_global_rules_migrate_once_only() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("rules").join("global.md");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "old rules").unwrap();
        let target = dir.path().join("home").join(".agents").join("AGENTS.md");

        assert!(migrate_legacy_file(&legacy, &target));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old rules");
        // The old file stays where it was.
        assert!(legacy.is_file());

        // The user wants no global rules and deletes the new file: the old
        // ones must not come back.
        std::fs::remove_file(&target).unwrap();
        assert!(!migrate_legacy_file(&legacy, &target));
        assert!(!target.exists());
    }

    /// A setup migrated by an earlier build has both files and no marker:
    /// the first look settles it, a later delete of the new file sticks.
    #[test]
    fn already_migrated_setup_is_settled_without_copying() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("rules").join("global.md");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "old rules").unwrap();
        let target = dir.path().join("AGENTS.md");
        std::fs::write(&target, "current rules").unwrap();

        assert!(!migrate_legacy_file(&legacy, &target));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "current rules");
        std::fs::remove_file(&target).unwrap();
        assert!(!migrate_legacy_file(&legacy, &target));
        assert!(!target.exists());
    }

    #[test]
    fn empty_legacy_rules_file_is_not_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("global.md");
        std::fs::write(&legacy, "").unwrap();
        let target = dir.path().join("AGENTS.md");
        assert!(!migrate_legacy_file(&legacy, &target));
        assert!(!target.exists());
    }
}
