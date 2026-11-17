//! Cryptographic adapters for EasyMail (specification section 5).
//!
//! Persistent secret store and database encryption key manager:
//! * `SecretStore` — interface for credential and master key storage (§5.2).
//! * `OsSecretStore` — Windows Credential Manager / Linux Secret Service (§5.2).
//! * `InMemorySecretStore` — memory-backed store, used in isolated unit tests.
//! * `migrate_legacy_secret_files` — one-time move of secrets from files written
//!   by earlier revisions into the OS store, after which those files are deleted.
//! * Credential helpers for IMAP/SMTP accounts.
//! * `generate_database_key` — random 256-bit database key (§5.2, §5.3).
//!
//! Security rules (§5, §16, §30.7):
//! * The database key and credentials live only in the OS credential store.
//! * Passwords and tokens MUST NEVER be stored in plaintext database columns or logs.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use uuid::Uuid;

/// Length of the random database key in bytes (256-bit).
pub const DATABASE_KEY_LEN: usize = 32;

/// Error from the secret store. Carries a stable code and a localization
/// key; the UI MUST NOT compare free-form text (specification section 3.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStoreError {
    pub code: String,
    pub message_key: String,
}

impl SecretStoreError {
    /// Create a new error with the given code and localization key.
    pub fn new(code: &str, message_key: &str) -> Self {
        Self {
            code: code.to_string(),
            message_key: message_key.to_string(),
        }
    }
}

impl fmt::Display for SecretStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message_key)
    }
}

impl std::error::Error for SecretStoreError {}

/// Storage for secrets (database key, passwords, tokens) — the OS credential store in production (§5.2).
///
/// Implementations must never log or return secrets through error messages.
pub trait SecretStore: Send + Sync {
    /// Store a secret under `key`, overwriting any previous value.
    fn store(&self, key: &str, secret: &[u8]) -> Result<(), SecretStoreError>;

    /// Retrieve a secret. `Ok(None)` means the key is absent.
    fn retrieve(&self, key: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;

    /// Delete a secret. Deleting an absent key is a no-op (idempotent).
    fn delete(&self, key: &str) -> Result<(), SecretStoreError>;
}

/// Helper function to build a consistent secret key identifier for an account credential.
pub fn account_credential_key(account_id: &str) -> String {
    format!("easymail:account:{account_id}:credential")
}

/// Compute deterministic account identifier from lowercase email address.
pub fn deterministic_account_id(email: &str) -> String {
    format!("acc:{}", email.trim().to_ascii_lowercase())
}

/// Compute deterministic folder identifier from account_id and folder name.
pub fn deterministic_folder_id(account_id: &str, folder_name: &str) -> String {
    format!("{}:{}", account_id.trim(), folder_name.trim())
}

/// In-memory implementation of `SecretStore`.
///
/// Keeps secrets isolated in process memory. Used in tests.
#[derive(Default)]
pub struct InMemorySecretStore {
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn store(&self, key: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        let mut entries = self.entries.lock().unwrap();
        entries.insert(key.to_string(), secret.to_vec());
        Ok(())
    }

    fn retrieve(&self, key: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let entries = self.entries.lock().unwrap();
        Ok(entries.get(key).cloned())
    }

    fn delete(&self, key: &str) -> Result<(), SecretStoreError> {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(key);
        Ok(())
    }
}

/// Name of the secret holding the SQLCipher master database key.
pub const MASTER_KEY_NAME: &str = "easymail:vault:master_key";

/// Service name used for entries in the OS credential store.
pub const OS_CREDENTIAL_SERVICE: &str = "EasyMail";

/// Environment variable that relocates the application data directory.
/// Used by tests so they never touch the user's real data (§18.1).
pub const DATA_DIR_ENV: &str = "EASYMAIL_DATA_DIR";

/// Environment variable selecting the secret store backend. Only the value
/// `memory` is recognised (isolated tests); anything else uses the OS store.
pub const SECRET_STORE_ENV: &str = "EASYMAIL_SECRET_STORE";

/// Secret store backed by the operating system credential store (§5.2):
/// Windows Credential Manager on Windows, Secret Service on Linux.
///
/// Secrets never touch EasyMail's own files. If the OS store is unavailable,
/// every call returns `STORAGE_LOCKED` / `crypto.os_store_unavailable` so the
/// UI can explain the problem; there is no silent plaintext fallback (§5.4).
pub struct OsSecretStore {
    service: String,
}

impl OsSecretStore {
    /// Create a store using the default EasyMail service name.
    pub fn new() -> Self {
        Self::with_service(OS_CREDENTIAL_SERVICE)
    }

