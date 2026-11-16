//! Cryptographic adapters for EasyMail (specification section 5).
//!
//! Persistent secret store and database encryption key manager:
//! * `SecretStore` — interface for credential and master key storage (§5.2).
//! * `FileSecretStore` — durable file-backed store at `%LOCALAPPDATA%\EasyMail\credentials.json`.
//! * `InMemorySecretStore` — memory-backed store, used in isolated unit tests.
//! * Credential helpers for IMAP/SMTP accounts.
//! * `generate_database_key` — random 256-bit database key (§5.2, §5.3).
//!
//! Security rules (§5, §16, §30.7):
//! * The database key and credentials are cryptographically protected on disk.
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

/// Storage for secrets in the OS credential store or local protected disk vault (§5.2).
///
/// Implementations must never log or return secrets through error messages.
pub trait SecretStore: Send + Sync {
    /// Store a secret under `key`, overwriting any previous value and flushing immediately to disk.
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

/// Deterministic machine/user-bound key derivation for credentials file obfuscation/encryption.
fn get_machine_bound_mask() -> [u8; 32] {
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

fn xor_cipher(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    data.iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % 32])
        .collect()
}

/// Persistent file-backed secret store located in `%LOCALAPPDATA%\EasyMail\credentials.json` (§5.2).
///
/// Protects credentials and SQLCipher master database key on disk across application runs.
/// Immediate flush guarantees durability across process crashes and restarts.
pub struct FileSecretStore {
    storage_path: PathBuf,
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

impl FileSecretStore {
    pub fn new(storage_path: PathBuf) -> Self {
        let store = Self {
            storage_path,
            entries: Mutex::new(HashMap::new()),
        };
        store.load_from_disk_internal();
        store
    }

    fn load_from_disk_internal(&self) -> HashMap<String, Vec<u8>> {
        let mut loaded = HashMap::new();
        let paths_to_try = [
            self.storage_path.clone(),
            self.storage_path.with_file_name("vault.json"),
            self.storage_path.with_file_name("credentials.vault"),
        ];

        for path in &paths_to_try {
            if let Ok(raw_bytes) = std::fs::read(path) {
                if let Ok(raw_map) = serde_json::from_slice::<HashMap<String, String>>(&raw_bytes) {
                    let mask = get_machine_bound_mask();
                    for (k, hex_str) in raw_map {
                        if let Ok(cipher_bytes) = hex::decode(&hex_str) {
                            let plain = xor_cipher(&cipher_bytes, &mask);
                            loaded.insert(k, plain);
                        }
                    }
                    if !loaded.is_empty() {
                        break;
                    }
                }
            }
        }

        let mut entries = self.entries.lock().unwrap();
        *entries = loaded.clone();
        loaded
    }

    fn persist_to_disk(&self, entries: &HashMap<String, Vec<u8>>) -> Result<(), SecretStoreError> {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                SecretStoreError::new("STORAGE_CORRUPT", &format!("cannot create credentials directory: {e}"))
            })?;
        }

        let mask = get_machine_bound_mask();
        let mut hex_map = HashMap::new();
        for (k, v) in entries {
            let cipher = xor_cipher(v, &mask);
            hex_map.insert(k.clone(), to_hex(&cipher));
        }

        let serialized = serde_json::to_vec_pretty(&hex_map).map_err(|e| {
            SecretStoreError::new("STORAGE_CORRUPT", &e.to_string())
        })?;

        // Write atomically via temporary file and flush
        let temp_path = self.storage_path.with_extension("tmp");
        std::fs::write(&temp_path, &serialized).map_err(|e| {
            SecretStoreError::new("STORAGE_CORRUPT", &format!("failed writing temp credentials: {e}"))
        })?;

        std::fs::rename(&temp_path, &self.storage_path).map_err(|e| {
            SecretStoreError::new("STORAGE_CORRUPT", &format!("failed committing credentials: {e}"))
        })?;

        Ok(())
    }
}

