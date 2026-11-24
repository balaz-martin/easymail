//! EasyMail storage — repository layer over SQLCipher/SQLite (specification §3.1, §4, §5).
//!
//! Handles encrypted database connection, verification of cipher and FTS5,
//! transactional schema migration execution, and account persistence.

#![deny(unsafe_code)]

pub mod account_repository;
pub mod draft_repository;
pub mod folder_repository;
pub mod message_repository;
pub mod migrations;
pub mod outbox_repository;
pub mod search;

pub use account_repository::{AccountRecord, AccountRepository};
pub use draft_repository::{DraftRecord, DraftRepository};
pub use folder_repository::{FolderRecord, FolderRepository};
pub use message_repository::{MessageBodyRecord, MessageRecord, MessageRepository};
pub use outbox_repository::{OutboxRecord, OutboxRepository};
pub use search::{SearchCounts, SearchFolderScope, SearchOutcome, SearchQuery};

use easymail_core::{CoreError, CoreResult, ErrorCode};
use migrations::{
    INSERT_MIGRATION_RECORD_SQL, Migration, SCHEMA_MIGRATIONS_DDL, SELECT_APPLIED_VERSIONS_SQL, plan_migrations,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Key length expected for database encryption (256 bits).
pub const DATABASE_KEY_LEN: usize = 32;

/// Contact item stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredContact {
    pub id: String,
    pub name: String,
    pub email: String,
    pub notes: String,
}

/// A password found in legacy database storage (see `legacy_account_passwords`).
pub struct LegacyAccountPassword {
    pub account_id: String,
    pub email_address: String,
    pub password: String,
}

impl std::fmt::Debug for LegacyAccountPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the secret (§16, §17).
        f.debug_struct("LegacyAccountPassword")
            .field("account_id", &self.account_id)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// One user shortcut override (§4.1, §27.3). `key_combination` is the
/// shortcut text (`Ctrl+Shift+N`, or a single letter for single-letter mode).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeybindingRecord {
    pub action_id: String,
    pub scope: String,
    pub key_combination: String,
    pub is_enabled: bool,
    pub is_override: bool,
}

/// A folder removed by [`Database::prune_folders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedFolder {
    pub folder_id: String,
    pub remote_name: String,
    pub cached_messages: i64,
}

/// One stored rule: `conditions` holds the rule document (name, account,
/// conditions), `actions` the action, both as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRecord {
    pub id: String,
    pub conditions: String,
    pub actions: String,
    pub execution_order: i64,
    pub is_enabled: bool,
}

/// Tables whose row counts must match between a database and its backup.
pub const BACKUP_VERIFIED_TABLES: &[&str] =
    &["accounts", "folders", "messages", "message_bodies", "drafts", "outbox", "contacts", "rules"];

/// A wrapper around an encrypted SQLCipher SQLite connection.
pub struct Database {
    conn: Connection,
}

/// The backup password as an SQL string literal for `PRAGMA key` / `KEY`.
/// At least 8 characters, no control characters.
fn passphrase_literal(passphrase: &str) -> CoreResult<String> {
    if passphrase.chars().count() < 8 || passphrase.chars().any(char::is_control) {
        return Err(CoreError::new_code(ErrorCode::AuthRejected, "backup.weak_password"));
    }
    Ok(format!("'{}'", passphrase.replace('\'', "''")))
}

impl Database {
    /// Open or create an encrypted database at the given path with the provided key.
    ///
    /// Executes PRAGMA key, sets WAL pragmas, checks encryption integrity, and verifies FTS5 support.
    pub fn open(path: &Path, key: &[u8; DATABASE_KEY_LEN]) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.open_failed"))?;

        let db = Self { conn };
        db.apply_key(key)?;
        db.configure_performance_pragmas()?;
        db.verify_encryption_and_fts5()?;
        db.init_schema_migrations_table()?;

