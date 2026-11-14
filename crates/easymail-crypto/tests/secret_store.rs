//! Tests for the SecretStore contract (specification sections 5.2, 18.1, 30.6).

use easymail_crypto::{InMemorySecretStore, SecretStore};

#[test]
fn store_then_retrieve_roundtrips_bytes() {
    let store = InMemorySecretStore::new();
    let secret = [1u8, 2, 3, 4, 5];
    store.store("db-key", &secret).unwrap();
    assert_eq!(store.retrieve("db-key").unwrap(), Some(secret.to_vec()));
}

#[test]
fn retrieve_missing_key_returns_none() {
    let store = InMemorySecretStore::new();
    assert_eq!(store.retrieve("absent").unwrap(), None);
}

#[test]
fn store_overwrites_previous_value() {
    let store = InMemorySecretStore::new();
    store.store("k", b"first").unwrap();
    store.store("k", b"second").unwrap();
    assert_eq!(store.retrieve("k").unwrap(), Some(b"second".to_vec()));
}

#[test]
fn delete_is_idempotent() {
    let store = InMemorySecretStore::new();
    store.store("k", b"value").unwrap();
    store.delete("k").unwrap();
    assert_eq!(store.retrieve("k").unwrap(), None);
    store.delete("k").unwrap(); // must not error
}

#[test]
fn retrieved_secret_is_an_independent_copy() {
    let store = InMemorySecretStore::new();
    let mut secret = vec![7u8; 4];
    store.store("k", &secret).unwrap();
    secret.fill(0);
    assert_eq!(store.retrieve("k").unwrap(), Some(vec![7u8; 4]));
}

#[test]
fn stores_are_isolated_by_key() {
    let store = InMemorySecretStore::new();
    store.store("a", b"1").unwrap();
    store.store("b", b"2").unwrap();
    assert_eq!(store.retrieve("a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(store.retrieve("b").unwrap(), Some(b"2".to_vec()));
}
