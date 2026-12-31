//! Secret storage: OS keyring first, encrypted age-vault as fallback.
//!
//! Design:
//! - Primary store is the OS keyring (macOS Keychain, Windows Credential
//!   Manager, Linux Secret Service). It is an encrypted vault integrated with
//!   the OS; no master password of ours is involved.
//! - When no keyring backend exists (typical: headless Linux without a
//!   Secret Service daemon), secrets fall back to an `age`-encrypted JSON
//!   vault in the app config dir. The vault is decrypted only while unlocked
//!   with the user's master password (scrypt via age); the password itself is
//!   never stored, only held in memory per session.
//! - Plaintext secrets never touch disk or logs in either mode. There is no
//!   IPC command that returns a stored secret to the frontend: reads happen
//!   inside Rust ([`read_secret`]) and are consumed there directly.
//! - The `keyring` crate needs its `v1` feature (Cargo.toml) for the
//!   platform stores; without a store that initialises, [`Entry::new`]
//!   fails and [`keyring_backend_available`] still probes with a real
//!   round trip before trusting the store.
//! - Slow work (scrypt derivation, file IO) runs in `spawn_blocking` and the
//!   state mutex is never held across it.

use std::sync::{Mutex, MutexGuard, OnceLock};

use tauri::Manager;

use serde::Serialize;

/// Where a secret currently lives / would live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreMode {
    OsKeyring,
    VaultFile,
}

/// Public vault status for the settings UI.
#[derive(Debug, Clone, Serialize)]
pub struct KeyStatus {
    pub mode: StoreMode,
    /// True when the OS keyring backend answered at all.
    pub keyring_available: bool,
    /// Vault-specific: true while the master password is held in memory.
    pub vault_unlocked: bool,
    /// Vault-specific: true when a vault file already exists (password set).
    pub vault_exists: bool,
}

/// Error codes the frontend branches on (kept stable).
pub const ERR_VAULT_LOCKED: &str = "vault:locked";
pub const ERR_VAULT_NO_PASSWORD: &str = "vault:no-password";

struct VaultState {
    /// Master password for the session; None while locked.
    password: Option<String>,
    /// The decrypted vault while unlocked. Opening the file costs a scrypt
    /// derivation (0.5–1 s), and a secret is read before every turn and for
    /// every MCP server. Held no longer than the password that opens it.
    cache: Option<Vault>,
}

fn vault_state() -> &'static Mutex<VaultState> {
    static STATE: OnceLock<Mutex<VaultState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(VaultState {
            password: None,
            cache: None,
        })
    })
}

/// One vault change at a time: a change is read, modify, write, and two of
/// them at once would each write back a copy that lacks the other's entry.
fn vault_write_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Keeps a freshly read or written vault for later reads — unless the vault
/// was locked or reopened with another password in the meantime.
fn remember_vault(password: &str, vault: Vault) -> Result<(), String> {
    let mut state = lock_state()?;
    if state.password.as_deref() == Some(password) {
        state.cache = Some(vault);
    }
    Ok(())
}

/// One secret from the unlocked vault at `path`; `Ok(None)` without a vault
/// file. Decrypts the file only when nothing is held from an earlier read.
async fn vault_read(path: std::path::PathBuf, provider_id: &str) -> Result<Option<String>, String> {
    let password = {
        let state = lock_state()?;
        if let Some(vault) = &state.cache {
            return Ok(vault.get(provider_id).cloned());
        }
        if !path.exists() {
            return Ok(None);
        }
        state
            .password
            .clone()
            .ok_or_else(|| ERR_VAULT_LOCKED.to_string())?
    };
    let pw = password.clone();
    let vault = tokio::task::spawn_blocking(move || vault_load(&path, &pw))
        .await
        .map_err(|e| format!("vault read failed: {e}"))??;
    let found = vault.get(provider_id).cloned();
    remember_vault(&password, vault)?;
    Ok(found)
}