        Ok(db)
    }

    /// Open a portable backup encrypted with the user's backup password
    /// (SQLCipher derives the key with PBKDF2-HMAC-SHA512). A wrong password or
    /// a file that is not such a backup gives `backup.wrong_password`.
    pub fn open_with_passphrase(path: &Path, passphrase: &str) -> CoreResult<Self> {
        let pragma = passphrase_literal(passphrase)?;
        // Only an existing file: a mistyped path must not become an empty "backup".
        if !path.is_file() {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "backup.not_found"));
        }
        // CREATE is needed by a backup attached to this connection (import);
        // the backup file itself is only read.
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.open_failed"))?;
        conn.execute_batch(&format!("PRAGMA key = {pragma};"))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.key_failed"))?;
        // The first read of the file shows whether the password fits.
        conn.query_row("SELECT count(*) FROM sqlite_master;", [], |r| r.get::<_, i64>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::AuthRejected, "backup.wrong_password"))?;
        let db = Self { conn };
        db.verify_encryption_and_fts5()?;
        Ok(db)
    }

    /// Open an in-memory encrypted database, primarily for testing.
    pub fn open_in_memory(key: &[u8; DATABASE_KEY_LEN]) -> CoreResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.open_failed"))?;

        let db = Self { conn };
        db.apply_key(key)?;
        db.configure_performance_pragmas()?;
        db.verify_encryption_and_fts5()?;
        db.init_schema_migrations_table()?;

        Ok(db)
    }

    /// Portable backup (§5.5): a verified copy encrypted with the user's
    /// backup password instead of this computer's key, so it can be restored
    /// after a reinstall or on another computer. Written to a temporary file
    /// next to `target` and renamed only after it was opened with the
    /// password and checked like a restore.
    pub fn export_with_passphrase(&self, target: &Path, passphrase: &str) -> CoreResult<Vec<(String, i64)>> {
        let fail = |k: &str| CoreError::new_code(ErrorCode::StorageCorrupt, k);
        let literal = passphrase_literal(passphrase)?;
        let partial = target.with_extension("partial");
        let _ = std::fs::remove_file(&partial);
        let partial_str = partial.to_str().ok_or_else(|| fail("backup.invalid_path"))?.replace('\'', "''");
        self.checkpoint()?;
        let export = self.conn.execute_batch(&format!(
            "ATTACH DATABASE '{partial_str}' AS easymail_export KEY {literal};
             SELECT sqlcipher_export('easymail_export');
             DETACH DATABASE easymail_export;"
        ));
        if export.is_err() {
            let _ = self.conn.execute_batch("DETACH DATABASE easymail_export;");
            let _ = std::fs::remove_file(&partial);
            return Err(fail("backup.export_failed"));
        }
        let expected = self.row_counts()?;
        let verified = (|| {
            let copy = Database::open_with_passphrase(&partial, passphrase)?;
            copy.integrity_check()?;
            if copy.row_counts()? != expected {
                return Err(fail("backup.verification_failed"));
            }
            Ok(())
        })();
        if let Err(e) = verified {
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
        let _ = std::fs::remove_file(target); // the save dialog confirmed replacing it
        std::fs::rename(&partial, target).map_err(|_| {
            let _ = std::fs::remove_file(&partial);
            fail("backup.write_failed")
        })?;
        Ok(expected)
    }

    /// Set encryption key via PRAGMA key with raw hex bytes.
    fn apply_key(&self, key: &[u8; DATABASE_KEY_LEN]) -> CoreResult<()> {
        let hex_key = easymail_crypto::to_hex(key);
        let pragma = format!("PRAGMA key = \"x'{hex_key}'\";");
        self.conn
            .execute_batch(&pragma)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.key_failed"))?;
        Ok(())
    }

    /// Configure SQLite performance and concurrency pragmas including WAL mode and non-blocking timeout.
    fn configure_performance_pragmas(&self) -> CoreResult<()> {
        self.conn
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA temp_store = MEMORY;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.pragma_config_failed"))?;
        Ok(())
    }

    /// Verify encryption and that FTS5 extension is enabled and working (§1, §5.1).
    pub fn verify_encryption_and_fts5(&self) -> CoreResult<()> {
        let cipher_version: Result<String, _> = self.conn.query_row("PRAGMA cipher_version;", [], |row| row.get(0));

        match cipher_version {
            Ok(v) if !v.trim().is_empty() => (),
            _ => {
                return Err(CoreError::new_code(ErrorCode::StorageCorrupt, "storage.sqlcipher_required"));
            }
        }

        let fts5_check = self.conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS temp._fts5_check USING fts5(content);
             DROP TABLE temp._fts5_check;",
        );

        if fts5_check.is_err() {
            return Err(CoreError::new_code(ErrorCode::StorageCorrupt, "storage.fts5_unavailable"));
        }

        Ok(())
    }

    /// Ensure the `schema_migrations` table exists.
    fn init_schema_migrations_table(&self) -> CoreResult<()> {
        self.conn
            .execute_batch(SCHEMA_MIGRATIONS_DDL)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.migration_init_failed"))
    }

    /// Compatibility no-op: the `contacts` table is owned by migration 0001
    /// (§4.1, §5.6). Earlier revisions created a conflicting ad-hoc table here,
    /// which made migration 0002 fail; see `apply_migrations` for the upgrade path.
    pub fn init_contacts_table(&self) -> CoreResult<()> {
        Ok(())
    }

    /// Return true when `table` has a column named `column`.
    fn table_has_column(conn: &Connection, table: &str, column: &str) -> CoreResult<bool> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table});"))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;
        let names = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;
        for name in names.flatten() {
            if name.eq_ignore_ascii_case(column) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Return true when a table with the given name exists.
    fn table_exists(conn: &Connection, table: &str) -> CoreResult<bool> {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1;",
            params![table],
            |row| row.get::<_, i64>(0),
        )
        .map(|c| c > 0)
        .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))
    }

    /// Save or update a contact in the database.
    /// Add the sender of a received message as a contact, unless the address
    /// is already known: a contact the user edited (name, notes) is never
    /// overwritten by incoming mail.
    pub fn harvest_contact(&self, name: &str, email: &str) -> CoreResult<()> {
        let clean_email = email.trim();
        if clean_email.is_empty() {
            return Err(CoreError::new_code(ErrorCode::InternalError, "contact.email_required"));
        }
        let now = chrono::Utc::now().to_rfc3339();
        self.conn
            .execute(
                "INSERT INTO contacts (id, email_address, display_name, source, user_notes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'local', '', ?4, ?4)
                 ON CONFLICT(email_address) DO NOTHING;",
                params![uuid::Uuid::new_v4().to_string(), clean_email, name.trim(), now],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.save_failed"))?;
        Ok(())
    }

    pub fn save_contact(&self, id: &str, name: &str, email: &str, notes: &str) -> CoreResult<()> {
        let clean_id = id.trim();
        let clean_name = name.trim();
        let clean_email = email.trim();
        let clean_notes = notes.trim();

        if clean_email.is_empty() {
            return Err(CoreError::new_code(ErrorCode::InternalError, "contact.email_required"));
        }

        self.conn
            .execute(
                "INSERT INTO contacts
                     (id, email_address, display_name, source, user_notes, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'local', ?4, ?5, ?5)
                 ON CONFLICT(email_address) DO UPDATE SET
                     display_name = excluded.display_name,
                     user_notes = excluded.user_notes,
                     updated_at = excluded.updated_at;",
                params![clean_id, clean_email, clean_name, clean_notes, chrono::Utc::now().to_rfc3339()],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.save_failed"))?;

        Ok(())
    }

    /// Delete contact by ID or email.
    pub fn delete_contact(&self, id_or_email: &str) -> CoreResult<bool> {
        let trimmed = id_or_email.trim();
        let lower = trimmed.to_ascii_lowercase();

        let count = self
            .conn
            .execute("DELETE FROM contacts WHERE id = ?1 OR lower(email_address) = ?2;", params![trimmed, lower])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.delete_failed"))?;

        Ok(count > 0)
    }

    /// List all contacts stored in the database.
    pub fn list_contacts(&self) -> CoreResult<Vec<StoredContact>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, display_name, email_address, user_notes FROM contacts
                 ORDER BY display_name ASC, email_address ASC;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.list_failed"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(StoredContact {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    email: row.get(2)?,
                    notes: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.list_failed"))?;

        let mut list = Vec::new();
        for c in rows.flatten() {
            list.push(c);
        }
        Ok(list)
    }

    /// Passwords left in the database by earlier revisions, one per account,
    /// using the precedence those revisions applied (`accounts.password`
    /// first, then `account_passwords` by id, then by email address).
    ///
    /// Used exactly once, before migration 0003 removes these columns, to move
    /// the secrets into the OS credential store (§5.2). Returns an empty list
    /// when the legacy storage no longer exists.
    pub fn legacy_account_passwords(&self) -> CoreResult<Vec<LegacyAccountPassword>> {
        if !Self::table_exists(&self.conn, "accounts")? {
            return Ok(Vec::new());
        }
        let has_column = Self::table_has_column(&self.conn, "accounts", "password")?;
        let has_table = Self::table_exists(&self.conn, "account_passwords")?;
        if !has_column && !has_table {
            return Ok(Vec::new());
        }

        let column_expr = if has_column { "NULLIF(a.password, '')" } else { "NULL" };
        let table_expr = if has_table {
            "(SELECT NULLIF(p.password, '') FROM account_passwords p
               WHERE p.account_id = a.id AND p.password <> '' LIMIT 1),
              (SELECT NULLIF(p.password, '') FROM account_passwords p
               WHERE (lower(p.email) = lower(a.email_address)
                      OR lower(p.account_id) = lower(a.email_address))
                 AND p.password <> '' LIMIT 1)"
        } else {
            "NULL, NULL"
        };
        let sql = format!(
            "SELECT a.id, a.email_address, COALESCE({column_expr}, {table_expr}) AS pwd
             FROM accounts a ORDER BY a.created_at ASC;"
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;

        let mut out = Vec::new();
        for row in rows {
            let (account_id, email_address, pwd) =
                row.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;
            if let Some(password) = pwd.filter(|p| !p.trim().is_empty()) {
                out.push(LegacyAccountPassword { account_id, email_address, password: password.trim().to_string() });
            }
        }
        Ok(out)
    }

    /// Rebuild the database file so pages freed by dropped legacy columns are
    /// not kept around (still encrypted by SQLCipher; no SSD overwrite promise, §5.7).
    pub fn vacuum(&self) -> CoreResult<()> {
        self.conn
            .execute_batch("VACUUM;")
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.vacuum_failed"))
    }

    /// Move the cached messages (with bodies, attachments and the search index)
    /// of a folder renamed on the server to its new folder row, giving each a
    /// new id from `new_id`. The old folder row is removed; its children are
    /// detached first. Runs in one transaction; returns the number moved.
    pub fn rename_folder_cache(
        &self,
        account_id: &str,
        old_remote: &str,
        new_remote: &str,
        new_id: impl Fn(&MessageRecord) -> String,
    ) -> CoreResult<usize> {
        let fail = || CoreError::new_code(ErrorCode::StorageCorrupt, "folder.rename_failed");
        let old_folder = self.folders().get_by_name(account_id, old_remote)?.ok_or_else(fail)?;
        let new_folder = self.folders().get_by_name(account_id, new_remote)?.ok_or_else(fail)?;
        let records = self.messages().list_by_folder(&old_folder.id, usize::MAX >> 1)?;
        self.conn.execute_batch("BEGIN IMMEDIATE; PRAGMA defer_foreign_keys = ON;").map_err(|_| fail())?;
        let result = (|| {
            for rec in &records {
                let id = new_id(rec);
                // Children first (the FK is checked at commit), then the message:
                // its update trigger re-indexes it with the moved body.
                for table in ["message_bodies", "attachments"] {
                    self.conn
                        .execute(
                            &format!("UPDATE {table} SET message_id = ?1 WHERE message_id = ?2;"),
                            params![id, rec.id],
                        )
                        .map_err(|_| fail())?;
                }
                self.conn
                    .execute(
                        "UPDATE messages SET id = ?1, folder_id = ?2,
                             envelope = CASE WHEN json_valid(envelope) THEN json_set(envelope, '$.mailbox', ?3) ELSE envelope END
                         WHERE id = ?4;",
                        params![id, new_folder.id, new_remote, rec.id],
                    )
                    .map_err(|_| fail())?;
            }
            self.conn
                .execute("UPDATE folders SET parent_id = NULL WHERE parent_id = ?1;", params![old_folder.id])
                .map_err(|_| fail())?;
            self.conn.execute("DELETE FROM folders WHERE id = ?1;", params![old_folder.id]).map_err(|_| fail())?;
            Ok(records.len())
        })();
        match result {
            Ok(n) => {
                self.conn.execute_batch("COMMIT;").map_err(|_| fail())?;
                Ok(n)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    /// Remove folders of an account that the server no longer lists, with
    /// their cached messages (one transaction). INBOX is never removed, and
    /// nothing is removed when `listed` does not look like a complete list
    /// (empty or without INBOX). Children that are still listed are moved to
    /// the top level first, so the parent's ON DELETE CASCADE cannot take them.
    /// Returns what was removed, for the user to be told.
    pub fn prune_folders(
        &self,
        account_id: &str,
        listed: &std::collections::HashSet<String>,
    ) -> CoreResult<Vec<RemovedFolder>> {
        if listed.is_empty() || !listed.iter().any(|n| n.eq_ignore_ascii_case("INBOX")) {
            return Ok(Vec::new());
        }
        let fail = || CoreError::new_code(ErrorCode::StorageCorrupt, "folder.prune_failed");
        let gone: Vec<(String, String)> = self
            .folders()
            .list_by_account(account_id)?
            .into_iter()
            .filter(|f| !listed.contains(&f.remote_name) && !f.remote_name.eq_ignore_ascii_case("INBOX"))
            .map(|f| (f.id, f.remote_name))
            .collect();
        if gone.is_empty() {
            return Ok(Vec::new());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE;").map_err(|_| fail())?;
        let result = (|| {
            let mut removed = Vec::new();
            for (id, remote) in &gone {
                let cached: i64 = self
                    .conn
                    .query_row("SELECT COUNT(*) FROM messages WHERE folder_id = ?1;", params![id], |r| r.get(0))
                    .map_err(|_| fail())?;
                self.conn
                    .execute("UPDATE folders SET parent_id = NULL WHERE parent_id = ?1;", params![id])
                    .map_err(|_| fail())?;
                self.conn.execute("DELETE FROM messages WHERE folder_id = ?1;", params![id]).map_err(|_| fail())?;
                self.conn.execute("DELETE FROM folders WHERE id = ?1;", params![id]).map_err(|_| fail())?;
                removed.push(RemovedFolder {
                    folder_id: id.clone(),
                    remote_name: remote.clone(),
                    cached_messages: cached,
                });
            }
            Ok(removed)
        })();
        match result {
            Ok(removed) => {
                self.conn.execute_batch("COMMIT;").map_err(|_| fail())?;
                Ok(removed)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    /// Whether the cache already holds messages of this folder.
    pub fn folder_has_messages(&self, account_id: &str, folder_id: &str) -> bool {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND folder_id = ?2);",
                params![account_id, folder_id],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// Stored rules (JSON documents) in execution order (§4.1 `rules`).
    pub fn list_rules(&self) -> CoreResult<Vec<RuleRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, conditions, actions, execution_order, is_enabled FROM rules ORDER BY execution_order, created_at;")
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "rule.read_failed"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(RuleRecord {
                    id: r.get(0)?,
                    conditions: r.get(1)?,
                    actions: r.get(2)?,
                    execution_order: r.get(3)?,
                    is_enabled: r.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "rule.read_failed"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "rule.read_failed"))
    }

    /// Insert or replace a rule.
    pub fn save_rule(&self, rule: &RuleRecord) -> CoreResult<()> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn
            .execute(
                "INSERT INTO rules (id, conditions, actions, execution_order, is_enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
                 ON CONFLICT(id) DO UPDATE SET conditions = excluded.conditions, actions = excluded.actions,
                     execution_order = excluded.execution_order, is_enabled = excluded.is_enabled,
                     updated_at = excluded.updated_at;",
                params![rule.id, rule.conditions, rule.actions, rule.execution_order, rule.is_enabled as i64, now],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "rule.save_failed"))?;
        Ok(())
    }

    pub fn delete_rule(&self, id: &str) -> CoreResult<bool> {
        self.conn
            .execute("DELETE FROM rules WHERE id = ?1;", params![id])
            .map(|n| n > 0)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "rule.delete_failed"))
    }

    /// Mark or unmark a contact as favourite (by id or e-mail address).
    pub fn set_contact_favorite(&self, id_or_email: &str, favorite: bool) -> CoreResult<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE contacts SET is_favorite = ?1, updated_at = ?2 WHERE id = ?3 OR email_address = ?3;",
                params![favorite as i64, chrono::Utc::now().to_rfc3339(), id_or_email.trim()],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.save_failed"))?;
        Ok(n > 0)
    }

    /// E-mail addresses of favourite contacts.
    pub fn favorite_contacts(&self) -> CoreResult<std::collections::HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT email_address FROM contacts WHERE is_favorite = 1;")
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.list_failed"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.list_failed"))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Stored settings document `name` (JSON text), if any (§16).
    pub fn load_settings(&self, name: &str) -> CoreResult<Option<String>> {
        self.conn
            .query_row("SELECT value FROM app_settings WHERE name = ?1;", params![name], |r| r.get(0))
            .optional()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "settings.read_failed"))
    }

    /// Replace settings document `name`; the value must be a JSON object.
    pub fn save_settings(&self, name: &str, json: &str) -> CoreResult<()> {
        let parsed: serde_json::Value = serde_json::from_str(json)
            .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "settings.invalid_json"))?;
        if !parsed.is_object() {
            return Err(CoreError::new_code(ErrorCode::InternalError, "settings.invalid_json"));
        }
        self.conn
            .execute(
                "INSERT INTO app_settings (name, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(name) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at;",
                params![name, parsed.to_string(), chrono::Utc::now().to_rfc3339()],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "settings.write_failed"))?;
        Ok(())
    }

    /// User shortcut overrides (§4.1 `keybindings`): (action, scope, keys, enabled).
    pub fn list_keybindings(&self) -> CoreResult<Vec<KeybindingRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT action_id, scope, key_combination, is_enabled, is_override FROM keybindings ORDER BY action_id;")
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "keybindings.read_failed"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(KeybindingRecord {
                    action_id: r.get(0)?,
                    scope: r.get(1)?,
                    key_combination: r.get(2)?,
                    is_enabled: r.get::<_, i64>(3)? != 0,
                    is_override: r.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "keybindings.read_failed"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "keybindings.read_failed"))
    }

    /// Replace all overrides in one transaction (Save in the shortcut manager).
    pub fn replace_keybindings(&self, rows: &[KeybindingRecord]) -> CoreResult<()> {
        let fail = || CoreError::new_code(ErrorCode::StorageCorrupt, "keybindings.write_failed");
        self.conn.execute_batch("BEGIN IMMEDIATE;").map_err(|_| fail())?;
        let result = (|| {
            self.conn.execute("DELETE FROM keybindings;", []).map_err(|_| fail())?;
            for r in rows {
                self.conn
                    .execute(
                        "INSERT INTO keybindings (action_id, scope, key_combination, is_enabled, is_override)
                         VALUES (?1, ?2, ?3, ?4, ?5);",
                        params![r.action_id, r.scope, r.key_combination, r.is_enabled as i64, r.is_override as i64],
                    )
                    .map_err(|_| fail())?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => self.conn.execute_batch("COMMIT;").map_err(|_| fail()),
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    /// `PRAGMA integrity_check` result is "ok".
    pub fn integrity_check(&self) -> CoreResult<()> {
        let result: String = self
            .conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.integrity_check_failed"))?;
        if result.eq_ignore_ascii_case("ok") {
            Ok(())
        } else {
            Err(CoreError::new_code(ErrorCode::StorageCorrupt, "storage.integrity_check_failed"))
        }
    }

    /// Flush the write-ahead log into the database file (safe checkpoint).
    pub fn checkpoint(&self) -> CoreResult<()> {
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| r.get::<_, i64>(0))
            .map(|_| ())
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.checkpoint_failed"))
    }

    /// Row counts of the user-data tables (backup verification).
    pub fn row_counts(&self) -> CoreResult<Vec<(String, i64)>> {
        BACKUP_VERIFIED_TABLES
            .iter()
            .map(|t| {
                self.conn
                    .query_row(&format!("SELECT COUNT(*) FROM {t};"), [], |r| r.get(0))
                    .map(|n| (t.to_string(), n))
                    .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.count_failed"))
            })
            .collect()
    }

    /// Encrypted backup (§5.5): copy the database into a new file encrypted
    /// with the same key, then verify it like a restore would — open it with
    /// the key, run an integrity check and compare row counts. A backup that
    /// fails verification is deleted and the error returned.
    pub fn backup_to(&self, target: &Path, key: &[u8; DATABASE_KEY_LEN]) -> CoreResult<Vec<(String, i64)>> {
        if target.exists() {
            return Err(CoreError::new_code(ErrorCode::StorageCorrupt, "backup.target_exists"));
        }
        let fail = |k: &str| CoreError::new_code(ErrorCode::StorageCorrupt, k);
        let target_str = target.to_str().ok_or_else(|| fail("backup.invalid_path"))?.replace('\'', "''");
        let hex_key = easymail_crypto::to_hex(key);
        self.checkpoint()?;
        let export = self.conn.execute_batch(&format!(
            "ATTACH DATABASE '{target_str}' AS easymail_backup KEY \"x'{hex_key}'\";
             SELECT sqlcipher_export('easymail_backup');
             DETACH DATABASE easymail_backup;"
        ));
        if export.is_err() {
            let _ = self.conn.execute_batch("DETACH DATABASE easymail_backup;");
            let _ = std::fs::remove_file(target);
            return Err(fail("backup.export_failed"));
        }
        let expected = self.row_counts()?;
        let verified = (|| {
            let copy = Database::open(target, key)?;
            copy.integrity_check()?;
            if copy.row_counts()? != expected {
                return Err(fail("backup.verification_failed"));
            }
            Ok(())
        })();
        if let Err(e) = verified {
            let _ = std::fs::remove_file(target);
            return Err(e);
        }
        Ok(expected)
    }

    /// Set message flag in database (e.g. `\\Seen` or `\\Flagged`).
    pub fn set_message_flag(&self, message_id: &str, flag: &str, value: bool) -> CoreResult<bool> {
        let trimmed_id = message_id.trim();
        let msg = self.messages().get_by_id(trimmed_id)?;
        if let Some(mut m) = msg {
            let mut flags: Vec<String> = serde_json::from_str(&m.flags).unwrap_or_default();
            let flag_lower = flag.to_ascii_lowercase();
            let had_flag = flags.iter().any(|f| f.to_ascii_lowercase() == flag_lower);

            if value && !had_flag {
                flags.push(flag.to_string());
            } else if !value && had_flag {
                flags.retain(|f| f.to_ascii_lowercase() != flag_lower);
            }

            m.flags = serde_json::to_string(&flags).unwrap_or_else(|_| "[]".to_string());
            self.messages().update_flags(trimmed_id, &m.flags)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Move message to Trash folder or mark permanent deleted.
    pub fn delete_message_record(&self, message_id: &str, permanent: bool) -> CoreResult<bool> {
        let trimmed_id = message_id.trim();
        if permanent {
            let _ = self.messages().delete_permanent(trimmed_id);
            return Ok(true);
        }

        // Try moving to Trash folder
        let msg = self.messages().get_by_id(trimmed_id)?;
        if let Some(m) = msg {
            if m.folder_id.eq_ignore_ascii_case("TRASH") || m.folder_id.contains("Koš") {
                let _ = self.messages().delete_permanent(trimmed_id);
            } else {
                let _ = self.messages().move_to_folder(trimmed_id, "TRASH");
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Full-text search with filters over the encrypted cache (§14).
    pub fn search_messages(&self, query: &SearchQuery) -> CoreResult<SearchOutcome> {
        search::search(&self.conn, query)
    }

    /// First page of a search only (shown at once, §10.5).
    pub fn search_page(&self, query: &SearchQuery) -> CoreResult<Vec<MessageRecord>> {
        search::search_page(&self.conn, query)
    }

    /// The counts a search announces, computed after the first page.
    pub fn search_counts(&self, query: &SearchQuery) -> CoreResult<SearchCounts> {
        search::search_counts(&self.conn, query)
    }

    /// Retrieve the list of applied migration versions from `schema_migrations`.
    pub fn get_applied_versions(&self) -> CoreResult<Vec<u32>> {
        let mut stmt = self
            .conn
            .prepare(SELECT_APPLIED_VERSIONS_SQL)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;

        let rows = stmt
            .query_map([], |row| row.get::<_, u32>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;

        let mut versions = Vec::new();
        for version in rows {
            let v = version
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.invalid_version_record"))?;
            versions.push(v);
        }
        Ok(versions)
    }

    /// Run pending migrations transactionally (§5.6).
    pub fn apply_migrations(&mut self, registry: &[Migration]) -> CoreResult<usize> {
        let applied = self.get_applied_versions()?;
        let plan = plan_migrations(registry, &applied)
            .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.invalid_migration_plan"))?;

        if plan.is_empty() {
            return Ok(0);
        }

        let applied_count = plan.len();
        let tx =
            self.conn.transaction().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.tx_failed"))?;

        // Earlier revisions created an ad-hoc `contacts(id, name, email, notes)`
        // table before migrations ran, which made migration 0002 fail. While the
        // initial schema is still pending, move such a table aside and copy its
        // rows into the migration-owned table inside the same transaction.
        let creates_initial_schema = plan.iter().any(|m| m.version == 1);
        let legacy_contacts = creates_initial_schema
            && Self::table_exists(&tx, "contacts")?
            && !Self::table_has_column(&tx, "contacts", "email_address")?;
        if legacy_contacts {
            tx.execute_batch(
                "DROP INDEX IF EXISTS idx_contacts_email;
                 ALTER TABLE contacts RENAME TO contacts_legacy_v0;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed"))?;
        }

        for migration in plan {
            tx.execute_batch(migration.up)
                .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.migration_exec_failed"))?;

            let now = chrono::Utc::now().to_rfc3339();
            tx.execute(INSERT_MIGRATION_RECORD_SQL, params![migration.version, migration.id, now])
                .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.migration_record_failed"))?;
        }

        if legacy_contacts {
            let now = chrono::Utc::now().to_rfc3339();
            tx.execute(
                "INSERT OR IGNORE INTO contacts
                     (id, email_address, display_name, source, user_notes, created_at, updated_at)
                 SELECT id, trim(email), trim(name), 'legacy', COALESCE(notes, ''), ?1, ?1
                 FROM contacts_legacy_v0
                 WHERE trim(email) <> '';",
                params![now],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed"))?;
            tx.execute_batch("DROP TABLE contacts_legacy_v0;")
                .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed"))?;
        }

        tx.commit().map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.commit_failed"))?;

        Ok(applied_count)
    }

    /// Delete all duplicate account rows sharing the same lowercase email address,
    /// keeping the oldest account record and cascading deletions.
    pub fn deduplicate_accounts(&self) -> CoreResult<usize> {
        let accounts = match self.accounts().list() {
            Ok(accs) => accs,
            Err(_) => return Ok(0),
        };

        let mut seen_emails = HashSet::new();
        let mut ids_to_delete = Vec::new();

        for acc in accounts {
            let lower = acc.email_address.trim().to_ascii_lowercase();
            if !seen_emails.insert(lower) {
                ids_to_delete.push(acc.id);
            }
        }

        let count = ids_to_delete.len();
        for id in ids_to_delete {
            let _ = self.delete_account(&id);
        }

        Ok(count)
    }

    /// Delete an account and all its associated data (messages, bodies, folders, drafts, outbox) completely.
    /// Credentials live in the OS credential store and are removed by the caller.
    pub fn delete_account(&self, account_id: &str) -> CoreResult<()> {
        let trimmed_id = account_id.trim();
        if trimmed_id.is_empty() {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }

        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.tx_failed"))?;

        // Delete message bodies for all messages belonging to this account
        let _ = tx.execute(
            "DELETE FROM message_bodies WHERE message_id IN (SELECT id FROM messages WHERE account_id = ?1);",
            params![trimmed_id],
        );

        // Delete messages
        let _ = tx.execute("DELETE FROM messages WHERE account_id = ?1;", params![trimmed_id]);

        // Delete folders
        let _ = tx.execute("DELETE FROM folders WHERE account_id = ?1;", params![trimmed_id]);

        // Delete drafts
        let _ = tx.execute("DELETE FROM drafts WHERE account_id = ?1;", params![trimmed_id]);

        // Delete outbox items
        let _ = tx.execute("DELETE FROM outbox WHERE account_id = ?1;", params![trimmed_id]);

        // Delete account record
        let deleted = tx
            .execute("DELETE FROM accounts WHERE id = ?1;", params![trimmed_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.delete_failed"))?;

        tx.commit().map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.commit_failed"))?;

        if deleted == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }

        Ok(())
    }

    /// Access the underlying connection reference.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Return an account repository handle bound to this database connection.
    pub fn accounts(&self) -> AccountRepository<'_> {
        AccountRepository::new(&self.conn)
    }

    /// Return a folder repository handle bound to this database connection.
    pub fn folders(&self) -> FolderRepository<'_> {
        FolderRepository::new(&self.conn)
    }

    /// Return a message repository handle bound to this database connection.
    pub fn messages(&self) -> MessageRepository<'_> {
        MessageRepository::new(&self.conn)
    }

    /// Return a draft repository handle bound to this database connection.
    pub fn drafts(&self) -> DraftRepository<'_> {
        DraftRepository::new(&self.conn)
    }

    /// Return an outbox repository handle bound to this database connection.
    pub fn outbox(&self) -> OutboxRepository<'_> {
        OutboxRepository::new(&self.conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use easymail_crypto::generate_database_key;

    #[test]
    fn encrypted_in_memory_database_initializes_and_verifies_fts5() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        assert!(db.verify_encryption_and_fts5().is_ok());

        let applied = db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(applied, migrations::MIGRATIONS.len());

        let versions = db.get_applied_versions().unwrap();
        assert_eq!(versions, (1..=migrations::MIGRATIONS.len() as u32).collect::<Vec<u32>>());

        let reapplied = db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(reapplied, 0);
    }

    #[test]
    fn test_contacts_crud_operations() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        db.save_contact("c-1", "Jan Novak", "jan@example.cz", "Poznamka").unwrap();
        let list = db.list_contacts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Jan Novak");
        assert_eq!(list[0].email, "jan@example.cz");

        // Update
        db.save_contact("c-1", "Jan Novak Starsi", "jan@example.cz", "Nova poznamka").unwrap();
        let list_updated = db.list_contacts().unwrap();
        assert_eq!(list_updated.len(), 1);
        assert_eq!(list_updated[0].name, "Jan Novak Starsi");

        // Delete
        let deleted = db.delete_contact("jan@example.cz").unwrap();
        assert!(deleted);
        assert!(db.list_contacts().unwrap().is_empty());
    }

    #[test]
    fn legacy_adhoc_contacts_table_is_migrated_without_data_loss() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        // Simulate a database created by the earlier revision.
        db.conn
            .execute_batch(
                "CREATE TABLE contacts (id TEXT PRIMARY KEY, name TEXT NOT NULL,
                     email TEXT NOT NULL UNIQUE, notes TEXT);
                 CREATE INDEX idx_contacts_email ON contacts(email);
                 INSERT INTO contacts VALUES ('c-1', 'Jana Nová', 'jana@example.cz', NULL);
                 INSERT INTO contacts VALUES ('c-2', 'Bez adresy', '  ', 'x');",
            )
            .unwrap();

        assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), migrations::MIGRATIONS.len());
        assert!(Database::table_has_column(&db.conn, "contacts", "email_address").unwrap());
        assert!(!Database::table_exists(&db.conn, "contacts_legacy_v0").unwrap());

        let list = db.list_contacts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "c-1");
        assert_eq!(list[0].name, "Jana Nová");
        assert_eq!(list[0].email, "jana@example.cz");
        assert_eq!(list[0].notes, "");
    }

    #[test]
    fn settings_and_keybindings_round_trip() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(db.load_settings("ui").unwrap(), None);
        db.save_settings("ui", r#"{"schema_version":1,"composer.send_delay":7}"#).unwrap();
        db.save_settings("ui", r#"{"schema_version":1,"composer.send_delay":9}"#).unwrap();
        let v: serde_json::Value = serde_json::from_str(&db.load_settings("ui").unwrap().unwrap()).unwrap();
        assert_eq!(v["composer.send_delay"], 9);
        assert!(db.save_settings("ui", "[1,2]").is_err(), "only JSON objects");

        let row = KeybindingRecord {
            action_id: "msg.new".into(),
            scope: "GLOBAL".into(),
            key_combination: "Ctrl+Shift+M".into(),
            is_enabled: true,
            is_override: true,
        };
        db.replace_keybindings(std::slice::from_ref(&row)).unwrap();
        assert_eq!(db.list_keybindings().unwrap(), vec![row]);
        db.replace_keybindings(&[]).unwrap();
        assert!(db.list_keybindings().unwrap().is_empty());
    }

    #[test]
    fn portable_backup_opens_only_with_its_password() {
        let dir = std::env::temp_dir().join(format!("em-portable-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = easymail_crypto::generate_database_key();
        let mut db = Database::open(&dir.join("easymail.db"), &key).unwrap();
        db.apply_migrations(crate::migrations::MIGRATIONS).unwrap();
        db.save_settings("marker", r#"{"v":1}"#).unwrap();
        let target = dir.join("zaloha.emback");
        assert_eq!(db.export_with_passphrase(&target, "kratke").unwrap_err().message_key, "backup.weak_password");
        db.export_with_passphrase(&target, "Tajné heslo 'zálohy'").unwrap();
        assert!(target.exists() && !target.with_extension("partial").exists());
        assert!(Database::open(&target, &key).is_err(), "this computer's key does not open it");
        let mistyped = dir.join("preklep.emback");
        assert_eq!(
            Database::open_with_passphrase(&mistyped, "Tajné heslo 'zálohy'").map(|_| ()).unwrap_err().message_key,
            "backup.not_found"
        );
        assert!(!mistyped.exists(), "a mistyped path creates nothing");
        assert_eq!(
            Database::open_with_passphrase(&target, "spatne heslo").map(|_| ()).unwrap_err().message_key,
            "backup.wrong_password"
        );
        let copy = Database::open_with_passphrase(&target, "Tajné heslo 'zálohy'").unwrap();
        assert_eq!(copy.load_settings("marker").unwrap().as_deref(), Some(r#"{"v":1}"#));
        // Converted back to a key-encrypted copy (what an import does).
        let converted = dir.join("imported.db");
        copy.backup_to(&converted, &key).unwrap();
        assert_eq!(
            Database::open(&converted, &key).unwrap().load_settings("marker").unwrap().as_deref(),
            Some(r#"{"v":1}"#)
        );
        drop(copy);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unified_inbox_merges_every_account_newest_first_within_the_limit() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        for acct in ["a", "b"] {
            db.accounts()
                .create(&AccountRecord {
                    id: acct.into(),
                    provider: "x".into(),
                    display_name: acct.into(),
                    email_address: format!("{acct}@x.cz"),
                    status: "active".into(),
                    auth_method: "password".into(),
                    imap_config: "{}".into(),
                    smtp_config: "{}".into(),
                    sync_preferences: "{}".into(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .unwrap();
            for name in ["INBOX", "Archiv"] {
                db.folders()
                    .upsert(&FolderRecord {
                        id: format!("{acct}:{name}"),
                        account_id: acct.into(),
                        parent_id: None,
                        remote_name: name.into(),
                        special_use: None,
                        uidvalidity: Some(1),
                        sync_state: "synced".into(),
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    })
                    .unwrap();
            }
        }
        let add = |acct: &str, folder: &str, uid: u32| {
            db.messages()
                .upsert(&MessageRecord {
                    id: format!("{acct}:{folder}:{uid}"),
                    account_id: acct.into(),
                    folder_id: format!("{acct}:{folder}"),
                    uidvalidity: 1,
                    uid,
                    message_id: None,
                    envelope: "{}".into(),
                    date: now.clone(),
                    size: 1,
                    flags: "[]".into(),
                    body_cache_state: "none".into(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .unwrap();
        };
        for uid in [1, 4, 6] {
            add("a", "INBOX", uid);
        }
        for uid in [2, 5] {
            add("b", "INBOX", uid);
        }
        add("a", "Archiv", 99);
        let uids = |list: Vec<MessageRecord>| list.iter().map(|m| m.uid).collect::<Vec<_>>();
        assert_eq!(uids(db.messages().list_by_folder("a:INBOX", 0).unwrap()), vec![6, 4, 1], "account a only");
        assert_eq!(uids(db.messages().list_by_folder("b:INBOX", 0).unwrap()), vec![5, 2], "account b only");
        assert_eq!(uids(db.messages().list_by_folder("INBOX", 0).unwrap()), vec![6, 5, 4, 2, 1]);
        assert_eq!(uids(db.messages().list_by_folder("INBOX", 3).unwrap()), vec![6, 5, 4]);
        assert_eq!(uids(db.messages().list_by_folder("a:Archiv", 0).unwrap()), vec![99], "other folders stay separate");
    }

    #[test]
    fn renamed_folder_keeps_messages_bodies_and_search() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: "a".into(),
                provider: "x".into(),
                display_name: "A".into(),
                email_address: "a@x.cz".into(),
                status: "active".into(),
                auth_method: "password".into(),
                imap_config: "{}".into(),
                smtp_config: "{}".into(),
                sync_preferences: "{}".into(),
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .unwrap();
        for (id, name) in [("f-old", "Staré"), ("f-new", "Archiv")] {
            db.folders()
                .upsert(&FolderRecord {
                    id: id.into(),
                    account_id: "a".into(),
                    parent_id: None,
                    remote_name: name.into(),
                    special_use: None,
                    uidvalidity: None,
                    sync_state: "synced".into(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                })
                .unwrap();
        }
        db.messages()
            .upsert(&MessageRecord {
                id: "a:Mold:1".into(),
                account_id: "a".into(),
                folder_id: "f-old".into(),
                uidvalidity: 9,
                uid: 1,
                message_id: None,
                envelope: r#"{"from":"eva@x.cz","subject":"Faktura","mailbox":"Staré"}"#.into(),
                date: now.clone(),
                size: 1,
                flags: "[]".into(),
                body_cache_state: "parsed".into(),
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .unwrap();
        db.messages()
            .save_body(&MessageBodyRecord {
                message_id: "a:Mold:1".into(),
                text_content: Some("tělo zprávy".into()),
                parsing_state: "parsed".into(),
                content_hash: String::new(),
                source_metadata: "{}".into(),
                created_at: now.clone(),
            })
            .unwrap();

        let moved = db.rename_folder_cache("a", "Staré", "Archiv", |r| format!("a:Mnew:{}", r.uid)).unwrap();
        assert_eq!(moved, 1);
        let rec = db.messages().get_by_id("a:Mnew:1").unwrap().expect("moved under its new id");
        assert_eq!(rec.folder_id, "f-new");
        assert!(rec.envelope.contains("\"mailbox\":\"Archiv\""));
        assert_eq!(db.messages().get_body("a:Mnew:1").unwrap().unwrap().text_content.as_deref(), Some("tělo zprávy"));
        assert!(db.messages().get_by_id("a:Mold:1").unwrap().is_none());
        assert!(db.folders().get_by_name("a", "Staré").unwrap().is_none());
        let hits: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'tělo' AND message_id = 'a:Mnew:1';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "search index follows the move, body included");
    }

    #[test]
    fn backup_is_encrypted_verified_and_restorable() {
        let dir = tempfile::tempdir().unwrap();
        let key = generate_database_key();
        let mut db = Database::open(&dir.path().join("live.db"), &key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        db.save_contact("c-1", "Petr", "petr@example.cz", "").unwrap();

        let backup = dir.path().join("zaloha.db");
        let counts = db.backup_to(&backup, &key).unwrap();
        assert!(counts.contains(&("contacts".to_string(), 1)));

        // Restore test: the copy opens only with the key and holds the data.
        let restored = Database::open(&backup, &key).unwrap();
        assert_eq!(restored.list_contacts().unwrap().len(), 1);
        assert!(Database::open(&backup, &generate_database_key()).is_err(), "backup is encrypted");
        let raw = std::fs::read(&backup).unwrap();
        assert!(!raw.windows(15).any(|w| w == b"petr@example.cz"), "no plaintext in the backup file");

        // Never overwrites an existing file.
        assert_eq!(db.backup_to(&backup, &key).unwrap_err().message_key, "backup.target_exists");
        db.integrity_check().unwrap();
    }

    #[test]
    fn contacts_persist_across_reopen_of_encrypted_file_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("easymail-test.db");
        let key = generate_database_key();
        {
            let mut db = Database::open(&path, &key).unwrap();
            assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), migrations::MIGRATIONS.len());
            db.save_contact("c-1", "Petr", "petr@example.cz", "").unwrap();
        }
        let mut db = Database::open(&path, &key).unwrap();
        assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), 0);
        let list = db.list_contacts().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].email, "petr@example.cz");
        assert!(db.delete_contact("PETR@example.cz").unwrap());
        assert!(db.list_contacts().unwrap().is_empty());
    }

    #[test]
    fn legacy_passwords_are_exposed_once_then_removed_by_migration_0003() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        // Bring the schema to the state of earlier revisions (0001 + 0002).
        db.apply_migrations(&migrations::MIGRATIONS[..2]).unwrap();
        db.conn
            .execute_batch(
                "CREATE TABLE account_passwords (account_id TEXT PRIMARY KEY, email TEXT,
                     password TEXT NOT NULL);
                 CREATE INDEX idx_account_passwords_email ON account_passwords(email);",
            )
            .unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        for (id, email, pwd) in
            [("acc:a@x.cz", "a@x.cz", "col-pw"), ("acc:b@x.cz", "B@x.cz", ""), ("acc:c@x.cz", "c@x.cz", "")]
        {
            db.conn
                .execute(
                    "INSERT INTO accounts (id, provider, display_name, email_address, status,
                         auth_method, imap_config, smtp_config, sync_preferences, password,
                         created_at, updated_at)
                     VALUES (?1, 'custom', ?2, ?2, 'active', 'password', '{}', '{}', '{}', ?3, ?4, ?4);",
                    params![id, email, pwd, now],
                )
                .unwrap();
        }
        db.conn
            .execute_batch(
                "INSERT INTO account_passwords VALUES ('acc:a@x.cz', 'a@x.cz', 'table-pw-a');
                 INSERT INTO account_passwords VALUES ('b@x.cz', 'b@x.cz', 'table-pw-b');",
            )
            .unwrap();

        let legacy = db.legacy_account_passwords().unwrap();
        let found: Vec<(&str, &str)> = legacy.iter().map(|l| (l.account_id.as_str(), l.password.as_str())).collect();
        // Column wins over table; table matched by email; account c has none.
        assert_eq!(found, vec![("acc:a@x.cz", "col-pw"), ("acc:b@x.cz", "table-pw-b")]);
        assert!(!format!("{:?}", legacy[0]).contains("col-pw"), "Debug must redact");

        assert_eq!(
            db.apply_migrations(migrations::MIGRATIONS).unwrap(),
            migrations::MIGRATIONS.len() - 2,
            "all after 0002"
        );
        assert!(!Database::table_has_column(&db.conn, "accounts", "password").unwrap());
        assert!(!Database::table_exists(&db.conn, "account_passwords").unwrap());
        assert!(db.legacy_account_passwords().unwrap().is_empty());
        assert_eq!(db.accounts().list().unwrap().len(), 3);
        db.vacuum().unwrap();
    }

    #[test]
    fn reopening_migrated_database_does_not_recreate_password_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("easymail-test.db");
        let key = generate_database_key();
        {
            let mut db = Database::open(&path, &key).unwrap();
            db.apply_migrations(migrations::MIGRATIONS).unwrap();
        }
        let db = Database::open(&path, &key).unwrap();
        assert!(!Database::table_has_column(&db.conn, "accounts", "password").unwrap());
        assert!(!Database::table_exists(&db.conn, "account_passwords").unwrap());
    }

    #[test]
    fn account_deduplication_and_delete_account() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        let acc1 = AccountRecord {
            id: "a-1".to_string(),
            provider: "seznam".to_string(),
            display_name: "Original".to_string(),
            email_address: "duplicate@example.com".to_string(),
            status: "active".to_string(),
            auth_method: "password".to_string(),
            imap_config: "{}".to_string(),
            smtp_config: "{}".to_string(),
            sync_preferences: "{}".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let acc2 = AccountRecord {
            id: "a-2".to_string(),
            provider: "seznam".to_string(),
            display_name: "Duplicate".to_string(),
            email_address: "DUPLICATE@example.com".to_string(),
            status: "active".to_string(),
            auth_method: "password".to_string(),
            imap_config: "{}".to_string(),
            smtp_config: "{}".to_string(),
            sync_preferences: "{}".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };

        db.accounts().create(&acc1).unwrap();
        db.accounts().create(&acc2).unwrap();
        assert_eq!(db.accounts().list().unwrap().len(), 2);

        let removed = db.deduplicate_accounts().unwrap();
        assert_eq!(removed, 1);
        let remaining = db.accounts().list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, "a-1");

        // Delete account completely
        db.delete_account("a-1").unwrap();
        assert!(db.accounts().list().unwrap().is_empty());
    }

    #[test]
    fn draft_repository_save_and_revision_increment() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        let acct = AccountRecord {
            id: "a-1".to_string(),
            provider: "seznam".to_string(),
            display_name: "T".to_string(),
            email_address: "t@seznam.cz".to_string(),
            status: "active".to_string(),
            auth_method: "password".to_string(),
            imap_config: "{}".to_string(),
            smtp_config: "{}".to_string(),
            sync_preferences: "{}".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        db.accounts().create(&acct).unwrap();

        let draft = DraftRecord {
            id: "d-1".to_string(),
            account_id: "a-1".to_string(),
            revision: 1,
            to_addresses: r#"["prijemce@example.cz"]"#.to_string(),
            cc_addresses: "[]".to_string(),
            bcc_addresses: "[]".to_string(),
            subject: "Predmet konceptu".to_string(),
            body_plain: "Draft content 1".to_string(),
            body_html: None,
            in_reply_to: None,
            references_header: None,
            attachments_json: "[]".to_string(),
            autosave_at: now.clone(),
            remote_sync_state: "local".to_string(),
            updated_at: now.clone(),
        };

        db.drafts().save(&draft).unwrap();
        let fetched = db.drafts().get_by_id("d-1").unwrap().unwrap();
        assert_eq!(fetched.revision, 1);
        assert_eq!(fetched.body_plain, "Draft content 1");
        assert_eq!(fetched.subject, "Predmet konceptu");

        // Second save updates content and increments revision
        let mut draft_rev2 = draft.clone();
        draft_rev2.body_plain = "Draft content 2".to_string();
        db.drafts().save(&draft_rev2).unwrap();

        let fetched_rev2 = db.drafts().get_by_id("d-1").unwrap().unwrap();
        assert_eq!(fetched_rev2.revision, 2);
        assert_eq!(fetched_rev2.body_plain, "Draft content 2");
    }

    #[test]
    fn outbox_repository_enqueue_and_state_updates() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        let now = chrono::Utc::now().to_rfc3339();
        let acct = AccountRecord {
            id: "a-1".to_string(),
            provider: "seznam".to_string(),
            display_name: "T".to_string(),
            email_address: "t@seznam.cz".to_string(),
            status: "active".to_string(),
            auth_method: "password".to_string(),
            imap_config: "{}".to_string(),
            smtp_config: "{}".to_string(),
            sync_preferences: "{}".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        db.accounts().create(&acct).unwrap();

        let record = OutboxRecord {
            id: "ob-1".to_string(),
            account_id: "a-1".to_string(),
            serialized_message: b"Raw RFC 5322 bytes".to_vec(),
            state: "QUEUED".to_string(),
            attempt_count: 0,
            next_retry_at: None,
            idempotency_key: "idem-1".to_string(),
            last_error: None,
            created_at: now.clone(),
            updated_at: now.clone(),
            envelope: r#"{"recipients":["skryta@example.cz"]}"#.to_string(),
        };

        db.outbox().enqueue(&record).unwrap();
        assert!(db.outbox().enqueue(&record).is_err(), "a message is never queued twice");
        let pending = db.outbox().list_pending().unwrap();
        assert_eq!(pending.len(), 1);

        // Update to DELIVERY_UNKNOWN
        db.outbox()
            .update_state("ob-1", easymail_core::OutboxState::DeliveryUnknown, Some("Timeout after DATA"), 1, None)
            .unwrap();

        let updated = db.outbox().get_by_id("ob-1").unwrap().unwrap();
        assert_eq!(updated.state, "DELIVERY_UNKNOWN");
        assert_eq!(updated.attempt_count, 1);
        assert_eq!(updated.last_error, Some("Timeout after DATA".to_string()));

        // DELIVERY_UNKNOWN is excluded from list_pending
        let pending_after = db.outbox().list_pending().unwrap();
        assert!(pending_after.is_empty());
    }

    fn insert_msg(db: &Database, account: &str, folder: &str, key: &str, uidvalidity: u32, uid: u32) {
        let now = chrono::Utc::now().to_rfc3339();
        db.messages()
            .upsert(&MessageRecord {
                id: format!("{account}:{key}:{uid}"),
                account_id: account.to_string(),
                folder_id: folder.to_string(),
                uidvalidity,
                uid,
                message_id: None,
                envelope: "{}".to_string(),
                date: now.clone(),
                size: 1,
                flags: "[]".to_string(),
                body_cache_state: "headers_only".to_string(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
    }

    fn sync_db() -> Database {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        for id in ["acc:a@x.cz", "acc:b@x.cz"] {
            let now = chrono::Utc::now().to_rfc3339();
            db.accounts()
                .create(&AccountRecord {
                    id: id.to_string(),
                    provider: "custom".to_string(),
                    display_name: id.to_string(),
                    email_address: id.trim_start_matches("acc:").to_string(),
                    status: "active".to_string(),
                    auth_method: "password".to_string(),
                    imap_config: "{}".to_string(),
                    smtp_config: "{}".to_string(),
                    sync_preferences: "{}".to_string(),
                    created_at: now.clone(),
                    updated_at: now,
                })
                .unwrap();
            // Foreign keys are enforced: messages need existing folder rows.
            for folder in ["INBOX", "Sent"] {
                let now = chrono::Utc::now().to_rfc3339();
                db.folders()
                    .upsert(&FolderRecord {
                        id: format!("{id}:{folder}"),
                        account_id: id.to_string(),
                        parent_id: None,
                        remote_name: folder.to_string(),
                        special_use: None,
                        uidvalidity: None,
                        sync_state: "synced".to_string(),
                        created_at: now.clone(),
                        updated_at: now,
                    })
                    .unwrap();
            }
        }
        db
    }

    #[test]
    fn foreign_keys_are_enforced_for_messages() {
        let db = sync_db();
        let fk: i64 = db.conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0)).unwrap();
        assert_eq!(fk, 1);
        let now = chrono::Utc::now().to_rfc3339();
        let bad = MessageRecord {
            id: "x".into(),
            account_id: "acc:a@x.cz".into(),
            folder_id: "INBOX".into(),
            uidvalidity: 1,
            uid: 1,
            message_id: None,
            envelope: "{}".into(),
            date: now.clone(),
            size: 1,
            flags: "[]".into(),
            body_cache_state: "h".into(),
            created_at: now.clone(),
            updated_at: now,
        };
        assert!(db.messages().upsert(&bad).is_err(), "a folder id without a folder row is rejected");
    }

    #[test]
    fn known_folder_state_is_per_account_and_folder() {
        let db = sync_db();
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:INBOX", "INBOX", 5, 1);
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:INBOX", "INBOX", 5, 2);
        insert_msg(&db, "acc:b@x.cz", "acc:b@x.cz:INBOX", "INBOX", 9, 1);
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:Sent", "SENT", 77, 40);

        let (uv, mut uids) = db.messages().known_folder_state("acc:a@x.cz", "INBOX").unwrap().unwrap();
        uids.sort();
        assert_eq!((uv, uids), (5, vec![1, 2]));
        let (uv, uids) = db.messages().known_folder_state("acc:a@x.cz", "acc:a@x.cz:Sent").unwrap().unwrap();
        assert_eq!((uv, uids), (77, vec![40]));
        let (uv, uids) = db.messages().known_folder_state("acc:b@x.cz", "INBOX").unwrap().unwrap();
        assert_eq!((uv, uids), (9, vec![1]));
        assert!(db.messages().known_folder_state("acc:b@x.cz", "acc:b@x.cz:Sent").unwrap().is_none());
    }

    #[test]
    fn uidvalidity_change_removes_only_that_folders_stale_headers() {
        let db = sync_db();
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:INBOX", "INBOX", 5, 1);
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:Sent", "SENT", 77, 40);
        insert_msg(&db, "acc:b@x.cz", "acc:b@x.cz:INBOX", "INBOX", 5, 1);

        assert_eq!(db.messages().delete_stale_uidvalidity("acc:a@x.cz", "INBOX", 6).unwrap(), 1);
        assert!(db.messages().known_folder_state("acc:a@x.cz", "INBOX").unwrap().is_none());
        assert!(db.messages().known_folder_state("acc:a@x.cz", "acc:a@x.cz:Sent").unwrap().is_some());
        assert!(db.messages().known_folder_state("acc:b@x.cz", "INBOX").unwrap().is_some());
        assert_eq!(db.messages().delete_stale_uidvalidity("acc:a@x.cz", "acc:a@x.cz:Sent", 77).unwrap(), 0);
    }

    #[test]
    fn inbox_listing_and_uid_queries_work_on_the_local_cache() {
        let db = sync_db();
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:INBOX", "INBOX", 5, 1);
        insert_msg(&db, "acc:a@x.cz", "acc:a@x.cz:INBOX", "INBOX", 5, 2);
        for fid in ["INBOX", "acc:a@x.cz:INBOX", "Doručená pošta"] {
            assert_eq!(db.messages().list_by_folder(fid, 0).unwrap().len(), 2, "listing {fid}");
            assert_eq!(db.messages().list_by_folder(fid, 1).unwrap().len(), 1, "limit {fid}");
        }
        let mut uids = db.messages().get_all_uids("acc:a@x.cz", "INBOX").unwrap();
        uids.sort();
        assert_eq!(uids, vec![1, 2]);
        assert_eq!(db.messages().list_existing_uids("INBOX").unwrap().len(), 2);
    }
}
