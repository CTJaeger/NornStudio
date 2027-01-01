//! Whether a newer release exists, and the step after it: install one.
//!
//! The notice (`update_check`) is one request to the project's public
//! release feed, on the user's click or — while the setting is on — once a
//! day at start. Nothing is downloaded and nothing installs itself: the
//! answer is a version and the address of its release page.
//!
//! The install side (`update_mode`/`update_install`/`update_cancel`, issue
//! #117) drives `tauri-plugin-updater` from Rust only — the page calls
//! these commands, never the plugin's own JS API. A package is installed
//! in place only where that works (AppImage, NSIS, MSI); everywhere else
//! the mode says notice-only and the release page stays the path. Every
//! download is verified against the built-in public key, bounded in size,
//! restricted to this project's release addresses, and cancellable.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, utils::config::BundleType};
use tauri_plugin_updater::{Error, UpdaterExt};
use tokio::sync::Notify;

const LATEST: &str = "https://api.github.com/repos/Test0rMaik/NornStudio/releases/latest";
const RELEASES: &str = "https://github.com/Test0rMaik/NornStudio/releases/tag/";
const USER_AGENT: &str = concat!("NornStudio/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(10);
/// A release document is a few kilobytes.
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Debug, PartialEq)]
pub struct UpdateInfo {
    current: String,
    latest: String,
    newer: bool,
    /// The release page, built here from the version — never an address
    /// taken from the answer.
    url: String,
}

/// `1.2.3`, with or without a leading `v`. Anything else (a pre-release, a
/// tag of another shape) is no version to offer.
fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let plain = version.strip_prefix('v').unwrap_or(version);
    let mut parts = plain.split('.');
    let mut next = || {
        let part = parts.next()?;
        (!part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let parsed = (next()?, next()?, next()?);
    parts.next().is_none().then_some(parsed)
}

fn compare(current: &str, tag: &str) -> Result<UpdateInfo, String> {
    let latest = parse(tag).ok_or("the release feed names no version")?;
    let mine = parse(current).ok_or("this build has no plain version")?;
    Ok(UpdateInfo {
        current: current.to_string(),
        latest: format!("{}.{}.{}", latest.0, latest.1, latest.2),
        newer: latest > mine,
        url: format!("{RELEASES}{tag}"),
    })
}

#[tauri::command]
pub async fn update_check() -> Result<UpdateInfo, String> {
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let response = client
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("the release feed did not answer: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the release feed answered with HTTP {}",
            response.status().as_u16()
        ));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err("the release feed answered with too much".to_string());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("the release feed did not answer: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("the release feed answered with too much".to_string());
    }
    let doc: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "the release feed answered with no JSON")?;
    let tag = doc
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or("the release feed names no version")?;
    compare(env!("CARGO_PKG_VERSION"), tag)
}

/// The signed package feed the updater plugin reads (issue #117).
const FEED: &str = "https://github.com/Test0rMaik/NornStudio/releases/latest/download/latest.json";
/// The root every package of this project lives under.
const DOWNLOADS: &str = "https://github.com/Test0rMaik/NornStudio/releases/";
/// The largest bundle is about 100 MB; a third of a gigabyte is a runaway.
const MAX_PACKAGE: u64 = 300 * 1024 * 1024;
/// Progress reaches the page at most every this many bytes.
const PROGRESS_STEP: u64 = 512 * 1024;
/// The named event the download progress goes out on.
pub const PROGRESS_EVENT: &str = "update://progress";

/// What this copy was installed from — the three kinds the updater can
/// replace in place. Anything else (deb, rpm, pacman, DMG, a source build)
/// is no package the plugin may touch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Package {
    AppImage,
    Nsis,
    Msi,
}

impl Package {
    fn current() -> Option<Self> {
        match tauri::utils::platform::bundle_type()? {
            BundleType::AppImage => Some(Self::AppImage),
            BundleType::Nsis => Some(Self::Nsis),
            BundleType::Msi => Some(Self::Msi),
            _ => None,
        }
    }

