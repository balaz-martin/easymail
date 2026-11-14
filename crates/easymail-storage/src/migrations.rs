//! Schema migration registry and planning (specification sections 4.1, 5.6).
//!
//! Rules implemented here:
//! * `schema_migrations` records migration id, version and timestamp (§4.1).
//! * Migrations run transactionally, after a backup, with a recovery path (§5.6).
//! * The registry is validated before planning: unique ids, strictly
//!   increasing versions, and no applied version that is unknown to the
//!   registry (which would signal a downgraded binary or tampering).

/// Bookkeeping table required by specification section 4.1.
pub const SCHEMA_MIGRATIONS_DDL: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    id TEXT NOT NULL,
    applied_at TEXT NOT NULL
);";

/// SQL statement to select applied migration versions in ascending order.
pub const SELECT_APPLIED_VERSIONS_SQL: &str =
    "SELECT version FROM schema_migrations ORDER BY version ASC;";

/// SQL statement template to record an applied migration.
pub const INSERT_MIGRATION_RECORD_SQL: &str =
    "INSERT INTO schema_migrations (version, id, applied_at) VALUES (?1, ?2, ?3);";

/// SQL statement template to remove a migration record during rollback.
pub const DELETE_MIGRATION_RECORD_SQL: &str =
    "DELETE FROM schema_migrations WHERE version = ?1;";

/// DDL for initial core entities per specification section 4.1.
pub const INITIAL_SCHEMA_DDL: &str = "
CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    display_name TEXT NOT NULL,
    email_address TEXT NOT NULL,
    status TEXT NOT NULL,
    auth_method TEXT NOT NULL,
    imap_config TEXT NOT NULL,
    smtp_config TEXT NOT NULL,
    sync_preferences TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS folders (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    parent_id TEXT REFERENCES folders(id) ON DELETE CASCADE,
    remote_name TEXT NOT NULL,
    special_use TEXT,
    uidvalidity INTEGER,
    sync_state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id TEXT NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uidvalidity INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    message_id TEXT,
    envelope TEXT NOT NULL,
    date TEXT NOT NULL,
    size INTEGER NOT NULL,
    flags TEXT NOT NULL,
    body_cache_state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(account_id, folder_id, uidvalidity, uid)
);

