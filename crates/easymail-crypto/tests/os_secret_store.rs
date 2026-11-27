//! The real OS credential store (specification section 5.2): Windows Credential
//! Manager on Windows, Secret Service (GNOME Keyring, KWallet, ...) on Linux.
//!
//! Ignored by default because it needs a desktop session with an unlocked
//! keyring. It uses its own random service name, so it never reads or changes
//! the entries of a real EasyMail installation (service "EasyMail"), and it
//! removes what it created.
//!
//!   cargo test -p easymail-crypto --test os_secret_store -- --ignored

use easymail_crypto::{OsSecretStore, SecretStore, store_verified};

#[test]
#[ignore = "needs the real OS credential store (desktop session with an unlocked keyring)"]
fn os_store_roundtrip_overwrite_and_delete() {
    let service = format!("EasyMail-test-{}", uuid::Uuid::new_v4());
    let store = OsSecretStore::with_service(&service);
    let key = "easymail:test:secret";
    // Binary, non-UTF-8 content of the database-key length.
    let secret: Vec<u8> = (0u8..32).map(|i| i.wrapping_mul(37) ^ 0xA5).collect();

    let result = std::panic::catch_unwind(|| {
        assert_eq!(store.retrieve(key).unwrap(), None, "a fresh service has no entry");
        store_verified(&store, key, &secret).expect("store and read back");
        assert_eq!(store.retrieve(key).unwrap(), Some(secret.clone()));

        store.store(key, b"second").unwrap();
        assert_eq!(store.retrieve(key).unwrap(), Some(b"second".to_vec()));

        store.delete(key).unwrap();
        assert_eq!(store.retrieve(key).unwrap(), None);
        store.delete(key).expect("deleting a missing entry is not an error");
    });
    // Clean up even when an assertion failed.
    let _ = store.delete(key);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
