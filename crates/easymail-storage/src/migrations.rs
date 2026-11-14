//! Schema migration registry and planning (specification sections 4.1, 5.6).
//!
//! Stage 1 slice A: registry and planning logic only. Execution against
//! SQLCipher, backup-before-migrate and rollback are deferred until the
//! storage backend and its dependency versions are approved and pinned
//! (§30.4, §1).
//!
//! Rules implemented here:
//! * `schema_migrations` records migration id, version and timestamp (§4.1).
//! * Migrations run transactionally, after a backup, with a recovery path (§5.6).
//! * The registry is validated before planning: unique ids, strictly
//!   increasing versions, and no applied version that is unknown to the
//!   registry (which would signal a downgraded binary or tampering).

/// Bookkeeping table required by specification section 4.1.
///
/// This is the only DDL in slice A. DDL for `accounts`, `folders`, `messages`,
/// `message_bodies`, `attachments`, `drafts`, `outbox`, `contacts`,
/// `keybindings`, `rules` and `sync_state` is added only after the schema
/// contract is approved by the owner (§30.4).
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

/// One schema migration.
///
/// `up` and `down` must each be a single transaction; the runner executes
/// them inside `BEGIN`/`COMMIT` and keeps a verified backup before applying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// Stable human-readable identifier, e.g. `"0001_create_accounts"`.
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

/// Migration registry. Intentionally empty in slice A; entries are added
/// only after the schema contract is approved (§30.4).
pub const MIGRATIONS: &[Migration] = &[];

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
}