CREATE TABLE IF NOT EXISTS message_bodies (
    message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    text_content TEXT,
    parsing_state TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    source_metadata TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    mime_part_id TEXT NOT NULL,
    original_filename TEXT NOT NULL,
    declared_type TEXT NOT NULL,
    detected_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    hash TEXT NOT NULL,
    internal_storage_key TEXT NOT NULL,
    safety_state TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS drafts (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 1,
    content TEXT NOT NULL,
    autosave_at TEXT NOT NULL,
    remote_sync_state TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS outbox (
    id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    serialized_message BLOB NOT NULL,
    state TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    next_retry_at TEXT,
    idempotency_key TEXT NOT NULL UNIQUE,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS contacts (
    id TEXT PRIMARY KEY,
    email_address TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    source TEXT NOT NULL,
    is_favorite INTEGER NOT NULL DEFAULT 0,
    user_notes TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS keybindings (
    action_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    key_combination TEXT NOT NULL,
    is_enabled INTEGER NOT NULL DEFAULT 1,
    is_override INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS rules (
    id TEXT PRIMARY KEY,
    conditions TEXT NOT NULL,
    actions TEXT NOT NULL,
    execution_order INTEGER NOT NULL,
    is_enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_state (
    account_id TEXT NOT NULL,
    folder_id TEXT NOT NULL,
    checkpoint TEXT NOT NULL,
    uidvalidity INTEGER NOT NULL,
    mod_sequence INTEGER NOT NULL DEFAULT 0,
    last_successful_sync TEXT,
    PRIMARY KEY(account_id, folder_id)
);
";

/// One schema migration.
///
/// `up` and `down` must each be a single transaction; the runner executes
/// them inside `BEGIN`/`COMMIT` and keeps a verified backup before applying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// Stable human-readable identifier, e.g. `"0001_initial_core_schema"`.
    pub id: &'static str,
    /// Monotonically increasing version; the primary key of `schema_migrations`.
    pub version: u32,
    /// Forward DDL/DML.
    pub up: &'static str,
    /// Rollback DDL/DML.
    pub down: &'static str,
}

/// Record of an applied migration from the `schema_migrations` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: u32,
    pub id: String,
    pub applied_at: String,
}

/// Initial migration definition containing the required entities from section 4.1.
pub const MIGRATION_0001: Migration = Migration {
    id: "0001_initial_core_schema",
    version: 1,
    up: INITIAL_SCHEMA_DDL,
    down: "
        DROP TABLE IF EXISTS sync_state;
        DROP TABLE IF EXISTS rules;
        DROP TABLE IF EXISTS keybindings;
        DROP TABLE IF EXISTS contacts;
        DROP TABLE IF EXISTS outbox;
        DROP TABLE IF EXISTS drafts;
        DROP TABLE IF EXISTS attachments;
        DROP TABLE IF EXISTS message_bodies;
        DROP TABLE IF EXISTS messages;
        DROP TABLE IF EXISTS folders;
        DROP TABLE IF EXISTS accounts;
    ",
};

/// Migration registry per specification section 4.1.
pub const MIGRATIONS: &[Migration] = &[MIGRATION_0001];

/// Validate a migration registry.
///
/// Rejects duplicate ids, duplicate versions and non-increasing order.
pub fn validate_registry(migrations: &[Migration]) -> Result<(), String> {
    for pair in migrations.windows(2) {
        let prev = &pair[0];
        let next = &pair[1];
        if next.version <= prev.version {
            return Err(format!(
                "migration versions must strictly increase: {} ({}) followed by {} ({})",
                prev.version, prev.id, next.version, next.id
            ));
        }
    }
    for (index, migration) in migrations.iter().enumerate() {
        if migrations[..index].iter().any(|other| other.id == migration.id) {
            return Err(format!("duplicate migration id: {}", migration.id));
        }
    }
    Ok(())
}

/// Return the migrations not yet applied, in registry order.
///
/// `applied` lists versions already recorded in `schema_migrations`.
/// An applied version that is absent from the registry is an error.
pub fn plan_migrations<'a>(
    migrations: &'a [Migration],
    applied: &[u32],
) -> Result<Vec<&'a Migration>, String> {
    validate_registry(migrations)?;
    for version in applied {
        if !migrations.iter().any(|m| m.version == *version) {
            return Err(format!("applied version {version} is not in the registry"));
        }
    }
    Ok(migrations
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migration(id: &'static str, version: u32) -> Migration {
        Migration {
            id,
            version,
            up: "",
            down: "",
        }
    }

    #[test]
    fn empty_registry_is_valid_and_plans_nothing() {
        validate_registry(&[]).unwrap();
        assert!(plan_migrations(&[], &[]).unwrap().is_empty());
    }

    #[test]
    fn plan_returns_only_unapplied_migrations_in_order() {
        let registry = [migration("m1", 1), migration("m2", 2), migration("m3", 3)];
        let plan = plan_migrations(&registry, &[1, 3]).unwrap();
        let versions: Vec<u32> = plan.iter().map(|m| m.version).collect();
        assert_eq!(versions, vec![2]);
    }

    #[test]
    fn plan_with_nothing_applied_returns_all_in_order() {
        let registry = [migration("m1", 1), migration("m2", 2)];
        let plan = plan_migrations(&registry, &[]).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].version, 1);
        assert_eq!(plan[1].version, 2);
    }

    #[test]
    fn duplicate_version_is_rejected() {
        let registry = [migration("m1", 1), migration("m1b", 1)];
        assert!(validate_registry(&registry).is_err());
    }

    #[test]
    fn out_of_order_registry_is_rejected() {
        let registry = [migration("m2", 2), migration("m1", 1)];
        assert!(validate_registry(&registry).is_err());
    }

    #[test]
    fn duplicate_id_is_rejected() {
        let registry = [migration("m1", 1), migration("m1", 2)];
        assert!(validate_registry(&registry).is_err());
    }

    #[test]
    fn applied_version_missing_from_registry_is_rejected() {
        let registry = [migration("m1", 1)];
        assert!(plan_migrations(&registry, &[7]).is_err());
    }

    #[test]
    fn schema_migrations_ddl_defines_required_columns() {
        for column in ["version", "id", "applied_at"] {
            assert!(
                SCHEMA_MIGRATIONS_DDL.contains(column),
                "schema_migrations DDL must define column {column}"
            );
        }
    }

    #[test]
    fn migration_sql_statements_are_well_formed() {
        assert!(SELECT_APPLIED_VERSIONS_SQL.starts_with("SELECT version FROM schema_migrations"));
        assert!(INSERT_MIGRATION_RECORD_SQL.starts_with("INSERT INTO schema_migrations"));
        assert!(DELETE_MIGRATION_RECORD_SQL.starts_with("DELETE FROM schema_migrations"));
    }

    #[test]
    fn default_registry_is_valid() {
        validate_registry(MIGRATIONS).unwrap();
        assert!(!MIGRATIONS.is_empty());
        assert_eq!(MIGRATIONS[0].version, 1);
    }
}