    /// Create a store with a custom service namespace (used by tests).
    pub fn with_service(service: &str) -> Self {
        Self {
            service: service.to_string(),
        }
    }

    fn entry(&self, key: &str) -> Result<keyring::Entry, SecretStoreError> {
        keyring::Entry::new(&self.service, key).map_err(map_keyring_error)
    }
}

impl Default for OsSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Map keyring errors to stable codes without leaking any secret material.
fn map_keyring_error(err: keyring::Error) -> SecretStoreError {
    match err {
        keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_) => {
            SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable")
        }
        keyring::Error::TooLong(_, _) | keyring::Error::Invalid(_, _) => {
            SecretStoreError::new("INTERNAL_ERROR", "crypto.os_store_invalid_entry")
        }
        _ => SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_failed"),
    }
}

impl SecretStore for OsSecretStore {
    fn store(&self, key: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        self.entry(key)?.set_secret(secret).map_err(map_keyring_error)
    }

    fn retrieve(&self, key: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        match self.entry(key)?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_keyring_error(e)),
        }
    }

    fn delete(&self, key: &str) -> Result<(), SecretStoreError> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(map_keyring_error(e)),
        }
    }
}

/// Store a secret and verify it by reading it back (used before any legacy
/// copy is deleted, so a failed write can never lose the only copy).
pub fn store_verified(
    store: &dyn SecretStore,
    key: &str,
    secret: &[u8],
) -> Result<(), SecretStoreError> {
    store.store(key, secret)?;
    match store.retrieve(key)? {
        Some(read_back) if read_back == secret => Ok(()),
        _ => Err(SecretStoreError::new(
            "STORAGE_CORRUPT",
            "crypto.os_store_verify_failed",
        )),
    }
}

// ---------------------------------------------------------------------------
// Legacy secret files (read-only migration support)
// ---------------------------------------------------------------------------

/// Legacy secret files written by earlier revisions, in the order those
/// revisions searched them (the first non-empty file won).
pub const LEGACY_SECRET_FILES: [&str; 3] = ["credentials.json", "vault.json", "credentials.vault"];

/// Legacy plaintext database key file written by earlier revisions.
pub const LEGACY_DB_KEY_FILE: &str = "db.key";

/// Machine/user-bound XOR mask used by the legacy file format. This was only
/// obfuscation, not encryption; it is kept solely to read legacy files once.
fn legacy_machine_mask() -> [u8; 32] {
    let mut mask = [0x5au8; 32];
    let username = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    let compname = std::env::var("COMPUTERNAME").unwrap_or_default();
    let seed = format!("{}:{}", username, compname);
    for (i, b) in seed.as_bytes().iter().enumerate() {
        mask[i % 32] ^= *b;
        mask[(i + 7) % 32] = mask[(i + 7) % 32].wrapping_add(*b);
    }
    mask
}

fn legacy_xor(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    data.iter().enumerate().map(|(i, b)| b ^ key[i % 32]).collect()
}

/// Read one legacy secret file. Missing or unreadable files yield an empty map.
fn read_legacy_secret_file(path: &Path) -> HashMap<String, Vec<u8>> {
    let mut loaded = HashMap::new();
    let Ok(raw) = std::fs::read(path) else {
        return loaded;
    };
    let Ok(map) = serde_json::from_slice::<HashMap<String, String>>(&raw) else {
        return loaded;
    };
    let mask = legacy_machine_mask();
    for (k, hex_str) in map {
        if let Ok(cipher) = hex::decode(&hex_str) {
            loaded.insert(k, legacy_xor(&cipher, &mask));
        }
    }
    loaded
}

