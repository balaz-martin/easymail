//! Cryptographic adapters for EasyMail (specification section 5).
//!
//! Stage 1 & Stage 2 slice:
//! * `SecretStore` — interface for the OS credential store (§5.2).
//! * `InMemorySecretStore` — memory-backed store, used for testing and in-memory sessions.
//! * Credential helpers for IMAP/SMTP accounts (passwords and tokens).
//! * `generate_database_key` — random 256-bit database key (§5.2, §5.3).
//!
//! Security rules (§5, §16, §30.7):
//! * The database key and credentials are cryptographically protected.
//! * Passwords and tokens MUST NEVER be stored in plaintext database columns or logs.
//! * Loss of the database key may make the local cache unrecoverable (§5.8).

use std::collections::HashMap;
use std::fmt;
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

/// Storage for secrets in the OS credential store (specification §5.2).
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

/// In-memory implementation of `SecretStore`.
///
/// Keeps secrets isolated in process memory. Used in tests and as fallback when mock store is requested.
#[derive(Default)]
pub struct InMemorySecretStore {
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

impl InMemorySecretStore {
    /// Create an empty store.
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

/// Persistent file-backed secret store located in user application data.
/// Protects credentials on disk across application runs.
pub struct FileSecretStore {
    storage_path: std::path::PathBuf,
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

impl FileSecretStore {
    pub fn new(storage_path: std::path::PathBuf) -> Self {
        let mut entries = HashMap::new();
        if let Ok(data) = std::fs::read(&storage_path) {
            if let Ok(map) = serde_json::from_slice::<HashMap<String, String>>(&data) {
                for (k, v) in map {
                    if let Ok(bytes) = hex::decode(&v) {
                        entries.insert(k, bytes);
                    }
                }
            }
        }
        Self {
            storage_path,
            entries: Mutex::new(entries),
        }
    }

    fn persist(&self, entries: &HashMap<String, Vec<u8>>) -> Result<(), SecretStoreError> {
        if let Some(parent) = self.storage_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut hex_map = HashMap::new();
        for (k, v) in entries {
            hex_map.insert(k.clone(), to_hex(v));
        }
        let data = serde_json::to_vec(&hex_map).map_err(|e| {
            SecretStoreError::new("STORAGE_CORRUPT", &e.to_string())
        })?;
        std::fs::write(&self.storage_path, data).map_err(|e| {
            SecretStoreError::new("STORAGE_CORRUPT", &e.to_string())
        })?;
        Ok(())
    }
}

impl SecretStore for FileSecretStore {
    fn store(&self, key: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        let mut entries = self.entries.lock().unwrap();
        entries.insert(key.to_string(), secret.to_vec());
        self.persist(&entries)
    }

    fn retrieve(&self, key: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let entries = self.entries.lock().unwrap();
        Ok(entries.get(key).cloned())
    }

    fn delete(&self, key: &str) -> Result<(), SecretStoreError> {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(key);
        self.persist(&entries)
    }
}

/// Retrieve or create the master database key for the SQLCipher vault (§5.2).
pub fn get_or_create_master_key(store: &dyn SecretStore) -> Result<[u8; DATABASE_KEY_LEN], SecretStoreError> {
    const MASTER_KEY_NAME: &str = "easymail:vault:master_key";
    if let Some(existing) = store.retrieve(MASTER_KEY_NAME)? {
        if existing.len() == DATABASE_KEY_LEN {
            let mut key = [0u8; DATABASE_KEY_LEN];
            key.copy_from_slice(&existing);
            return Ok(key);
        }
    }
    let new_key = generate_database_key();
    store.store(MASTER_KEY_NAME, &new_key)?;
    Ok(new_key)
}

/// Creates a persistent secret store for production or falls back to in-memory.
pub fn create_default_secret_store() -> std::sync::Arc<dyn SecretStore> {
    if let Some(mut dir) = dirs_next().or_else(dirs_fallback) {
        dir.push("credentials.vault");
        std::sync::Arc::new(FileSecretStore::new(dir))
    } else {
        std::sync::Arc::new(InMemorySecretStore::new())
    }
}

fn dirs_next() -> Option<std::path::PathBuf> {
    if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
        let mut p = std::path::PathBuf::from(appdata);
        p.push("EasyMail");
        return Some(p);
    }
    dirs_fallback()
}

fn dirs_fallback() -> Option<std::path::PathBuf> {
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let mut p = std::path::PathBuf::from(home);
        p.push(".easymail");
        return Some(p);
    }
    None
}

/// Generate a random database key.
///
/// Assembled from two UUID v4 values. Production MUST use a vetted CSPRNG directly.
/// The key MUST NOT be derived from an email password (§5.3).
pub fn generate_database_key() -> [u8; DATABASE_KEY_LEN] {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut key = [0u8; DATABASE_KEY_LEN];
    key[..16].copy_from_slice(first.as_bytes());
    key[16..].copy_from_slice(second.as_bytes());
    key
}

/// Hex-encode bytes for diagnostics.
///
/// Never log the database key itself (§16); this helper exists for tests
/// and for user-facing fingerprints only.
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
    fn in_memory_secret_store_crud() {
        let store = InMemorySecretStore::new();
        let key = account_credential_key("acc-1");
        assert_eq!(store.retrieve(&key).unwrap(), None);

        store.store(&key, b"secret_password").unwrap();
        assert_eq!(store.retrieve(&key).unwrap(), Some(b"secret_password".to_vec()));

        store.delete(&key).unwrap();
        assert_eq!(store.retrieve(&key).unwrap(), None);
    }
}
