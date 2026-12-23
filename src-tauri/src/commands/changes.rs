//! What a write changes in a file: shown on the approval card before it
//! happens and in the turn's summary afterwards.

use std::path::Path;

use serde::Serialize;

/// Longest diff text handed to the UI.
const MAX_DIFF_BYTES: usize = 40 * 1024;

#[derive(Debug, Clone, Default, Serialize)]
pub struct FileDiff {
    /// Unified hunks, without the file header.
    pub text: String,
    pub added: usize,
    pub removed: usize,
    pub truncated: bool,
}

/// One write that happened.
#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
    /// As the model named it, relative to the workspace.
    pub path: String,
    pub full_path: String,
    pub added: usize,
    pub removed: usize,
    /// The kept version from before the write; None for a new file.
    pub backup: Option<u64>,
}

pub fn diff(old: &[u8], new: &[u8]) -> Result<FileDiff, String> {
    let fail = |e: git2::Error| format!("comparing the file failed: {e}");
    // Compared as text: the planned content is UTF-8 without a mark, the
    // file on disk may be Windows-1252, UTF-16 or carry a byte order mark —
    // side by side as bytes, every line with an umlaut would read as changed.
    let text = |bytes: &[u8]| match crate::commands::file_tools::decode_text(bytes) {
        Some((text, _)) => text.into_bytes(),
        None => bytes.to_vec(),
    };
    // Line ends are not shown: a file that only changes them reads as equal.
    let (old, new) = (unix_lines(&text(old)), unix_lines(&text(new)));
    let mut patch = git2::Patch::from_buffers(&old, None, &new, None, None).map_err(fail)?;
    let (_, added, removed) = patch.line_stats().map_err(fail)?;
    let buf = patch.to_buf().map_err(fail)?;
    let full = String::from_utf8_lossy(&buf);
    let hunks = match full.find("@@") {
        Some(at) => &full[at..],
        None => "",
    };
    let truncated = hunks.len() > MAX_DIFF_BYTES;
    let text = if truncated {
        let end = hunks.floor_char_boundary(MAX_DIFF_BYTES);
        let end = hunks[..end].rfind('\n').map_or(end, |p| p + 1);
        &hunks[..end]
    } else {
        hunks
    };
    Ok(FileDiff {
        text: text.to_string(),
        added,
        removed,
        truncated,
    })
}

fn unix_lines(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            out.push(b);
        }
    }
    out
}

/// How a file differs now from the version kept before a write, or from
/// nothing when the write created it.
#[tauri::command]
pub async fn file_change_diff(
    app: tauri::AppHandle,
    path: String,
    backup: Option<u64>,
) -> Result<FileDiff, String> {
    let base = crate::commands::file_backups::base_dir(&app)?;
    tokio::task::spawn_blocking(move || {
        let file = crate::commands::fs::validate_path(&path)?;
        let old = match backup {
            Some(at) => crate::commands::file_backups::stored(&base, &file, at)?,
            None => Vec::new(),
        };
        let new = std::fs::read(&file).map_err(|e| format!("cannot read {path}: {e}"))?;
        diff(&old, &new)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The workspace-relative spelling of a path, with `/` in between.
pub fn shown_path(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    rel.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_counts_and_shows_the_lines() {
        let d = diff(b"one\r\ntwo\r\nthree\r\n", b"one\n2\nthree\nfour\n").unwrap();
        assert_eq!((d.added, d.removed), (2, 1));
        assert!(d.text.starts_with("@@"), "{}", d.text);
        assert!(d.text.contains("-two\n+2\n"), "{}", d.text);
        assert!(!d.truncated);
        let same = diff(b"a\r\n", b"a\n").unwrap();
        assert_eq!((same.added, same.removed), (0, 0));
        assert_eq!(same.text, "");
    }

    #[test]
    fn a_file_in_another_character_set_is_compared_as_text() {
        // Windows-1252 on disk, the planned content as UTF-8.
        let d = diff(b"f\xfcr\r\neins\r\n", "für\nzwei\n".as_bytes()).unwrap();
        assert_eq!((d.added, d.removed), (1, 1));
        assert!(d.text.contains("-eins\n+zwei\n"), "{}", d.text);
        // A byte order mark is no change of the first line.
        let same = diff(b"\xef\xbb\xbfa\n", b"a\n").unwrap();
        assert_eq!((same.added, same.removed), (0, 0));
    }

    #[test]
    fn a_long_diff_is_cut_at_a_line() {
        let new: String = (0..20_000).map(|i| format!("zeile ä {i}\n")).collect();
        let d = diff(b"", new.as_bytes()).unwrap();
        assert_eq!(d.added, 20_000);
        assert!(d.truncated && d.text.len() <= MAX_DIFF_BYTES && d.text.ends_with('\n'));
    }
}
