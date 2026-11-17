# ADR 0002 — Secrets only in the OS credential store

**Status:** Accepted — explicit decision of the project owner (Martin Baláž), 2026-11-17
**Spec references:** §1 (Database key, Passwords), §3.1, §5.1–§5.4, §8, §16, §17, §18.1

## Context

Earlier revisions (commits such as `fab7304`) stored secrets in several places
that the specification forbids:

* account passwords in the `accounts.password` column and an ad-hoc
  `account_passwords` table (both created outside the migration registry);
* a "secret store" that was a JSON file (`credentials.json`, also `vault.json`,
  `credentials.vault`) masked with a machine-derived XOR key — obfuscation, not
  the OS credential store;
* the SQLCipher master key in plaintext in `db.key` next to the database;
* passwords in plaintext in the Python-side `gui_session.json`, plus direct
  Python `keyring` calls;
* passwords returned to Python by `get_account_password` and `account.list`.

`get_or_create_master_key` also generated a *new* key whenever the store could
not be read, which would make an existing encrypted database unreadable.

## Decision

1. Production secrets (database key, account passwords, later OAuth refresh
   tokens) live only in the OS credential store via `easymail_crypto::OsSecretStore`
   (`keyring` 3.6.3: Windows Credential Manager, Linux Secret Service), service
   name `EasyMail`.
2. If the OS store is unavailable, startup fails with `STORAGE_LOCKED` /
   `crypto.os_store_unavailable` and the UI explains it in Czech. There is no
   fallback file store. The master key is never regenerated after a store error.
3. One-time migration at startup (`open_encrypted_storage_with`):
   legacy files → OS store (precedence identical to the old lookup order, every
   write verified by read-back, existing OS entries never overwritten), then
   legacy DB passwords → OS store, then migration `0003_remove_password_storage`
   drops `accounts.password` and `account_passwords`, then `VACUUM`. Legacy
   files are deleted only after all secrets were verified; on any failure nothing
   is deleted and no migration runs.
4. Python never receives a secret. It hands a newly typed password to the core
   once (`account.create` / `account.update`) and asks only
   `has_account_credential(...)` / `account.list[].has_credential`.
   `gui_session.json` keeps non-secret data only; a legacy password found there
   is handed to the core once and removed from the file.
5. Tests are isolated: `EASYMAIL_DATA_DIR` relocates the data directory and
   `EASYMAIL_SECRET_STORE=memory` selects an in-process store
   (`tests/python/conftest.py`, core integration tests). The real-store round
   trip test uses a throwaway service namespace and is `#[ignore]` by default.

## Consequences

* Losing the OS credential store entry for the master key makes the local cache
  unrecoverable (§5.8); first-run documentation must say so (follow-up).
* `EASYMAIL_SECRET_STORE=memory` in production would only lose secrets, not leak
  them; it is documented as test-only.
* Rollback of migration 0003 restores an empty password column; secrets are not
  copied back into the database.