/// Write a file in the legacy format. Test fixture helper only.
#[doc(hidden)]
pub fn write_legacy_secret_file_for_tests(path: &Path, entries: &HashMap<String, Vec<u8>>) {
    let mask = legacy_machine_mask();
    let map: HashMap<String, String> = entries
        .iter()
        .map(|(k, v)| (k.clone(), to_hex(&legacy_xor(v, &mask))))
        .collect();
    std::fs::write(path, serde_json::to_vec(&map).unwrap()).unwrap();
}

/// Outcome of the one-time legacy secret migration.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LegacyMigrationReport {
    /// Number of secrets copied into the OS store.
    pub migrated_secrets: usize,
    /// Number of legacy files deleted after successful verification.
    pub removed_files: usize,
}

/// Move secrets from legacy files in `dir` into `store`, then delete the files.
///
/// Precedence mirrors the earlier revisions exactly, so the database key that
/// was effectively in use is the one that is migrated:
/// 1. the first non-empty file of [`LEGACY_SECRET_FILES`] (including its master key),
/// 2. remaining files only fill keys that are still missing (never the master key),
/// 3. `db.key` is used as master key only if no file provided one.
///
/// A secret already present in `store` is never overwritten. Files are deleted
/// only after every secret was written and verified; on any error nothing is
/// deleted and the error is returned.
pub fn migrate_legacy_secret_files(
    store: &dyn SecretStore,
    dir: &Path,
) -> Result<LegacyMigrationReport, SecretStoreError> {
    let mut report = LegacyMigrationReport::default();
    let mut effective: HashMap<String, Vec<u8>> = HashMap::new();
    let mut primary_found = false;
    let mut existing_files: Vec<PathBuf> = Vec::new();

    for name in LEGACY_SECRET_FILES {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        existing_files.push(path.clone());
        let entries = read_legacy_secret_file(&path);
        if entries.is_empty() {
            continue;
        }
        if !primary_found {
            effective.extend(entries);
            primary_found = true;
        } else {
            for (k, v) in entries {
                if k != MASTER_KEY_NAME {
                    effective.entry(k).or_insert(v);
                }
            }
        }
    }

    let db_key_path = dir.join(LEGACY_DB_KEY_FILE);
    if db_key_path.exists() {
        existing_files.push(db_key_path.clone());
        if !effective.contains_key(MASTER_KEY_NAME) {
            if let Ok(bytes) = std::fs::read(&db_key_path) {
                if bytes.len() == DATABASE_KEY_LEN {
                    effective.insert(MASTER_KEY_NAME.to_string(), bytes);
                }
            }
        }
    }

    if existing_files.is_empty() {
        return Ok(report);
    }

    // A legacy master key with the wrong length is unusable; do not migrate it.
    if effective
        .get(MASTER_KEY_NAME)
        .is_some_and(|k| k.len() != DATABASE_KEY_LEN)
    {
        effective.remove(MASTER_KEY_NAME);
    }

    for (key, secret) in &effective {
        if secret.is_empty() {
            continue;
        }
        if store.retrieve(key)?.is_some() {
            continue;
        }
        store_verified(store, key, secret)?;
        report.migrated_secrets += 1;
    }

    for path in existing_files {
        std::fs::remove_file(&path).map_err(|_| {
            SecretStoreError::new("STORAGE_CORRUPT", "crypto.legacy_file_remove_failed")
        })?;
        report.removed_files += 1;
    }
    let _ = std::fs::remove_file(dir.join("credentials.tmp"));
    Ok(report)
}

/// Retrieve or create the SQLCipher master database key (§5.2, §5.3).
///
/// The key lives only in the secret store. If the store cannot be read, the
/// error is returned: generating a new key in that situation would make the
/// existing encrypted database unreadable.
pub fn get_or_create_master_key(
    store: &dyn SecretStore,
) -> Result<[u8; DATABASE_KEY_LEN], SecretStoreError> {
    if let Some(existing) = store.retrieve(MASTER_KEY_NAME)? {
        if existing.len() != DATABASE_KEY_LEN {
            return Err(SecretStoreError::new(
                "STORAGE_CORRUPT",
                "crypto.master_key_invalid",
            ));
        }
        let mut key = [0u8; DATABASE_KEY_LEN];
        key.copy_from_slice(&existing);
        return Ok(key);
    }

    let new_key = generate_database_key();
    store_verified(store, MASTER_KEY_NAME, &new_key)?;
    Ok(new_key)
}