    /// Its entry in `latest.json`.
    fn target(self) -> &'static str {
        match self {
            Self::AppImage => "linux-x86_64-appimage",
            Self::Nsis => "windows-x86_64-nsis",
            Self::Msi => "windows-x86_64-msi",
        }
    }

    /// The end of the release file's name for `version` (the names come
    /// from the bundle output: `Norn.Studio_0.48.0_amd64.AppImage` and
    /// friends).
    fn file_name(self, version: &str) -> String {
        let end = match self {
            Self::AppImage => "amd64.AppImage",
            Self::Nsis => "x64-setup.exe",
            Self::Msi => "x64_en-US.msi",
        };
        format!("Norn.Studio_{version}_{end}")
    }
}

/// How this copy of the app can be updated.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Downloads and installs, then restarts.
    Installable,
    /// Only the notice; the release page stays the path.
    NoticeOnly,
}

/// The mapping, split out so the table can be tested without a running
/// app. An AppImage can only take its place when the running program came
/// out of the mount the environment names and a new file can sit there.
fn mode_for(package: Option<Package>, replaceable: bool) -> UpdateMode {
    match package {
        Some(Package::Nsis | Package::Msi) => UpdateMode::Installable,
        Some(Package::AppImage) if replaceable => UpdateMode::Installable,
        _ => UpdateMode::NoticeOnly,
    }
}

/// Whether the running program comes out of the AppImage that the
/// environment names. An extracted copy started from a terminal inside
/// another AppImage inherits that one's `APPIMAGE`, and the update would
/// replace the other program.
#[cfg(target_os = "linux")]
fn runs_from(appdir: &std::path::Path, exe: &std::path::Path) -> bool {
    let name = appdir.file_name().unwrap_or_default().to_string_lossy();
    (name.starts_with(".mount_") || name.starts_with("appimage_extracted_"))
        && exe.starts_with(appdir)
}

/// The running AppImage file, if a new file can take its place. Write
/// access can only be found out by trying (read-only mounts, ACLs).
#[cfg(target_os = "linux")]
fn replaceable_appimage(app: &AppHandle) -> Option<std::path::PathBuf> {
    let env = app.env();
    let appdir = std::fs::canonicalize(env.appdir?).ok()?;
    if !runs_from(&appdir, &std::env::current_exe().ok()?) {
        return None;
    }
    let file = std::fs::canonicalize(env.appimage?).ok()?;
    let probe = file
        .parent()?
        .join(format!(".norn-update-{}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .ok()?;
    let _ = std::fs::remove_file(&probe);
    Some(file)
}

#[cfg(not(target_os = "linux"))]
fn replaceable_appimage(_app: &AppHandle) -> Option<std::path::PathBuf> {
    None
}

/// How this copy of the app can be updated.
#[tauri::command]
pub fn update_mode(app: AppHandle) -> UpdateMode {
    mode_for(Package::current(), replaceable_appimage(&app).is_some())
}

/// The state of the install side: one install at a time, and the switch
/// that stops its download.
#[derive(Default)]
pub struct UpdaterState {
    busy: AtomicBool,
    cancel: Mutex<Option<Arc<Notify>>>,
}

/// Ends `busy`, also when a step fails.
struct Busy<'a>(&'a AtomicBool);

impl<'a> Busy<'a> {
    fn start(flag: &'a AtomicBool) -> Result<Self, String> {
        match flag.swap(true, Ordering::AcqRel) {
            true => Err("busy".into()),
            false => Ok(Self(flag)),
        }
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether this is the address of exactly this package of exactly this
/// version in this project's releases — nothing else is ever downloaded.
fn is_release_file(url: &str, version: &str, package: Package) -> bool {
    let Some((tag, file)) = url
        .strip_prefix(DOWNLOADS)
        .and_then(|rest| rest.strip_prefix("download/"))
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    tag == format!("v{version}") && file == package.file_name(version)
}

/// The file name in the signature's trusted comment. The signature covers
/// it, so it counts once the package has been verified: a file signed for
/// another name is never taken for this one.
fn signed_file(signature: &str) -> Option<String> {
    let text = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(signature)
            .ok()?,
    )
    .ok()?;
    let comment = text.lines().nth(2)?.strip_prefix("trusted comment: ")?;
    comment
        .split('\t')
        .find_map(|field| field.strip_prefix("file:"))
        .map(Into::into)
}

/// What the page shows a progress for.
#[derive(Clone, Serialize)]
pub struct UpdateProgress {
    received: u64,
    /// 0 when unknown.
    total: u64,
}

/// The short codes the page turns into plain words — never raw
/// reqwest/minisign text.
fn code(error: &Error) -> &'static str {
    match error {
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::MissingSignedVersion
        | Error::SignedVersionMismatch { .. } => "signature",
        Error::Reqwest(_) | Error::Network(_) => "network",
        // The feed answered, but not with the file about the newest version.
        Error::ReleaseNotFound => "no_info",
        Error::Io(e) => io_code(e),
        _ => "failed",
    }
}

fn io_code(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => "disk_full",
        _ => "write",
    }
}

