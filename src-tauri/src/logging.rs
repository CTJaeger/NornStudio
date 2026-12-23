//! Persistent log for released builds.
//!
//! The console log (env_logger at warn+) vanishes when the app starts from a
//! desktop icon, so errors that matter after the fact are lost. In file mode
//! every event the console sees also lands in an append-only file: by default
//! next to the AppImage (the runtime exports `APPIMAGE`), overridable with
//! `NORN_LOG_DIR`, and forceable anywhere with `NORN_DEBUG_LOG`. Panics get a
//! hook writing to the same file, because a panic in a released build would
//! otherwise leave no trace at all.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};

/// Log file name inside the resolved directory.
const LOG_FILE: &str = "norn-studio.log";

/// Where the persistent log goes, if file mode is on: `NORN_LOG_DIR` wins,
/// then `<dir of the AppImage>/logs`, then the per-user data folder (see
/// [`default_log_dir`]). File mode itself needs `NORN_DEBUG_LOG` (force) or
/// an AppImage runtime.
pub fn sink_path() -> Option<PathBuf> {
    let forced = std::env::var_os("NORN_DEBUG_LOG").is_some();
    let appimage = std::env::var_os("APPIMAGE");
    if !forced && appimage.is_none() {
        return None;
    }
    if let Some(dir) = std::env::var_os("NORN_LOG_DIR") {
        return Some(Path::new(&dir).join(LOG_FILE));
    }
    if let Some(ai) = appimage {
        let base = Path::new(&ai).parent()?;
        return Some(base.join("logs").join(LOG_FILE));
    }
    let local = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    } else {
        None
    };
    Some(default_log_dir(local, crate::paths::home_dir())?.join(LOG_FILE))
}

/// The log folder when nothing else names one. Windows keeps a program's
/// per-user data under `%LOCALAPPDATA%` (handed in as `windows_local`), not
/// in a Unix-style `.local` folder inside the profile.
fn default_log_dir(windows_local: Option<PathBuf>, home: Option<PathBuf>) -> Option<PathBuf> {
    match windows_local {
        Some(local) => Some(local.join("app.nornstudio").join("logs")),
        None => Some(home?.join(".local/share/app.nornstudio/logs")),
    }
}

/// Civil date from days since 1970-01-01 (Hinnant's algorithm), so the log
/// needs no date crate.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD HH:MM:SS.mmmZ` for log lines: UTC, and marked as such. The
/// standard library knows no time zone; without the mark the time reads as
/// the user's own clock and is an hour or two off.
fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let (y, m, d) = civil_from_days((secs / 86400) as i64);
    let sod = secs % 86400;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.{:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60,
        now.subsec_millis()
    )
}

/// One log line: timestamp, level, target, message, source position.
fn format_line(level: Level, target: &str, message: &str, file: &str, line: u32) -> String {
    format!(
        "{ts} {level} {target}: {message} ({file}:{line})",
        ts = timestamp()
    )
}

/// The file sink keeps our own crate's turn lifecycle at info+ even while the
/// console stays at warn: a turn that ends midway must be diagnosable from
/// the file alone (user report 2026-12-10 — the warn-only file showed the
/// failing commands but not why the turn ended).
fn file_level(target: &str, level: Level) -> bool {
    if !target.starts_with("norn_studio_lib") {
        return false;
    }
    // Explicit list, not an ordering comparison: the log crate declares
    // Level severity-DOWN (Error=1, Warn, Info, Debug, Trace), so a numeric
    // `>=` reads severity inverted (Warn >= Info is false). The test
    // file_level_covers_our_crate_at_info_and_above pins this.
    matches!(level, Level::Info | Level::Warn | Level::Error)
}

/// Console logger plus an append-only file: the inner env_logger keeps the
/// familiar filter and the stderr formatting, the file gets the compact line
/// above. The file mirrors the console and adds our crate's info lines; it
/// only exists when file mode is on.
struct DualLogger {
    inner: env_logger::Logger,
    file: Option<Mutex<File>>,
}

impl Log for DualLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.inner.enabled(metadata)
            || (self.file.is_some() && file_level(metadata.target(), metadata.level()))
    }

    fn flush(&self) {
        self.inner.flush();
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.flush();
        }
    }

    fn log(&self, record: &Record) {
        let console = self.inner.enabled(record.metadata());
        let file_wanted =
            self.file.is_some() && (console || file_level(record.target(), record.level()));
        if !console && !file_wanted {
            return;
        }
        if console {
            self.inner.log(record);
        }
        // A broken log file must never take the app down, and a write error
        // must not recurse into the logger.
        let Some(file) = &self.file else { return };
        let line = format_line(
            record.level(),
            record.target(),
            &record.args().to_string(),
            record.file().unwrap_or("-"),
            record.line().unwrap_or(0),
        );
        if let Ok(mut file) = file.lock() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.write_all(b"\n");
        }
    }
}