/// Returns the EasyMail application data directory and creates it:
/// `$EASYMAIL_DATA_DIR` if set, else `%LOCALAPPDATA%\EasyMail` on Windows,
/// else `~/.easymail`.
pub fn get_easymail_app_dir() -> PathBuf {
    let dir = if let Some(custom) = std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        PathBuf::from(custom)
    } else if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
        let mut p = PathBuf::from(appdata);
        p.push("EasyMail");
        p
    } else if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let mut p = PathBuf::from(home);
        p.push(".easymail");
        p
    } else {
        PathBuf::from(".easymail")
    };

    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Path to the encrypted database file inside the application data directory.
pub fn get_default_database_path() -> PathBuf {
    let mut dir = get_easymail_app_dir();
    dir.push("easymail.db");
    dir
}

/// Shared in-memory store used when `EASYMAIL_SECRET_STORE=memory` (tests only).
fn shared_memory_store() -> std::sync::Arc<dyn SecretStore> {
    static STORE: std::sync::OnceLock<std::sync::Arc<InMemorySecretStore>> =
        std::sync::OnceLock::new();
    STORE
        .get_or_init(|| std::sync::Arc::new(InMemorySecretStore::new()))
        .clone()
}

/// Create the production secret store: the OS credential store (§5.2).
pub fn create_default_secret_store() -> std::sync::Arc<dyn SecretStore> {
    if std::env::var(SECRET_STORE_ENV).is_ok_and(|v| v.eq_ignore_ascii_case("memory")) {
        return shared_memory_store();
    }
    std::sync::Arc::new(OsSecretStore::new())
}

/// Generate a random database key (256 bits).
pub fn generate_database_key() -> [u8; DATABASE_KEY_LEN] {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut key = [0u8; DATABASE_KEY_LEN];
    key[..16].copy_from_slice(first.as_bytes());
    key[16..].copy_from_slice(second.as_bytes());
    key
}