/// Applies `change` to the vault at `path` and writes it back.
async fn vault_change(
    path: std::path::PathBuf,
    password: String,
    change: impl FnOnce(&mut Vault) + Send + 'static,
) -> Result<(), String> {
    let _writing = vault_write_lock().lock().await;
    let pw = password.clone();
    let vault = tokio::task::spawn_blocking(move || {
        let mut vault = vault_load(&path, &pw)?;
        change(&mut vault);
        vault_save(&path, &pw, &vault)?;
        Ok::<Vault, String>(vault)
    })
    .await
    .map_err(|e| format!("vault write failed: {e}"))??;
    remember_vault(&password, vault)
}

/// Locks the vault state, mapping poisoning to an error instead of panicking
///` on command paths).
fn lock_state() -> Result<MutexGuard<'static, VaultState>, String> {
    vault_state()
        .lock()
        .map_err(|_| "vault state lock poisoned".to_string())
}

/// Path of the age-encrypted vault inside the app config dir.
fn vault_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("cannot resolve config dir: {e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create config dir: {e}"))?;
    Ok(dir.join("secrets.age"))
}

/// The vault payload: provider id -> secret.
type Vault = std::collections::HashMap<String, String>;

fn vault_load(path: &std::path::Path, password: &str) -> Result<Vault, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vault::new()),
        Err(e) => return Err(format!("cannot read vault: {e}")),
    };
    let identity = age::secrecy::SecretString::from(password.to_string());
    let plaintext = age::decrypt(&age::scrypt::Identity::new(identity), raw.as_bytes())
        .map_err(|_| format!("vault is corrupt or wrong master password ({ERR_VAULT_LOCKED})"))?;
    let text = String::from_utf8(plaintext).map_err(|e| format!("vault content invalid: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("vault content invalid: {e}"))
}

fn vault_save(path: &std::path::Path, password: &str, vault: &Vault) -> Result<(), String> {
    let plaintext = serde_json::to_string_pretty(vault).map_err(|e| e.to_string())?;
    let identity = age::secrecy::SecretString::from(password.to_string());
    let ciphertext =
        age::encrypt_and_armor(&age::scrypt::Recipient::new(identity), plaintext.as_bytes())
            .map_err(|e| format!("cannot encrypt vault: {e}"))?;

    // Atomic write: temp file in the same directory,
    // owner-only permissions set *before* the content lands, then rename.
    // A crash mid-write can no longer leave a corrupt vault behind.
    let dir = path
        .parent()
        .ok_or_else(|| "vault path has no parent directory".to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("cannot create vault temp: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot set vault permissions: {e}"))?;
    }
    use std::io::Write;
    file.write_all(ciphertext.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| format!("cannot write vault: {e}"))?;
    file.persist(path)
        .map_err(|e| format!("cannot replace vault file: {e}"))?;
    Ok(())
}

/// True when a *real* OS keyring backend answers (Keychain / Credential
/// Manager / Secret Service). A store-and-return round trip, not just
/// `Entry::new`: a backend that accepts writes without persisting them once
/// made the app believe secrets were safe (user report 2026-12-06), and
/// keyring 4 reports a store that failed to initialise only as
/// `NoDefaultStore` at entry creation. Only trust a backend that stores and
/// returns a value.
fn keyring_backend_available() -> bool {
    static PROBED: Mutex<bool> = Mutex::new(false);
    probe_once(&PROBED, probe_keyring)
}

/// Runs `probe` under the lock until it succeeds once; after that the answer
/// stands for the rest of the run. The probe writes, reads and deletes ONE
/// fixed entry, so two probes at a time would delete each other's entry and
/// report a working keyring as missing. A failed probe is not kept: a
/// keyring service may still come up.
fn probe_once(probed: &Mutex<bool>, probe: impl FnOnce() -> bool) -> bool {
    // A poisoned lock only means an earlier probe panicked; probe again.
    let mut available = probed.lock().unwrap_or_else(|e| e.into_inner());
    if !*available {
        *available = probe();
    }
    *available
}

fn probe_keyring() -> bool {
    let Ok(entry) = keyring::Entry::new("ai-studio:probe", "probe") else {
        return false;
    };
    if entry.set_password("probe").is_err() {
        return false;
    }
    let ok = entry.get_password().is_ok_and(|v| v == "probe");
    let _ = entry.delete_credential();
    ok
}