fn failed(what: &str, error: Error) -> String {
    eprintln!("[update] {what}: {error}");
    code(&error).into()
}

/// Where to look for the feed. A debug build can be pointed at a local
/// server to test an update against; a release build never leaves the
/// project's own address.
fn feed() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("NORN_UPDATE_URL") {
        return url;
    }
    FEED.to_string()
}

/// Downloads and installs the newer release, then restarts into it.
/// Returns only on failure, as one of the short codes above.
#[tauri::command]
pub async fn update_install(app: AppHandle, state: State<'_, UpdaterState>) -> Result<(), String> {
    let package = match Package::current() {
        Some(package) => package,
        None => return Err("not_installable".into()),
    };
    let _busy = Busy::start(&state.busy)?;
    let cancel = Arc::new(Notify::new());
    *lock(&state.cancel) = Some(cancel.clone());
    let result = run_install(&app, package, cancel).await;
    *lock(&state.cancel) = None;
    result
}

/// Stops the running download.
#[tauri::command]
pub fn update_cancel(state: State<'_, UpdaterState>) {
    if let Some(cancel) = lock(&state.cancel).as_ref() {
        cancel.notify_one();
    }
}

async fn run_install(app: &AppHandle, package: Package, cancel: Arc<Notify>) -> Result<(), String> {
    let url: tauri::Url = feed().parse().map_err(|_| "failed".to_string())?;
    let mut builder = app
        .updater_builder()
        .target(package.target())
        .timeout(Duration::from_secs(30))
        // The default hides the window and gives up the single-instance
        // lock before the installer has been started; when Windows blocks
        // the installer, the app would go on unseen, next to a second copy
        // that writes the same settings and conversations.
        .on_before_exit(|| {})
        .configure_client(|client| {
            client
                .https_only(!cfg!(debug_assertions))
                .connect_timeout(Duration::from_secs(20))
                .read_timeout(Duration::from_secs(60))
        });
    if let Some(file) = replaceable_appimage(app) {
        builder = builder.executable_path(file);
    }
    let updater = builder
        .endpoints(vec![url])
        .map_err(|e| failed("setup", e))?
        .build()
        .map_err(|e| failed("setup", e))?;

    let update = updater
        .check()
        .await
        .map_err(|e| failed("check", e))?
        .ok_or("current")?;

    // The plugin verifies the signature itself when downloading; these two
    // guard what it cannot know: that the address is one of this project's
    // releases, and that the signature was made for this very file.
    if !cfg!(debug_assertions)
        && !is_release_file(update.download_url.as_str(), &update.version, package)
    {
        eprintln!("[update] refused the address {}", update.download_url);
        return Err("signature".into());
    }
    if signed_file(&update.signature).as_deref() != update.download_url.path().rsplit('/').next() {
        eprintln!("[update] signed for another file");
        return Err("signature".into());
    }

    let too_big = AtomicBool::new(false);
    let received = AtomicU64::new(0);
    let mut shown = 0;
    let emitter = app.clone();
    let stop = cancel.clone();
    let download = update.download(
        |chunk, total| {
            let sum = received.fetch_add(chunk as u64, Ordering::Relaxed) + chunk as u64;
            let total = total.unwrap_or(0);
            if sum > MAX_PACKAGE || total > MAX_PACKAGE {
                too_big.store(true, Ordering::Relaxed);
                // Stop the download itself, not just the accounting.
                stop.notify_one();
            }
            if sum - shown >= PROGRESS_STEP || sum == total {
                shown = sum;
                let _ = emitter.emit(
                    PROGRESS_EVENT,
                    UpdateProgress {
                        received: sum,
                        total,
                    },
                );
            }
        },
        || (),
    );
    let result = tokio::select! {
        biased;
        () = cancel.notified() => None,
        result = download => Some(result),
    };
    let bytes = match result {
        None if too_big.load(Ordering::Relaxed) => return Err("failed".into()),
        None => return Err("cancelled".into()),
        Some(result) => result.map_err(|e| failed("download", e))?,
    };

    // The app ends below; on Windows the installer starts it again, on
    // Linux the copy that comes up is started from the replaced file here.
    let handle = app.clone();
    tokio::task::spawn_blocking(move || {
        update.install(&bytes).map_err(|e| failed("install", e))?;
        #[cfg(target_os = "linux")]
        restart(&handle)?;
        Ok(())
    })
    .await
    .map_err(|_| "failed".to_string())?
}

