//! EasyMail storage — repository layer over SQLCipher/SQLite (specification §3.1, §4, §5).
//!
//! Stage 1 slice A: migration registry and planning logic only. The SQLCipher
//! connection, encryption/FTS5 verification, backup-before-migrate, rollback
//! and repository queries are deferred until the schema contract is approved
//! and dependency versions are selected and pinned (§1, §30.4, §21).
//!
//! Rules implemented here:
//! * `schema_migrations` records migration id, version and timestamp (§4.1).
//! * Migrations run transactionally, after a backup, with a recovery path (§5.6).
//! * The registry is validated before planning: unique ids, strictly
//!   increasing versions, and no applied version that is unknown to the
//!   registry (which would signal a downgraded binary or tampering).

pub mod migrations;
