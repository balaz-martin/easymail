//! EasyMail storage — repository layer over SQLCipher/SQLite (specification §3.1, §4, §5).
//!
//! Handles encrypted database connection, verification of cipher and FTS5,
//! transactional schema migration execution, and account persistence.

#![deny(unsafe_code)]

pub mod account_repository;
pub mod folder_repository;
pub mod message_repository;
pub mod migrations;

pub use account_repository::{AccountRecord, AccountRepository};
pub use folder_repository::{FolderRecord, FolderRepository};
pub use message_repository::{MessageRecord, MessageRepository};

use easymail_core::{CoreError, CoreResult, ErrorCode};
use migrations::{
    plan_migrations, Migration, INSERT_MIGRATION_RECORD_SQL,
    SCHEMA_MIGRATIONS_DDL, SELECT_APPLIED_VERSIONS_SQL,
};
use rusqlite::{params, Connection, OpenFlags};
use std::path::Path;

/// Key length expected for database encryption (256 bits).
pub const DATABASE_KEY_LEN: usize = 32;

/// A wrapper around an encrypted SQLCipher SQLite connection.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Open or create an encrypted database at the given path with the provided key.
    ///
    /// Executes PRAGMA key, checks encryption integrity, and verifies FTS5 support.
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
        assert_eq!(applied, 1);

        let versions = db.get_applied_versions().unwrap();
        assert_eq!(versions, vec![1]);

        let reapplied = db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(reapplied, 0);
    }

    #[test]
    fn fts5_triggers_and_search_work_in_messages_fts() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        // 1. Insert account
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

        // 2. Insert folder
        let folder = FolderRecord {
            id: "f-1".to_string(),
            account_id: "a-1".to_string(),
            parent_id: None,
            remote_name: "INBOX".to_string(),
            special_use: Some("\\Inbox".to_string()),
            uidvalidity: Some(12345),
            sync_state: "synced".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        db.folders().upsert(&folder).unwrap();

        // 3. Insert message
        let envelope = serde_json::json!({
            "sender": "kolega@firma.cz",
            "subject": "Dulezita schuzka zitra",
        });
        let msg = MessageRecord {
            id: "m-1".to_string(),
            account_id: "a-1".to_string(),
            folder_id: "f-1".to_string(),
            uidvalidity: 12345,
            uid: 42,
            message_id: Some("<msg-42@firma.cz>".to_string()),
            envelope: envelope.to_string(),
            date: "2026-03-30T10:00:00Z".to_string(),
            size: 2048,
            flags: r#"["\\Seen"]"#.to_string(),
            body_cache_state: "none".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        db.messages().upsert(&msg).unwrap();

        // 4. Verify FTS5 indexed the message subject
        let found = db.messages().search_fts("Dulezita", 10).unwrap();
        assert_eq!(found, vec!["m-1".to_string()]);

        let not_found = db.messages().search_fts("Nenalezeno", 10).unwrap();
        assert!(not_found.is_empty());
    }
}