/// Ends this copy and starts the replaced AppImage once the process is
/// gone: a second one started too early would only bring the old window to
/// the front. The plugin does not wait until the new file is on the disk.
#[cfg(target_os = "linux")]
fn restart(app: &AppHandle) -> Result<(), String> {
    let file = replaceable_appimage(app).ok_or("restart")?;
    // The plugin does not wait until the new file is on the disk.
    if let Err(e) = std::fs::File::open(&file).and_then(|f| f.sync_all()) {
        eprintln!("[update] sync: {e}");
    }
    // Waits until this copy has ended, then takes its place.
    const START: &str = r#"i=0; while kill -0 "$1" 2>/dev/null && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done; exec "$2""#;
    std::process::Command::new("sh")
        .args(["-c", START, "sh", &std::process::id().to_string()])
        .arg(&file)
        .current_dir(file.parent().unwrap_or(std::path::Path::new("/")))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| {
            eprintln!("[update] restart: {e}");
            "restart".to_string()
        })?;
    app.exit(0);
    // The store stays closed until the process is gone.
    std::thread::sleep(Duration::from_secs(10));
    Err("restart".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_versions_count() {
        assert_eq!(parse("0.41.1"), Some((0, 41, 1)));
        assert_eq!(parse("v1.2.3"), Some((1, 2, 3)));
        for odd in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "1.2.x",
            "1..3",
            "v",
            "1.2.3/../../x",
            "1.2.99999999999999999999",
        ] {
            assert_eq!(parse(odd), None, "{odd}");
        }
    }

    #[test]
    fn a_higher_version_is_newer_and_gets_its_release_page() {
        let info = compare("0.41.1", "v0.42.0").unwrap();
        assert!(info.newer);
        assert_eq!(info.latest, "0.42.0");
        assert_eq!(
            info.url,
            "https://github.com/Test0rMaik/NornStudio/releases/tag/v0.42.0"
        );
        // By number, not by text.
        assert!(compare("0.9.0", "0.10.0").unwrap().newer);
        assert!(!compare("0.41.1", "v0.41.1").unwrap().newer);
        assert!(!compare("0.41.1", "0.40.9").unwrap().newer);
    }

    #[test]
    fn a_tag_that_is_no_version_is_refused() {
        assert!(compare("0.41.1", "nightly").is_err());
        assert!(compare("0.41.1", "1.0.0-rc1").is_err());
    }

    /// The install side (issue #117): only the three package kinds the
    /// plugin can replace in place install; an AppImage only when the
    /// running program came out of a mount a new file can sit in.
    #[test]
    fn the_mode_table() {
        use Package::*;
        assert_eq!(mode_for(Some(AppImage), true), UpdateMode::Installable);
        assert_eq!(mode_for(Some(Nsis), false), UpdateMode::Installable);
        assert_eq!(mode_for(Some(Msi), false), UpdateMode::Installable);
        // Not replaceable (extracted copy, read-only mount): notice only.
        assert_eq!(mode_for(Some(AppImage), false), UpdateMode::NoticeOnly);
        // deb, rpm, pacman, DMG and a source build: notice only (D6).
        assert_eq!(mode_for(None, false), UpdateMode::NoticeOnly);
        assert_eq!(mode_for(None, true), UpdateMode::NoticeOnly);
    }

    /// Only this project's own release file of this exact version is ever
    /// downloaded — nothing else, whatever the feed answered.
    #[test]
    fn only_our_own_release_files_are_downloaded() {
        use Package::*;
        let base = DOWNLOADS;
        let good = |v: &str, p: Package| format!("{base}download/v{v}/{}", p.file_name(v));
        assert!(is_release_file(
            &good("0.48.0", AppImage),
            "0.48.0",
            AppImage
        ));
        assert!(is_release_file(&good("0.48.0", Nsis), "0.48.0", Nsis));
        assert!(is_release_file(&good("0.48.0", Msi), "0.48.0", Msi));
        // Another version, another package kind, another project, plain
        // http, a query, a path out of the release folder: all refused.
        assert!(!is_release_file(
            &good("0.47.0", AppImage),
            "0.48.0",
            AppImage
        ));
        assert!(!is_release_file(&good("0.48.0", AppImage), "0.48.0", Msi));
        assert!(!is_release_file(
            "https://github.com/Other/repo/releases/download/v0.48.0/Norn.Studio_0.48.0_amd64.AppImage",
            "0.48.0",
            AppImage
        ));
        assert!(!is_release_file(
            &format!("http:{}", &good("0.48.0", AppImage)[7..]),
            "0.48.0",
            AppImage
        ));
        assert!(!is_release_file(
            &format!("{}?x=1", good("0.48.0", AppImage)),
            "0.48.0",
            AppImage
        ));
        assert!(!is_release_file(
            &format!("{base}download/v0.48.0/../../etc/passwd"),
            "0.48.0",
            AppImage
        ));
        // The deb name is a file of this release — but not one the updater
        // may install (the mode gate refuses deb before this point).
        assert!(!is_release_file(
            &format!("{base}download/v0.48.0/Norn.Studio_0.48.0_amd64.deb"),
            "0.48.0",
            AppImage
        ));
    }

    /// The file name in the signature's trusted comment; the shape a
    /// minisign signature file has (comment, key line, trusted comment).
    #[test]
    fn the_trusted_comment_names_the_file() {
        use base64::Engine;
        let sig = |comment: &str| {
            let text = format!("untrusted comment: x\nAAdnQmh1aWxk\ntrusted comment: {comment}\n");
            base64::engine::general_purpose::STANDARD.encode(text)
        };
        assert_eq!(
            signed_file(&sig("file:Norn.Studio_0.48.0_amd64.AppImage")).as_deref(),
            Some("Norn.Studio_0.48.0_amd64.AppImage")
        );
        // A signature without the trusted comment names no file.
        assert_eq!(signed_file(&sig("nothing here")), None);
        assert_eq!(signed_file("not even base64 !!!"), None);
    }

    /// Every failure the page can show arrives as one short code.
    #[test]
    fn error_codes_are_short_and_stable() {
        assert_eq!(
            code(&Error::Io(std::io::Error::from(
                std::io::ErrorKind::StorageFull
            ))),
            "disk_full"
        );
        assert_eq!(code(&Error::Io(std::io::Error::other("x"))), "write");
        assert_eq!(code(&Error::ReleaseNotFound), "no_info");
        assert_eq!(code(&Error::Network("x".into())), "network");
        assert_eq!(code(&Error::EmptyEndpoints), "failed");
    }

    /// One install at a time: the second start is refused, and the flag
    /// comes back when the first ends — also through an early return.
    #[test]
    fn busy_stops_the_second_install() {
        let flag = AtomicBool::new(false);
        let first = Busy::start(&flag).unwrap();
        let second = Busy::start(&flag);
        assert!(matches!(second, Err(ref msg) if msg == "busy"));
        drop(first);
        assert!(Busy::start(&flag).is_ok());
    }
}