/// Hex-encode bytes.
pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_key_has_required_length() {
        let key = generate_database_key();
        assert_eq!(key.len(), DATABASE_KEY_LEN);
    }

    #[test]
    fn database_keys_are_random() {
        assert_ne!(generate_database_key(), generate_database_key());
    }

    #[test]
    fn to_hex_encodes_lower_case() {
        assert_eq!(to_hex(&[]), "");
        assert_eq!(to_hex(&[0x00, 0x1f, 0xab, 0xff]), "001fabff");
    }

    #[test]
    fn secret_store_error_has_stable_code_and_key() {
        let e = SecretStoreError::new("STORAGE_LOCKED", "crypto.key_store_unavailable");
        assert_eq!(e.code, "STORAGE_LOCKED");
        assert_eq!(e.message_key, "crypto.key_store_unavailable");
    }

    #[test]
    fn account_credential_key_format() {
        assert_eq!(
            account_credential_key("abc-123"),
            "easymail:account:abc-123:credential"
        );
    }

    #[test]
    fn deterministic_ids_format() {
        assert_eq!(
            deterministic_account_id("User@Example.CZ "),
            "acc:user@example.cz"
        );
        assert_eq!(
            deterministic_folder_id("acc:user@example.cz", "INBOX"),
            "acc:user@example.cz:INBOX"
        );
    }

    #[test]
    fn in_memory_secret_store_crud() {
        let store = InMemorySecretStore::new();
        let key = account_credential_key("acc-1");
        assert_eq!(store.retrieve(&key).unwrap(), None);

        store.store(&key, b"secret_password").unwrap();
        assert_eq!(store.retrieve(&key).unwrap(), Some(b"secret_password".to_vec()));

        store.delete(&key).unwrap();
        assert_eq!(store.retrieve(&key).unwrap(), None);
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("easymail_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entries(pairs: &[(&str, &[u8])]) -> HashMap<String, Vec<u8>> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_vec())).collect()
    }

    #[test]
    fn master_key_is_created_once_and_reused() {
        let store = InMemorySecretStore::new();
        let first = get_or_create_master_key(&store).unwrap();
        let second = get_or_create_master_key(&store).unwrap();
        assert_eq!(first, second);
    }

    struct FailingStore;
    impl SecretStore for FailingStore {
        fn store(&self, _: &str, _: &[u8]) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
        fn retrieve(&self, _: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
        fn delete(&self, _: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
    }

    #[test]
    fn master_key_is_not_regenerated_when_store_is_unavailable() {
        let err = get_or_create_master_key(&FailingStore).unwrap_err();
        assert_eq!(err.code, "STORAGE_LOCKED");
    }

    #[test]
    fn invalid_master_key_length_is_an_error_not_a_new_key() {
        let store = InMemorySecretStore::new();
        store.store(MASTER_KEY_NAME, b"short").unwrap();
        assert!(get_or_create_master_key(&store).is_err());
        assert_eq!(store.retrieve(MASTER_KEY_NAME).unwrap(), Some(b"short".to_vec()));
    }

    #[test]
    fn legacy_migration_prefers_primary_file_master_key_and_removes_files() {
        let dir = temp_dir();
        let primary_key = [1u8; DATABASE_KEY_LEN];
        let stale_key = [2u8; DATABASE_KEY_LEN];
        write_legacy_secret_file_for_tests(
            &dir.join("credentials.json"),
            &entries(&[(MASTER_KEY_NAME, &primary_key), ("easymail:account:a:credential", b"pw-new")]),
        );
        write_legacy_secret_file_for_tests(
            &dir.join("vault.json"),
            &entries(&[
                (MASTER_KEY_NAME, &stale_key),
                ("easymail:account:a:credential", b"pw-old"),
                ("easymail:account:b:credential", b"pw-b"),
            ]),
        );
        std::fs::write(dir.join("db.key"), stale_key).unwrap();

        let store = InMemorySecretStore::new();
        let report = migrate_legacy_secret_files(&store, &dir).unwrap();
        assert_eq!(report.migrated_secrets, 3);
        assert_eq!(report.removed_files, 3);

        assert_eq!(get_or_create_master_key(&store).unwrap(), primary_key);
        assert_eq!(store.retrieve("easymail:account:a:credential").unwrap(), Some(b"pw-new".to_vec()));
        assert_eq!(store.retrieve("easymail:account:b:credential").unwrap(), Some(b"pw-b".to_vec()));
        for name in ["credentials.json", "vault.json", "db.key"] {
            assert!(!dir.join(name).exists(), "{name} must be removed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_migration_uses_db_key_when_no_file_has_master_key() {
        let dir = temp_dir();
        let key = [7u8; DATABASE_KEY_LEN];
        std::fs::write(dir.join("db.key"), key).unwrap();
        let store = InMemorySecretStore::new();
        migrate_legacy_secret_files(&store, &dir).unwrap();
        assert_eq!(get_or_create_master_key(&store).unwrap(), key);
        assert!(!dir.join("db.key").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_migration_never_overwrites_existing_store_entries() {
        let dir = temp_dir();
        let store = InMemorySecretStore::new();
        let current = [9u8; DATABASE_KEY_LEN];
        store.store(MASTER_KEY_NAME, &current).unwrap();
        std::fs::write(dir.join("db.key"), [3u8; DATABASE_KEY_LEN]).unwrap();
        migrate_legacy_secret_files(&store, &dir).unwrap();
        assert_eq!(get_or_create_master_key(&store).unwrap(), current);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_files_are_kept_when_store_write_fails() {
        let dir = temp_dir();
        std::fs::write(dir.join("db.key"), [3u8; DATABASE_KEY_LEN]).unwrap();
        assert!(migrate_legacy_secret_files(&FailingStore, &dir).is_err());
        assert!(dir.join("db.key").exists(), "legacy copy must survive a failed migration");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_migration_without_files_is_a_no_op() {
        let dir = temp_dir();
        let report = migrate_legacy_secret_files(&InMemorySecretStore::new(), &dir).unwrap();
        assert_eq!(report, LegacyMigrationReport::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
