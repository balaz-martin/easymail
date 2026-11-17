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

pub use account_repository::{AccountRecord, AccountRepository};
pub use draft_repository::{DraftRecord, DraftRepository};
pub use folder_repository::{FolderRecord, FolderRepository};
pub use message_repository::{MessageBodyRecord, MessageRecord, MessageRepository};
pub use outbox_repository::{OutboxRecord, OutboxRepository};

use easymail_core::{CoreError, CoreResult, ErrorCode};
use migrations::{
    plan_migrations, Migration, INSERT_MIGRATION_RECORD_SQL,
    SCHEMA_MIGRATIONS_DDL, SELECT_APPLIED_VERSIONS_SQL,
};
use rusqlite::{params, Connection, OpenFlags};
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

/// A wrapper around an encrypted SQLCipher SQLite connection.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Open or create an encrypted database at the given path with the provided key.
    ///
    /// Executes PRAGMA key, sets WAL pragmas, checks encryption integrity, and verifies FTS5 support.
    pub fn open(path: &Path, key: &[u8; DATABASE_KEY_LEN]) -> CoreResult<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.open_failed"))?;

        let db = Self { conn };
        db.apply_key(key)?;
        db.configure_performance_pragmas()?;
        db.verify_encryption_and_fts5()?;
        db.init_schema_migrations_table()?;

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
        let cipher_version: Result<String, _> =
            self.conn.query_row("PRAGMA cipher_version;", [], |row| row.get(0));

        match cipher_version {
            Ok(v) if !v.trim().is_empty() => (),
            _ => {
                return Err(CoreError::new_code(
                    ErrorCode::StorageCorrupt,
                    "storage.sqlcipher_required",
                ));
            }
        }

        let fts5_check = self.conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS temp._fts5_check USING fts5(content);
             DROP TABLE temp._fts5_check;",
        );

        if fts5_check.is_err() {
            return Err(CoreError::new_code(
                ErrorCode::StorageCorrupt,
                "storage.fts5_unavailable",
            ));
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
                params![
                    clean_id,
                    clean_email,
                    clean_name,
                    clean_notes,
                    chrono::Utc::now().to_rfc3339()
                ],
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
            .execute(
                "DELETE FROM contacts WHERE id = ?1 OR lower(email_address) = ?2;",
                params![trimmed, lower],
            )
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
        for r in rows {
            if let Ok(c) = r {
                list.push(c);
            }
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
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;

        let mut out = Vec::new();
        for row in rows {
            let (account_id, email_address, pwd) = row
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.query_failed"))?;
            if let Some(password) = pwd.filter(|p| !p.trim().is_empty()) {
                out.push(LegacyAccountPassword {
                    account_id,
                    email_address,
                    password: password.trim().to_string(),
                });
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

    /// Search messages by fulltext or LIKE queries across subject, sender and body content.
    pub fn search_messages(
        &self,
        query: &str,
        folder_id: Option<&str>,
        limit: usize,
    ) -> CoreResult<Vec<MessageRecord>> {
        let q_trimmed = query.trim();
        if q_trimmed.is_empty() {
            let fid = folder_id.unwrap_or("INBOX");
            return self.messages().list_by_folder(fid, limit);
        }

        let like_pattern = format!("%{}%", q_trimmed);
        let folder_filter = folder_id.unwrap_or("");

        let sql = if folder_filter.is_empty() {
            "SELECT m.id, m.account_id, m.folder_id, m.uidvalidity, m.uid, m.message_id,
                    m.envelope, m.date, m.size, m.flags, m.body_cache_state, m.created_at, m.updated_at
             FROM messages m
             LEFT JOIN message_bodies b ON m.id = b.message_id
             WHERE m.envelope LIKE ?1 OR b.text_content LIKE ?1
             ORDER BY m.uid DESC LIMIT ?2;"
        } else {
            "SELECT m.id, m.account_id, m.folder_id, m.uidvalidity, m.uid, m.message_id,
                    m.envelope, m.date, m.size, m.flags, m.body_cache_state, m.created_at, m.updated_at
             FROM messages m
             LEFT JOIN message_bodies b ON m.id = b.message_id
             WHERE m.folder_id = ?3 AND (m.envelope LIKE ?1 OR b.text_content LIKE ?1)
             ORDER BY m.uid DESC LIMIT ?2;"
        };

        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "search.prepare_failed"))?;

        let map_row = |row: &rusqlite::Row| {
            Ok(MessageRecord {
                id: row.get(0)?,
                account_id: row.get(1)?,
                folder_id: row.get(2)?,
                uidvalidity: row.get(3)?,
                uid: row.get(4)?,
                message_id: row.get(5)?,
                envelope: row.get(6)?,
                date: row.get(7)?,
                size: row.get(8)?,
                flags: row.get(9)?,
                body_cache_state: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        };

        let rows: Result<Vec<MessageRecord>, _> = if folder_filter.is_empty() {
            stmt.query_map(params![like_pattern, limit as i64], map_row)
                .and_then(|mapped| mapped.collect())
        } else {
            stmt.query_map(params![like_pattern, limit as i64, folder_filter], map_row)
                .and_then(|mapped| mapped.collect())
        };

        rows.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "search.exec_failed"))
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
            let v = version.map_err(|_| {
                CoreError::new_code(ErrorCode::StorageCorrupt, "storage.invalid_version_record")
            })?;
            versions.push(v);
        }
        Ok(versions)
    }

    /// Run pending migrations transactionally (§5.6).
    pub fn apply_migrations(&mut self, registry: &[Migration]) -> CoreResult<usize> {
        let applied = self.get_applied_versions()?;
        let plan = plan_migrations(registry, &applied).map_err(|_| {
            CoreError::new_code(ErrorCode::MigrationFailed, "storage.invalid_migration_plan")
        })?;

        if plan.is_empty() {
            return Ok(0);
        }

        let applied_count = plan.len();
        let tx = self
            .conn
            .transaction()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.tx_failed"))?;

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
            .map_err(|_| {
                CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed")
            })?;
        }

        for migration in plan {
            tx.execute_batch(migration.up).map_err(|_| {
                CoreError::new_code(ErrorCode::MigrationFailed, "storage.migration_exec_failed")
            })?;

            let now = chrono::Utc::now().to_rfc3339();
            tx.execute(
                INSERT_MIGRATION_RECORD_SQL,
                params![migration.version, migration.id, now],
            )
            .map_err(|_| {
                CoreError::new_code(ErrorCode::MigrationFailed, "storage.migration_record_failed")
            })?;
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
            .map_err(|_| {
                CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed")
            })?;
            tx.execute_batch("DROP TABLE contacts_legacy_v0;").map_err(|_| {
                CoreError::new_code(ErrorCode::MigrationFailed, "storage.legacy_contacts_failed")
            })?;
        }

        tx.commit()
            .map_err(|_| CoreError::new_code(ErrorCode::MigrationFailed, "storage.commit_failed"))?;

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

        tx.commit()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.commit_failed"))?;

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
        assert_eq!(applied, 3);

        let versions = db.get_applied_versions().unwrap();
        assert_eq!(versions, vec![1, 2, 3]);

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

        assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), 3);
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
    fn contacts_persist_across_reopen_of_encrypted_file_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("easymail-test.db");
        let key = generate_database_key();
        {
            let mut db = Database::open(&path, &key).unwrap();
            assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), 3);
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
        for (id, email, pwd) in [
            ("acc:a@x.cz", "a@x.cz", "col-pw"),
            ("acc:b@x.cz", "B@x.cz", ""),
            ("acc:c@x.cz", "c@x.cz", ""),
        ] {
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
        let found: Vec<(&str, &str)> = legacy
            .iter()
            .map(|l| (l.account_id.as_str(), l.password.as_str()))
            .collect();
        // Column wins over table; table matched by email; account c has none.
        assert_eq!(found, vec![("acc:a@x.cz", "col-pw"), ("acc:b@x.cz", "table-pw-b")]);
        assert!(!format!("{:?}", legacy[0]).contains("col-pw"), "Debug must redact");

        assert_eq!(db.apply_migrations(migrations::MIGRATIONS).unwrap(), 1);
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
        };

        db.outbox().enqueue(&record).unwrap();
        let pending = db.outbox().list_pending().unwrap();
        assert_eq!(pending.len(), 1);

        // Update to DELIVERY_UNKNOWN
        db.outbox()
            .update_state(
                "ob-1",
                easymail_core::OutboxState::DeliveryUnknown,
                Some("Timeout after DATA"),
                1,
                None,
            )
            .unwrap();

        let updated = db.outbox().get_by_id("ob-1").unwrap().unwrap();
        assert_eq!(updated.state, "DELIVERY_UNKNOWN");
        assert_eq!(updated.attempt_count, 1);
        assert_eq!(updated.last_error, Some("Timeout after DATA".to_string()));

        // DELIVERY_UNKNOWN is excluded from list_pending
        let pending_after = db.outbox().list_pending().unwrap();
        assert!(pending_after.is_empty());
    }
}