/// Reads from the OS keyring; Ok(None) when the backend is absent or empty.
fn keyring_get(provider_id: &str) -> Result<Option<String>, String> {
    if !keyring_backend_available() {
        return Ok(None);
    }
    let service = format!("ai-studio:{provider_id}");
    let entry = keyring::Entry::new(&service, "api-key")
        .map_err(|e| format!("keyring init failed: {e}"))?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("keyring read failed: {e}")),
    }
}

fn keyring_set(provider_id: &str, secret: &str) -> Result<(), String> {
    let service = format!("ai-studio:{provider_id}");
    let entry = keyring::Entry::new(&service, "api-key")
        .map_err(|e| format!("keyring init failed: {e}"))?;
    entry.set_password(secret).map_err(|e| match e {
        // The system store caps an entry (Windows: 2560 bytes); say so
        // instead of a bare write failure.
        keyring::Error::TooLong(_, limit) => format!(
            "the secret is too long for the system credential store (limit {limit}); shorten it or split it"
        ),
        e => format!("keyring write failed: {e}"),
    })
}

/// Reports which store is active and the vault lock state.
#[tauri::command]
pub fn key_status(app: tauri::AppHandle) -> Result<KeyStatus, String> {
    let keyring_available = keyring_backend_available();
    let path = vault_path(&app)?;
    let vault_unlocked = lock_state()?.password.is_some();
    Ok(KeyStatus {
        mode: if keyring_available {
            StoreMode::OsKeyring
        } else {
            StoreMode::VaultFile
        },
        keyring_available,
        vault_unlocked,
        vault_exists: path.exists(),
    })
}

/// Unlocks (or creates) the vault with the master password. Validation runs
/// off the async runtime: scrypt derivation takes ~0.5–1 s.
#[tauri::command]
pub async fn vault_unlock(app: tauri::AppHandle, password: String) -> Result<(), String> {
    let path = vault_path(&app)?;
    // Validates the password against an existing vault; for a new vault any
    // password defines it (the UI asks twice on first creation).
    let opened = if path.exists() {
        let pw = password.clone();
        let check = tokio::task::spawn_blocking(move || vault_load(&path, &pw))
            .await
            .map_err(|e| format!("vault check failed: {e}"))?;
        Some(check?)
    } else {
        None
    };
    let mut state = lock_state()?;
    state.password = Some(password);
    state.cache = opened;
    Ok(())
}

/// Drops the in-memory master password; the vault file stays encrypted.
#[tauri::command]
pub fn vault_lock() -> Result<(), String> {
    let mut state = lock_state()?;
    state.password = None;
    state.cache = None;
    Ok(())
}

/// Stores a secret: OS keyring when the backend exists, else the unlocked
/// vault. The state lock is released before any crypto/file work.
#[tauri::command]
pub async fn key_save(
    app: tauri::AppHandle,
    provider_id: String,
    secret: String,
) -> Result<(), String> {
    if keyring_backend_available() {
        return keyring_set(&provider_id, &secret);
    }
    let path = vault_path(&app)?;
    // Distinguish "vault exists but is locked" from "no master password yet",
    // so the UI can offer vault creation instead of only an unlock prompt.
    let password = {
        let state = lock_state()?;
        match state.password.clone() {
            Some(password) => password,
            None if path.exists() => return Err(ERR_VAULT_LOCKED.to_string()),
            None => return Err(ERR_VAULT_NO_PASSWORD.to_string()),
        }
    };
    vault_change(path, password, move |vault| {
        vault.insert(provider_id, secret);
    })
    .await
}

/// Reads a secret from keyring or vault (vault must be unlocked).
///
/// Internal entry point shared by the chat commands, so secrets are always
/// fetched inside Rust — there is deliberately **no** IPC command that
/// returns a secret to the frontend.
pub async fn read_secret(
    app: &tauri::AppHandle,
    provider_id: &str,
) -> Result<Option<String>, String> {
    if keyring_backend_available() {
        return keyring_get(provider_id);
    }
    vault_read(vault_path(app)?, provider_id).await
}

/// Whether a secret is stored for a provider — presence only, never the value
/// (the UI shows a "connected" badge; the secret stays inside Rust).
#[tauri::command]
pub async fn key_present(app: tauri::AppHandle, provider_id: String) -> Result<bool, String> {
    Ok(read_secret(&app, &provider_id).await?.is_some())
}

