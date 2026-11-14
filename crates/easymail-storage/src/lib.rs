//! EasyMail storage — repository layer over SQLCipher/SQLite (specification §3.1, §4, §5).
//!
//! Handles encrypted database connection, verification of cipher and FTS5,
//! transactional schema migration execution, and account persistence.

#![deny(unsafe_code)]

pub mod account_repository;
pub mod migrations;

pub use account_repository::{AccountRecord, AccountRepository};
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
        // Verification 1: Reading cipher version proves SQLCipher is linked and active.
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

        // Verification 2: Check FTS5 support using a temporary FTS5 table.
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

    /// Access the underlying connection reference (for internal storage operations).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Return an account repository handle bound to this database connection.
    pub fn accounts(&self) -> AccountRepository<'_> {
        AccountRepository::new(&self.conn)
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

        // Second run must apply 0 migrations
        let reapplied = db.apply_migrations(migrations::MIGRATIONS).unwrap();
        assert_eq!(reapplied, 0);
    }

    #[test]
    fn open_with_wrong_key_fails_or_corrupts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("encrypted.db");

        let key1 = generate_database_key();
        let key2 = generate_database_key();

        {
            let mut db = Database::open(&db_path, &key1).unwrap();
            db.apply_migrations(migrations::MIGRATIONS).unwrap();
        }

        // Reopening with incorrect key must fail verification
        let db2 = Database::open(&db_path, &key2);
        assert!(db2.is_err() || db2.unwrap().verify_encryption_and_fts5().is_err());
    }

    #[test]
    fn core_tables_created_by_migration_0001() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        for table in [
            "accounts",
            "folders",
            "messages",
            "message_bodies",
            "attachments",
            "drafts",
            "outbox",
            "contacts",
            "keybindings",
            "rules",
            "sync_state",
            "schema_migrations",
        ] {
            let count: i64 = db
                .connection()
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1;",
                    params![table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "Table {table} must exist after migration 1");
        }
    }
}