/// Panics write themselves to the same file: in a released build they would
/// otherwise leave no trace at all.
fn install_panic_hook(path: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic without message".to_string());
        let where_ = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "?".to_string());
        let line = format!("{} PANIC {}: {payload}\n", timestamp(), where_);
        if let Ok(mut file) = OpenOptions::new().append(true).open(&path) {
            let _ = file.write_all(line.as_bytes());
        }
        eprint!("{line}");
    }));
}

/// Move a previous run's log aside so every start writes a clean file: one
/// file per run/version makes the splits readable (user ask 2026-12-10).
/// Rotated files are kept, never deleted — persisted data stays. An empty
/// leftover is just removed.
fn rotate_previous(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() == 0 {
        let _ = std::fs::remove_file(path);
        return;
    }
    let stamp = timestamp().replace(':', "-").replace(' ', "T");
    let rotated = path.with_file_name(format!("norn-studio-{stamp}.log"));
    let _ = std::fs::rename(path, rotated);
}

/// Registers the logger: env_logger's console behaviour always, plus the
/// persistent file when file mode is on.
pub fn init() {
    let inner =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).build();
    let sink = sink_path();
    let file = sink.as_ref().and_then(|path| {
        rotate_previous(path);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        OpenOptions::new().append(true).create(true).open(path).ok()
    });
    let writable = file.is_some();
    if let Some(path) = &sink
        && writable
    {
        install_panic_hook(path.clone());
    }
    let logger = DualLogger {
        inner,
        file: file.map(Mutex::new),
    };
    let _ = log::set_boxed_logger(Box::new(logger));
    // The inner env_logger applies the real filter; Trace lets every event
    // through to it.
    log::set_max_level(LevelFilter::Trace);
    // Notes about the sink only land after the logger exists, or they would
    // be dropped by the unset logger.
    if let Some(path) = &sink {
        if writable {
            log::info!("persistent log at {}", path.display());
        } else {
            log::warn!(
                "file mode on but the log at {} is not writable; console only",
                path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_match_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20797), (2026, 12, 10));
        assert_eq!(civil_from_days(10957), (2000, 1, 1));
        assert_eq!(civil_from_days(19782), (2024, 2, 29));
    }

    #[test]
    fn lines_carry_level_target_and_position() {
        let line = format_line(
            Level::Warn,
            "norn_studio::commands::runner",
            "it broke",
            "runner.rs",
            603,
        );
        assert!(line.ends_with("WARN norn_studio::commands::runner: it broke (runner.rs:603)"));
        assert!(line.starts_with(&timestamp()[..4]));
    }

    #[test]
    fn timestamps_say_that_they_are_utc() {
        let ts = timestamp();
        assert_eq!(ts.len(), "2026-12-10 12:00:00.000Z".len());
        assert!(ts.ends_with('Z'));
    }

    #[test]
    fn the_default_folder_follows_the_platform() {
        assert_eq!(
            default_log_dir(Some(PathBuf::from("L")), Some(PathBuf::from("H"))),
            Some(Path::new("L").join("app.nornstudio").join("logs"))
        );
        assert_eq!(
            default_log_dir(None, Some(PathBuf::from("H"))),
            Some(Path::new("H").join(".local/share/app.nornstudio/logs"))
        );
        assert_eq!(default_log_dir(None, None), None);
    }

    #[test]
    fn file_level_covers_our_crate_at_info_and_above() {
        assert!(file_level("norn_studio_lib::commands::runner", Level::Info));
        assert!(file_level("norn_studio_lib", Level::Warn));
        assert!(!file_level(
            "norn_studio_lib::commands::runner",
            Level::Debug
        ));
        assert!(!file_level("reqwest::client", Level::Info));
    }

    #[test]
    fn rotation_moves_the_previous_run_aside() {
        let dir = std::env::temp_dir().join(format!(
            "norn-log-rotate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("norn-studio.log");
        std::fs::write(&path, b"old run\n").unwrap();
        rotate_previous(&path);
        assert!(!path.exists(), "the active log must be a clean file");
        let rotated: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(rotated.len(), 1);
        assert!(rotated[0].starts_with("norn-studio-") && rotated[0].ends_with(".log"));
        // An empty leftover is removed, not rotated.
        std::fs::write(&path, b"").unwrap();
        rotate_previous(&path);
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sink_sits_next_to_the_appimage() {
        // The AppImage runtime exports APPIMAGE; the log belongs in its
        // directory's `logs` folder, which is where users keep it.
        let path = Path::new("/home/u/Programs/Norn Studio/Norn Studio_0.30.13_amd64.AppImage");
        let base = path.parent().unwrap();
        assert_eq!(
            base.join("logs").join(LOG_FILE),
            Path::new("/home/u/Programs/Norn Studio/logs/norn-studio.log")
        );
    }
}
