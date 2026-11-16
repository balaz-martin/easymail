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
        db.init_account_passwords_table()?;
        db.ensure_account_password_column()?;
        db.init_contacts_table()?;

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
        db.init_account_passwords_table()?;
        db.ensure_account_password_column()?;
        db.init_contacts_table()?;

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

    /// Ensure the `account_passwords` table exists for reliable persistence across restarts.
    pub fn init_account_passwords_table(&self) -> CoreResult<()> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS account_passwords (
                    account_id TEXT PRIMARY KEY,
                    email TEXT,
                    password TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_account_passwords_email ON account_passwords(email);",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.passwords_init_failed"))
    }

    /// Ensure the `contacts` table exists for storing address book records.
    pub fn init_contacts_table(&self) -> CoreResult<()> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS contacts (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    email TEXT NOT NULL UNIQUE,
                    notes TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_contacts_email ON contacts(email);",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.contacts_init_failed"))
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
                "INSERT INTO contacts (id, name, email, notes)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(email) DO UPDATE SET
                     name = excluded.name,
                     notes = excluded.notes;",
                params![clean_id, clean_name, clean_email, clean_notes],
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
                "DELETE FROM contacts WHERE id = ?1 OR email = ?1 OR email = ?2;",
                params![trimmed, lower],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "contact.delete_failed"))?;

        Ok(count > 0)
    }

    /// List all contacts stored in the database.
    pub fn list_contacts(&self) -> CoreResult<Vec<StoredContact>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, email, notes FROM contacts ORDER BY name ASC, email ASC;")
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

    /// Ensure the `password` column is present in `accounts` table.
    pub fn ensure_account_password_column(&self) -> CoreResult<()> {
        let has_pwd = {
            let mut stmt = match self.conn.prepare("PRAGMA table_info(accounts);") {
                Ok(s) => s,
                Err(_) => return Ok(()),
            };
            let rows = stmt.query_map([], |row| row.get::<_, String>(1));
            let mut found = false;
            if let Ok(iter) = rows {
                for col in iter.flatten() {
                    if col.eq_ignore_ascii_case("password") {
                        found = true;
                        break;
                    }
                }
            }
            found
        };

        if !has_pwd {
            let _ = self.conn.execute_batch("ALTER TABLE accounts ADD COLUMN password TEXT NOT NULL DEFAULT '';");
        }
        Ok(())
    }

    /// Save password associated with an account ID and optional email address.
    /// Inserts or replaces in both `account_passwords` and `accounts` tables.
    pub fn save_password(&self, key: &str, email: &str, password: &str) -> CoreResult<()> {
        let trimmed_key = key.trim();
        let trimmed_email = email.trim();
        let trimmed_pwd = password.trim();

        if trimmed_pwd.is_empty() {
            return Ok(());
        }

        let email_lower = if trimmed_email.is_empty() {
            trimmed_key.to_ascii_lowercase()
        } else {
            trimmed_email.to_ascii_lowercase()
        };

        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.tx_failed"))?;

        if !trimmed_key.is_empty() {
            tx.execute(
                "INSERT INTO account_passwords (account_id, email, password)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(account_id) DO UPDATE SET
                     email = excluded.email,
                     password = excluded.password;",
                params![trimmed_key, email_lower, trimmed_pwd],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.save_password_failed"))?;

            let _ = tx.execute(
                "UPDATE accounts SET password = ?1 WHERE id = ?2 OR email_address = ?3;",
                params![trimmed_pwd, trimmed_key, email_lower],
            );
        }

        if !email_lower.is_empty() && email_lower != trimmed_key {
            tx.execute(
                "INSERT INTO account_passwords (account_id, email, password)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(account_id) DO UPDATE SET
                     email = excluded.email,
                     password = excluded.password;",
                params![email_lower, email_lower, trimmed_pwd],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.save_password_failed"))?;
        }

        tx.commit()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "storage.commit_failed"))?;

        Ok(())
    }

    /// Retrieve password by account ID or email address.
    pub fn get_password(&self, key_or_email: &str) -> Option<String> {
        let trimmed = key_or_email.trim();
        if trimmed.is_empty() {
            return None;
        }

        let lower = trimmed.to_ascii_lowercase();

        // 1. Check account_passwords
        let query_res: Result<String, _> = self.conn.query_row(
            "SELECT password FROM account_passwords WHERE account_id = ?1 OR email = ?1 OR account_id = ?2 OR email = ?2 LIMIT 1;",
            params![trimmed, lower],
            |row| row.get(0),
        );

        if let Ok(pwd) = query_res {
            if !pwd.trim().is_empty() {
                return Some(pwd);
            }
        }

        // 2. Check accounts table password column
        let acc_res: Result<String, _> = self.conn.query_row(
            "SELECT password FROM accounts WHERE id = ?1 OR email_address = ?1 OR id = ?2 OR email_address = ?2 LIMIT 1;",
            params![trimmed, lower],
            |row| row.get(0),
        );

        match acc_res {
            Ok(pwd) if !pwd.trim().is_empty() => Some(pwd),
            _ => None,
        }
    }

    /// Delete password entry for an account ID and/or email address.
    pub fn delete_password(&self, key_or_email: &str) -> CoreResult<()> {
        let trimmed = key_or_email.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let lower = trimmed.to_ascii_lowercase();
        let _ = self.conn.execute(
            "DELETE FROM account_passwords WHERE account_id = ?1 OR email = ?1 OR account_id = ?2 OR email = ?2;",
            params![trimmed, lower],
        );
        let _ = self.conn.execute(
            "UPDATE accounts SET password = '' WHERE id = ?1 OR email_address = ?1 OR id = ?2 OR email_address = ?2;",
            params![trimmed, lower],
        );
        Ok(())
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

    /// Delete an account and all its associated data (messages, bodies, folders, drafts, outbox, passwords) completely.
    pub fn delete_account(&self, account_id: &str) -> CoreResult<()> {
        let trimmed_id = account_id.trim();
        if trimmed_id.is_empty() {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }

        let email_addr: Option<String> = self.conn.query_row(
            "SELECT email_address FROM accounts WHERE id = ?1 LIMIT 1;",
            params![trimmed_id],
            |row| row.get(0),
        ).ok();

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

        // Delete account passwords
        let _ = tx.execute("DELETE FROM account_passwords WHERE account_id = ?1;", params![trimmed_id]);
        if let Some(ref email) = email_addr {
            let email_lower = email.trim().to_ascii_lowercase();
            let _ = tx.execute("DELETE FROM account_passwords WHERE email = ?1 OR account_id = ?1;", params![email_lower]);
        }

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
        assert_eq!(applied, 2);

        let versions = db.get_applied_versions().unwrap();
        assert_eq!(versions, vec![1, 2]);

        let reapplied = db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(reapplied, 0);
    }

    #[test]
    fn test_contacts_crud_operations() {
        let key = generate_database_key();
        let db = Database::open_in_memory(&key).unwrap();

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
    fn test_password_storage_persistence() {
        let key = generate_database_key();
        let db = Database::open_in_memory(&key).unwrap();

        db.save_password("acc:user@test.cz", "user@test.cz", "Heslo123").unwrap();

        // Retrieval by account_id
        assert_eq!(db.get_password("acc:user@test.cz").as_deref(), Some("Heslo123"));
        // Retrieval by email
        assert_eq!(db.get_password("user@test.cz").as_deref(), Some("Heslo123"));
        // Case-insensitive retrieval
        assert_eq!(db.get_password("USER@TEST.CZ").as_deref(), Some("Heslo123"));

        // Deletion
        db.delete_password("user@test.cz").unwrap();
        assert_eq!(db.get_password("user@test.cz"), None);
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
            password: "p1".to_string(),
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
            password: "p2".to_string(),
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
            password: "".to_string(),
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
            password: "".to_string(),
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
