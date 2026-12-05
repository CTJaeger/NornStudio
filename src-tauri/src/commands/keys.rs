//! Secret storage: OS keyring first, encrypted age-vault as fallback.
//!
//! Design (user request 2026-12-05, "encrypted vault"):
//! - Primary store is the OS keyring (macOS Keychain, Windows Credential
//!   Manager, Linux Secret Service). It is an encrypted vault integrated with
//!   the OS; no master password of ours is involved.
//! - When no keyring backend exists (typical: headless Linux without a
//!   Secret Service daemon), secrets fall back to an `age`-encrypted JSON
//!   vault in the app config dir. The vault is decrypted only while unlocked
//!   with the user's master password (Argon2/scrypt via age passphrase);
//!   the password itself is never stored, only held in memory per session.
//! - Plaintext secrets never touch disk or logs in either mode.

use std::sync::{Mutex, OnceLock};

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
}

fn vault_state() -> &'static Mutex<VaultState> {
    static STATE: OnceLock<Mutex<VaultState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(VaultState { password: None }))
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
    let plaintext =
        age::decrypt(&age::scrypt::Identity::new(identity), raw.as_bytes())
            .map_err(|_| format!("vault is corrupt or wrong master password ({ERR_VAULT_LOCKED})"))?;
    let text = String::from_utf8(plaintext).map_err(|e| format!("vault content invalid: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("vault content invalid: {e}"))
}

fn vault_save(path: &std::path::Path, password: &str, vault: &Vault) -> Result<(), String> {
    let plaintext = serde_json::to_string_pretty(vault).map_err(|e| e.to_string())?;
    let identity = age::secrecy::SecretString::from(password.to_string());
    let ciphertext = age::encrypt_and_armor(
        &age::scrypt::Recipient::new(identity),
        plaintext.as_bytes(),
    )
    .map_err(|e| format!("cannot encrypt vault: {e}"))?;
    std::fs::write(path, ciphertext).map_err(|e| format!("cannot write vault: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot set vault permissions: {e}"))?;
    }
    Ok(())
}

/// True when an OS keyring backend exists (Keychain / Credential Manager /
/// Secret Service). Headless Linux without Secret Service answers false.
fn keyring_backend_available() -> bool {
    keyring::Entry::new("ai-studio:probe", "probe").is_ok()
}

/// Reads from the OS keyring; Ok(None) when the backend is absent or empty.
fn keyring_get(provider_id: &str) -> Result<Option<String>, String> {
    if !keyring_backend_available() {
        return Ok(None);
    }
    let service = format!("ai-studio:{provider_id}");
    let entry = keyring::Entry::new(&service, "api-key").map_err(|e| format!("keyring init failed: {e}"))?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("keyring read failed: {e}")),
    }
}

fn keyring_set(provider_id: &str, secret: &str) -> Result<(), String> {
    let service = format!("ai-studio:{provider_id}");
    let entry = keyring::Entry::new(&service, "api-key").map_err(|e| format!("keyring init failed: {e}"))?;
    entry.set_password(secret).map_err(|e| format!("keyring write failed: {e}"))
}

/// Reports which store is active and the vault lock state.
#[tauri::command]
pub fn key_status(app: tauri::AppHandle) -> KeyStatus {
    let keyring_available = keyring_backend_available();
    let path = vault_path(&app).unwrap_or_default();
    let state = vault_state().lock().expect("vault state lock poisoned");
    KeyStatus {
        mode: if keyring_available { StoreMode::OsKeyring } else { StoreMode::VaultFile },
        keyring_available,
        vault_unlocked: state.password.is_some(),
        vault_exists: path.exists(),
    }
}

/// Unlocks (or creates) the vault with the master password.
#[tauri::command]
pub fn vault_unlock(app: tauri::AppHandle, password: String) -> Result<(), String> {
    let path = vault_path(&app)?;
    // Validates the password against an existing vault; for a new vault any
    // password defines it (the UI asks twice on first creation).
    if path.exists() {
        vault_load(&path, &password)?;
    }
    vault_state().lock().expect("vault state lock poisoned").password = Some(password);
    Ok(())
}

/// Drops the in-memory master password; the vault file stays encrypted.
#[tauri::command]
pub fn vault_lock() -> Result<(), String> {
    vault_state().lock().expect("vault state lock poisoned").password = None;
    Ok(())
}

/// Stores a secret: OS keyring when the backend exists, else the unlocked vault.
#[tauri::command]
pub fn key_save(app: tauri::AppHandle, provider_id: String, secret: String) -> Result<(), String> {
    if keyring_backend_available() {
        return keyring_set(&provider_id, &secret);
    }
    let path = vault_path(&app)?;
    let state = vault_state().lock().expect("vault state lock poisoned");
    // Distinguish "vault exists but is locked" from "no master password yet",
    // so the UI can offer vault creation instead of only an unlock prompt.
    let password = match state.password.clone() {
        Some(password) => password,
        None if path.exists() => return Err(ERR_VAULT_LOCKED.to_string()),
        None => return Err(ERR_VAULT_NO_PASSWORD.to_string()),
    };
    let mut vault = vault_load(&path, &password)?;
    vault.insert(provider_id, secret);
    vault_save(&path, &password, &vault)
}

/// Reads a secret from keyring or vault (vault must be unlocked).
///
/// Internal entry point shared by the IPC command and the chat command, so
/// secrets are always fetched inside Rust.
pub fn read_secret(app: &tauri::AppHandle, provider_id: &str) -> Result<Option<String>, String> {
    if keyring_backend_available() {
        return keyring_get(provider_id);
    }
    let path = vault_path(app)?;
    if !path.exists() {
        return Ok(None);
    }
    let password = vault_state()
        .lock()
        .expect("vault state lock poisoned")
        .password
        .clone()
        .ok_or(ERR_VAULT_LOCKED)?;
    let vault = vault_load(&path, &password)?;
    Ok(vault.get(provider_id).cloned())
}

/// IPC command wrapper around [`read_secret`].
#[tauri::command]
pub fn key_get(app: tauri::AppHandle, provider_id: String) -> Result<Option<String>, String> {
    read_secret(&app, &provider_id)
}

/// Removes a secret from whichever store holds it.
#[tauri::command]
pub fn key_delete(app: tauri::AppHandle, provider_id: String) -> Result<(), String> {
    let service = format!("ai-studio:{provider_id}");
    if let Ok(entry) = keyring::Entry::new(&service, "api-key") {
        let _ = entry.delete_credential();
    }
    let path = vault_path(&app)?;
    if !path.exists() {
        return Ok(());
    }
    let password = vault_state()
        .lock()
        .expect("vault state lock poisoned")
        .password
        .clone()
        .ok_or(ERR_VAULT_LOCKED)?;
    let mut vault = vault_load(&path, &password)?;
    vault.remove(&provider_id);
    vault_save(&path, &password, &vault)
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
}