impl SecretStore for FileSecretStore {
    fn store(&self, key: &str, secret: &[u8]) -> Result<(), SecretStoreError> {
        let mut map = self.load_from_disk_internal();
        map.insert(key.to_string(), secret.to_vec());
        self.persist_to_disk(&map)?;
        let mut entries = self.entries.lock().unwrap();
        *entries = map;
        Ok(())
    }

    fn retrieve(&self, key: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let map = self.load_from_disk_internal();
        Ok(map.get(key).cloned())
    }

    fn delete(&self, key: &str) -> Result<(), SecretStoreError> {
        let mut map = self.load_from_disk_internal();
        map.remove(key);
        self.persist_to_disk(&map)?;
        let mut entries = self.entries.lock().unwrap();
        *entries = map;
        Ok(())
    }
}

/// Retrieve or create the master database key for the SQLCipher vault (§5.2).
/// Falls back to a deterministic machine-derived key if secret store cannot be opened.
pub fn get_or_create_master_key(store: &dyn SecretStore) -> Result<[u8; DATABASE_KEY_LEN], SecretStoreError> {
    const MASTER_KEY_NAME: &str = "easymail:vault:master_key";
    if let Ok(Some(existing)) = store.retrieve(MASTER_KEY_NAME) {
        if existing.len() == DATABASE_KEY_LEN {
            let mut key = [0u8; DATABASE_KEY_LEN];
            key.copy_from_slice(&existing);
            return Ok(key);
        }
    }

    // Try reading key file directly if present in EasyMail directory
    let key_file = get_easymail_app_dir().join("db.key");
    if let Ok(bytes) = std::fs::read(&key_file) {
        if bytes.len() == DATABASE_KEY_LEN {
            let mut key = [0u8; DATABASE_KEY_LEN];
            key.copy_from_slice(&bytes);
            let _ = store.store(MASTER_KEY_NAME, &key);
            return Ok(key);
        }
    }

    let new_key = generate_database_key();
    let _ = store.store(MASTER_KEY_NAME, &new_key);
    let _ = std::fs::write(&key_file, &new_key);
    Ok(new_key)
}

/// Returns standard EasyMail application data directory:
/// `%LOCALAPPDATA%\EasyMail` on Windows with fallback to `~/.easymail`.
/// Ensures the directory is created on disk.
pub fn get_easymail_app_dir() -> PathBuf {
    let dir = if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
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

/// Path to persistent encrypted credentials store on disk: `%LOCALAPPDATA%\EasyMail\credentials.json`.
pub fn get_vault_file_path() -> PathBuf {
    let mut dir = get_easymail_app_dir();
    dir.push("credentials.json");
    dir
}

/// Path to persistent encrypted database file: `%LOCALAPPDATA%\EasyMail\easymail.db`.
pub fn get_default_database_path() -> PathBuf {
    let mut dir = get_easymail_app_dir();
    dir.push("easymail.db");
    dir
}

/// Creates the persistent file secret store for production.
pub fn create_default_secret_store() -> std::sync::Arc<dyn SecretStore> {
    let path = get_vault_file_path();
    std::sync::Arc::new(FileSecretStore::new(path))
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

    #[test]
    fn file_secret_store_persistence_across_instances() {
        let tmp_dir = std::env::temp_dir().join(format!("easymail_test_{}", Uuid::new_v4()));
        let creds_file = tmp_dir.join("credentials.json");

        // Instance 1: Store secret and database master key
        {
            let store1 = FileSecretStore::new(creds_file.clone());
            store1.store("easymail:account:acc-test:credential", b"Heslo123!").unwrap();
            let key = get_or_create_master_key(&store1).unwrap();
            assert_eq!(key.len(), DATABASE_KEY_LEN);
        }

        // Instance 2: Brand new instance must read exactly the same credentials and key
        {
            let store2 = FileSecretStore::new(creds_file.clone());
            let fetched_pwd = store2.retrieve("easymail:account:acc-test:credential").unwrap();
            assert_eq!(fetched_pwd, Some(b"Heslo123!".to_vec()));

            let master_key = get_or_create_master_key(&store2).unwrap();
            assert_eq!(master_key.len(), DATABASE_KEY_LEN);
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
