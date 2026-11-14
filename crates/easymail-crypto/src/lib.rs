//! Cryptographic adapters for EasyMail (specification section 5).
//!
//! Stage 1 slice A — no new runtime dependencies:
//! * `SecretStore` — interface for the OS credential store (§5.2).
//! * `InMemorySecretStore` — test double only, never used in production.
//! * `generate_database_key` — PROTOTYPE ONLY, built from UUID v4 bytes.
//!
//! Still open, requires owner approval (§30.4):
//! * Windows Credential Manager/DPAPI and Linux Secret Service backends.
//! * Replace the prototype RNG with a vetted CSPRNG (`rand`/`getrandom`)
//!   once versions are selected and pinned (§1 forbids inventing versions).
//! * Zeroization of key material on drop (needs a `zeroize`-style crate).
//!
//! Security rules (§5, §30.7):
//! * The database key is cryptographically random and is NEVER derived
//!   from an email password.
//! * Loss of the database key may make the local cache unrecoverable (§5.8).
//! * If the OS credential store is unavailable, fail safely and explain the
//!   problem to the user; never move secrets to a plaintext config file (§5.4).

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

/// In-memory implementation of `SecretStore`.
///
/// TEST DOUBLE ONLY. It keeps plaintext secrets in process memory and must
/// never be used outside tests. Production uses the OS credential store.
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

/// Generate a random database key.
///
/// PROTOTYPE ONLY: the key is assembled from two UUID v4 values (each
/// backed by the OS CSPRNG). Production MUST use a vetted CSPRNG directly
/// (`rand`/`getrandom`) after the owner pins versions (§1, §30.4).
///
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
        // Collision probability is negligible; this is a smoke test.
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
}