/// Removes a secret from whichever store holds it.
#[tauri::command]
pub async fn key_delete(app: tauri::AppHandle, provider_id: String) -> Result<(), String> {
    let service = format!("ai-studio:{provider_id}");
    if let Ok(entry) = keyring::Entry::new(&service, "api-key") {
        let _ = entry.delete_credential();
    }
    let path = vault_path(&app)?;
    if !path.exists() {
        return Ok(());
    }
    let password = lock_state()?.password.clone();
    let Some(password) = password else {
        // With a working keyring the secret lived there and is gone now; a
        // vault file left over from earlier is never read in that mode, so
        // its lock is no reason to fail the removal.
        return if keyring_backend_available() {
            Ok(())
        } else {
            Err(ERR_VAULT_LOCKED.to_string())
        };
    };
    vault_change(path, password, move |vault| {
        vault.remove(&provider_id);
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_roundtrip_encrypts_and_unlocks_with_master_password() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.age");

        let mut vault = Vault::new();
        vault.insert("gx10".to_string(), "sk-secret".to_string());
        vault_save(&path, "correct horse battery staple", &vault).expect("save");

        // Ciphertext on disk, never plaintext.
        let raw = std::fs::read_to_string(&path).expect("read vault file");
        assert!(raw.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
        assert!(!raw.contains("sk-secret"));

        let loaded = vault_load(&path, "correct horse battery staple").expect("load");
        assert_eq!(loaded.get("gx10").map(String::as_str), Some("sk-secret"));

        // Wrong master password must fail with the stable error code.
        let err = vault_load(&path, "wrong password").expect_err("wrong password");
        assert!(err.contains(ERR_VAULT_LOCKED));
    }

    /// A probe that succeeded is not repeated; one that failed is.
    #[test]
    fn keyring_probe_runs_until_it_succeeds_once() {
        let probed = Mutex::new(false);
        let runs = std::cell::Cell::new(0);
        let probe = |answer: bool| {
            probe_once(&probed, || {
                runs.set(runs.get() + 1);
                answer
            })
        };
        assert!(!probe(false));
        assert!(probe(true));
        assert!(probe(false), "the earlier success stands");
        assert_eq!(runs.get(), 2);
    }

    /// An unlocked vault is decrypted once: later reads are answered from
    /// memory, see what was changed since, and stop when the vault locks.
    #[tokio::test]
    async fn unlocked_vault_is_read_from_memory_until_locked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.age");
        {
            let mut state = lock_state().expect("state");
            state.password = Some("pw".to_string());
            state.cache = None;
        }
        vault_change(path.clone(), "pw".to_string(), |vault| {
            vault.insert("alpha".to_string(), "one".to_string());
        })
        .await
        .expect("change");
        assert!(path.exists());
        // The file is gone, the answer still comes: nothing was decrypted.
        std::fs::remove_file(&path).expect("remove");
        let read = vault_read(path.clone(), "alpha").await.expect("read");
        assert_eq!(read.as_deref(), Some("one"));
        assert_eq!(vault_read(path.clone(), "beta").await.expect("read"), None);

        vault_lock().expect("lock");
        assert_eq!(vault_read(path.clone(), "alpha").await.expect("read"), None);
        // A kept copy must not outlive a lock that happened meanwhile.
        remember_vault("pw", Vault::new()).expect("remember");
        assert!(lock_state().expect("state").cache.is_none());
    }

    #[test]
    fn vault_save_replaces_existing_file_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("secrets.age");
        let mut vault = Vault::new();
        vault.insert("a".to_string(), "1".to_string());
        vault_save(&path, "pw", &vault).expect("first save");
        vault.insert("b".to_string(), "2".to_string());
        vault_save(&path, "pw", &vault).expect("second save");
        let loaded = vault_load(&path, "pw").expect("load");
        assert_eq!(loaded.len(), 2);
        // No temp files left behind next to the vault.
        let leftovers = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != std::ffi::OsStr::new("secrets.age"))
            .count();
        assert_eq!(leftovers, 0);
    }
}
