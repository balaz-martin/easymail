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
pub const SELECT_APPLIED_VERSIONS_SQL: &str = "SELECT version FROM schema_migrations ORDER BY version ASC;";

/// SQL statement template to record an applied migration.
pub const INSERT_MIGRATION_RECORD_SQL: &str =
    "INSERT INTO schema_migrations (version, id, applied_at) VALUES (?1, ?2, ?3);";

/// SQL statement template to remove a migration record during rollback.
pub const DELETE_MIGRATION_RECORD_SQL: &str = "DELETE FROM schema_migrations WHERE version = ?1;";

/// DDL for initial core entities per specification section 4.1 and FTS5 search index.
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
    password TEXT NOT NULL DEFAULT '',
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
    updated_at TEXT NOT NULL,
    UNIQUE(account_id, remote_name)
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

CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    message_id UNINDEXED,
    account_id UNINDEXED,
    folder_id UNINDEXED,
    sender,
    subject,
    date
);

CREATE TRIGGER IF NOT EXISTS trg_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(message_id, account_id, folder_id, sender, subject, date)
    VALUES (
        new.id,
        new.account_id,
        new.folder_id,
        json_extract(new.envelope, '$.sender'),
        json_extract(new.envelope, '$.subject'),
        new.date
    );
END;

CREATE TRIGGER IF NOT EXISTS trg_messages_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE message_id = old.id;
END;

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

/// Migration 0002: Indexes for Stage 4 fast queries (contacts autocomplete, rules ordering, messages filtering).
pub const STAGE4_INDEXES_DDL: &str = "
CREATE INDEX IF NOT EXISTS idx_contacts_lookup ON contacts(display_name, email_address);
CREATE INDEX IF NOT EXISTS idx_rules_execution_order ON rules(execution_order ASC);
CREATE INDEX IF NOT EXISTS idx_messages_folder_uid ON messages(folder_id, uid DESC);
";

/// Migration 0003: remove credential storage from the database (§5.2, §8).
///
/// Earlier revisions kept account passwords in `accounts.password` and an
/// ad-hoc `account_passwords` table. Callers MUST move those secrets into the
/// OS credential store (`Database::legacy_account_passwords`) before applying
/// this migration.
pub const MIGRATION_0003_REMOVE_PASSWORDS_DDL: &str = "
ALTER TABLE accounts DROP COLUMN password;
DROP INDEX IF EXISTS idx_account_passwords_email;
DROP TABLE IF EXISTS account_passwords;
";

/// FTS row for one message, built from the message, its cached body and its
/// attachment names. `json_valid` guards keep a malformed envelope from
/// failing the message write itself.
macro_rules! fts_row_select {
    ($m:literal) => {
        concat!(
            "SELECT ",
            $m,
            ".id,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.from') END,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.to') END,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.subject') END,
                (SELECT b.text_content FROM message_bodies b WHERE b.message_id = ",
            $m,
            ".id),
                (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = ",
            $m,
            ".id)"
        )
    };
}

/// FTS columns of one message (`m`), for the rows keyed by `fts_keys` (0007).
macro_rules! fts_columns {
    ($m:literal) => {
        concat!(
            $m,
            ".id,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.from') END,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.to') END,
                CASE WHEN json_valid(",
            $m,
            ".envelope) THEN json_extract(",
            $m,
            ".envelope, '$.subject') END,
                (SELECT b.text_content FROM message_bodies b WHERE b.message_id = ",
            $m,
            ".id),
                (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = ",
            $m,
            ".id)"
        )
    };
}

/// Whether a message has a cached, non-empty body (searched in full, §14).
macro_rules! has_body_expr {
    ($id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM message_bodies b WHERE b.message_id = ",
            $id,
            " AND trim(COALESCE(b.text_content, '')) <> '')"
        )
    };
}

/// Migration 0004: working full-text index (§14).
///
/// The index created by 0001 read `$.sender` while envelopes store `from`, so
/// the sender was never indexed; bodies, recipients and attachment names were
/// not indexed at all and envelope updates were not propagated. This replaces
/// it with an index over sender, recipients, subject, cached body and
/// attachment filenames, kept current by triggers and back-filled from the
/// existing cache. It lives in the same SQLCipher database (§5, §14).
/// `remove_diacritics 2` lets "zprava" find "zpráva".
macro_rules! fulltext_0004_ddl {
    () => {
        concat!(
            "
DROP TRIGGER IF EXISTS trg_messages_ai;
DROP TRIGGER IF EXISTS trg_messages_ad;
DROP TABLE IF EXISTS messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    message_id UNINDEXED,
    sender,
    recipients,
    subject,
    body,
    attachment_names,
    tokenize = 'unicode61 remove_diacritics 2'
);

INSERT INTO messages_fts(message_id, sender, recipients, subject, body, attachment_names)
",
            fts_row_select!("m"),
            " FROM messages m;

CREATE TRIGGER trg_messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(message_id, sender, recipients, subject, body, attachment_names)
    ",
            fts_row_select!("new"),
            ";
END;

CREATE TRIGGER trg_messages_fts_au AFTER UPDATE OF envelope ON messages BEGIN
    DELETE FROM messages_fts WHERE message_id = old.id;
    INSERT INTO messages_fts(message_id, sender, recipients, subject, body, attachment_names)
    ",
            fts_row_select!("new"),
            ";
END;

CREATE TRIGGER trg_messages_fts_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE message_id = old.id;
END;

CREATE TRIGGER trg_bodies_fts_ai AFTER INSERT ON message_bodies BEGIN
    UPDATE messages_fts SET body = new.text_content WHERE message_id = new.message_id;
END;

CREATE TRIGGER trg_bodies_fts_au AFTER UPDATE OF text_content ON message_bodies BEGIN
    UPDATE messages_fts SET body = new.text_content WHERE message_id = new.message_id;
END;

CREATE TRIGGER trg_bodies_fts_ad AFTER DELETE ON message_bodies BEGIN
    UPDATE messages_fts SET body = NULL WHERE message_id = old.message_id;
END;

CREATE TRIGGER trg_attachments_fts_ai AFTER INSERT ON attachments BEGIN
    UPDATE messages_fts SET attachment_names =
        (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = new.message_id)
    WHERE message_id = new.message_id;
END;

CREATE TRIGGER trg_attachments_fts_ad AFTER DELETE ON attachments BEGIN
    UPDATE messages_fts SET attachment_names =
        (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = old.message_id)
    WHERE message_id = old.message_id;
END;
"
        )
    };
}

pub const MIGRATION_0004_FULLTEXT_DDL: &str = fulltext_0004_ddl!();

/// Restores the 0001 index layout.
pub const MIGRATION_0004_FULLTEXT_DOWN: &str = "
DROP TRIGGER IF EXISTS trg_attachments_fts_ad;
DROP TRIGGER IF EXISTS trg_attachments_fts_ai;
DROP TRIGGER IF EXISTS trg_bodies_fts_ad;
DROP TRIGGER IF EXISTS trg_bodies_fts_au;
DROP TRIGGER IF EXISTS trg_bodies_fts_ai;
DROP TRIGGER IF EXISTS trg_messages_fts_ad;
DROP TRIGGER IF EXISTS trg_messages_fts_au;
DROP TRIGGER IF EXISTS trg_messages_fts_ai;
DROP TABLE IF EXISTS messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    message_id UNINDEXED,
    account_id UNINDEXED,
    folder_id UNINDEXED,
    sender,
    subject,
    date
);

CREATE TRIGGER trg_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(message_id, account_id, folder_id, sender, subject, date)
    VALUES (
        new.id,
        new.account_id,
        new.folder_id,
        json_extract(new.envelope, '$.sender'),
        json_extract(new.envelope, '$.subject'),
        new.date
    );
END;

CREATE TRIGGER trg_messages_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE message_id = old.id;
END;
";

/// One schema migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub id: &'static str,
    pub version: u32,
    pub up: &'static str,
    pub down: &'static str,
}

pub const MIGRATION_0001: Migration = Migration {
    id: "0001_initial_core_schema",
    version: 1,
    up: INITIAL_SCHEMA_DDL,
    down: "
        DROP TRIGGER IF EXISTS trg_messages_ad;
        DROP TRIGGER IF EXISTS trg_messages_ai;
        DROP TABLE IF EXISTS messages_fts;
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

pub const MIGRATION_0002: Migration = Migration {
    id: "0002_stage4_indexes",
    version: 2,
    up: STAGE4_INDEXES_DDL,
    down: "
        DROP INDEX IF EXISTS idx_messages_folder_uid;
        DROP INDEX IF EXISTS idx_rules_execution_order;
        DROP INDEX IF EXISTS idx_contacts_lookup;
    ",
};

pub const MIGRATION_0003: Migration = Migration {
    id: "0003_remove_password_storage",
    version: 3,
    up: MIGRATION_0003_REMOVE_PASSWORDS_DDL,
    // Secrets are not restored on downgrade; the column comes back empty.
    down: "ALTER TABLE accounts ADD COLUMN password TEXT NOT NULL DEFAULT '';",
};

pub const MIGRATION_0004: Migration = Migration {
    id: "0004_fulltext_index",
    version: 4,
    up: MIGRATION_0004_FULLTEXT_DDL,
    down: MIGRATION_0004_FULLTEXT_DOWN,
};

/// Migration 0005: SMTP envelope for the durable outbox (§7.1).
///
/// The outbox stored only the message bytes, which do not contain Bcc
/// recipients, so a queued message could not be sent after a restart. The new
/// column keeps the envelope (sender, all recipients) and queue metadata as
/// JSON inside the encrypted database. Additive: existing rows get `{}`.
pub const MIGRATION_0005: Migration = Migration {
    id: "0005_outbox_envelope",
    version: 5,
    up: "ALTER TABLE outbox ADD COLUMN envelope TEXT NOT NULL DEFAULT '{}';",
    down: "ALTER TABLE outbox DROP COLUMN envelope;",
};

/// Migration 0006: versioned application settings (§16, §27.4).
///
/// One row per settings document, separate from secrets (OS store) and from
/// protocol state (`sync_state`). The value is a JSON object with its own
/// `schema_version`; unknown keys are kept so newer versions can round-trip.
pub const MIGRATION_0006: Migration = Migration {
    id: "0006_app_settings",
    version: 6,
    up: "CREATE TABLE IF NOT EXISTS app_settings (
            name TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );",
    down: "DROP TABLE IF EXISTS app_settings;",
};

/// Migration 0007: keyed full-text index (§10.5, §14).
///
/// Rows of `messages_fts` were found by their `message_id` column, which FTS5
/// cannot index: every body save, envelope update and delete scanned the whole
/// index, and a search joined every match to `messages` by text id to sort it.
/// `fts_keys` gives each message a stable integer key (an explicit INTEGER
/// PRIMARY KEY survives VACUUM) that is also the rowid of its index row, plus
/// what search needs for ordering, scope and counts (uid, folder, account,
/// whether the body is cached). The index is rebuilt from the cache; it is
/// derived data, nothing is lost.
pub const MIGRATION_0007_KEYED_FTS_DDL: &str = concat!(
    "
DROP TRIGGER IF EXISTS trg_messages_fts_ai;
DROP TRIGGER IF EXISTS trg_messages_fts_au;
DROP TRIGGER IF EXISTS trg_messages_fts_ad;
DROP TRIGGER IF EXISTS trg_bodies_fts_ai;
DROP TRIGGER IF EXISTS trg_bodies_fts_au;
DROP TRIGGER IF EXISTS trg_bodies_fts_ad;
DROP TRIGGER IF EXISTS trg_attachments_fts_ai;
DROP TRIGGER IF EXISTS trg_attachments_fts_ad;
DROP TABLE IF EXISTS messages_fts;

CREATE TABLE fts_keys (
    fts_rowid INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE,
    account_id TEXT NOT NULL,
    folder_id TEXT NOT NULL,
    uid INTEGER NOT NULL,
    has_body INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_fts_keys_folder ON fts_keys(folder_id, has_body);
CREATE INDEX idx_fts_keys_account ON fts_keys(account_id, has_body);

CREATE VIRTUAL TABLE messages_fts USING fts5(
    message_id UNINDEXED,
    sender,
    recipients,
    subject,
    body,
    attachment_names,
    tokenize = 'unicode61 remove_diacritics 2'
);

INSERT INTO fts_keys(message_id, account_id, folder_id, uid, has_body)
    SELECT m.id, m.account_id, m.folder_id, m.uid, ",
    has_body_expr!("m.id"),
    " FROM messages m;

INSERT INTO messages_fts(rowid, message_id, sender, recipients, subject, body, attachment_names)
    SELECT k.fts_rowid, ",
    fts_columns!("m"),
    " FROM fts_keys k JOIN messages m ON m.id = k.message_id;

CREATE TRIGGER trg_fts_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO fts_keys(message_id, account_id, folder_id, uid, has_body)
        VALUES (new.id, new.account_id, new.folder_id, new.uid, ",
    has_body_expr!("new.id"),
    ");
    INSERT INTO messages_fts(rowid, message_id, sender, recipients, subject, body, attachment_names)
        SELECT k.fts_rowid, ",
    fts_columns!("new"),
    " FROM fts_keys k WHERE k.message_id = new.id;
END;

CREATE TRIGGER trg_fts_messages_au AFTER UPDATE OF id, account_id, folder_id, uid, envelope ON messages BEGIN
    UPDATE fts_keys SET message_id = new.id, account_id = new.account_id, folder_id = new.folder_id, uid = new.uid
        WHERE message_id = old.id;
    DELETE FROM messages_fts WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = new.id);
    INSERT INTO messages_fts(rowid, message_id, sender, recipients, subject, body, attachment_names)
        SELECT k.fts_rowid, ",
    fts_columns!("new"),
    " FROM fts_keys k WHERE k.message_id = new.id;
END;

CREATE TRIGGER trg_fts_messages_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = old.id);
    DELETE FROM fts_keys WHERE message_id = old.id;
END;

CREATE TRIGGER trg_fts_bodies_ai AFTER INSERT ON message_bodies BEGIN
    UPDATE messages_fts SET body = new.text_content
        WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = new.message_id);
    UPDATE fts_keys SET has_body = (trim(COALESCE(new.text_content, '')) <> '') WHERE message_id = new.message_id;
END;

CREATE TRIGGER trg_fts_bodies_au AFTER UPDATE OF text_content ON message_bodies BEGIN
    UPDATE messages_fts SET body = new.text_content
        WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = new.message_id);
    UPDATE fts_keys SET has_body = (trim(COALESCE(new.text_content, '')) <> '') WHERE message_id = new.message_id;
END;

CREATE TRIGGER trg_fts_bodies_ad AFTER DELETE ON message_bodies BEGIN
    UPDATE messages_fts SET body = NULL
        WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = old.message_id);
    UPDATE fts_keys SET has_body = 0 WHERE message_id = old.message_id;
END;

CREATE TRIGGER trg_fts_attachments_ai AFTER INSERT ON attachments BEGIN
    UPDATE messages_fts SET attachment_names =
        (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = new.message_id)
        WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = new.message_id);
END;

CREATE TRIGGER trg_fts_attachments_ad AFTER DELETE ON attachments BEGIN
    UPDATE messages_fts SET attachment_names =
        (SELECT group_concat(a.original_filename, ' ') FROM attachments a WHERE a.message_id = old.message_id)
        WHERE rowid = (SELECT fts_rowid FROM fts_keys WHERE message_id = old.message_id);
END;
"
);

/// Back to the 0004 index (unkeyed), rebuilt from the cache.
pub const MIGRATION_0007_KEYED_FTS_DOWN: &str = concat!(
    "
DROP TRIGGER IF EXISTS trg_fts_messages_ai;
DROP TRIGGER IF EXISTS trg_fts_messages_au;
DROP TRIGGER IF EXISTS trg_fts_messages_ad;
DROP TRIGGER IF EXISTS trg_fts_bodies_ai;
DROP TRIGGER IF EXISTS trg_fts_bodies_au;
DROP TRIGGER IF EXISTS trg_fts_bodies_ad;
DROP TRIGGER IF EXISTS trg_fts_attachments_ai;
DROP TRIGGER IF EXISTS trg_fts_attachments_ad;
DROP TABLE IF EXISTS fts_keys;
",
    fulltext_0004_ddl!()
);

pub const MIGRATION_0007: Migration = Migration {
    id: "0007_keyed_fulltext_index",
    version: 7,
    up: MIGRATION_0007_KEYED_FTS_DDL,
    down: MIGRATION_0007_KEYED_FTS_DOWN,
};

/// Whether a message's flags JSON (`$flags`) contains the IMAP flag
/// `\$flag` (case-insensitive); malformed JSON counts as "not set". CASE, not
/// AND: SQLite does not promise to skip `json_each` when `json_valid` is
/// false, and `json_each` fails on malformed JSON, which would make the
/// message write (trigger) or this migration fail.
macro_rules! has_flag_expr {
    ($flags:literal, $flag:literal) => {
        concat!(
            "(CASE WHEN json_valid(",
            $flags,
            ") THEN EXISTS (SELECT 1 FROM json_each(",
            $flags,
            ") WHERE lower(value) = '\\",
            $flag,
            "') ELSE 0 END)"
        )
    };
}

/// Migration 0008: read and starred state in `fts_keys` (§10.5, §14).
///
/// The unread and starred filters parsed the flags JSON of every message in
/// scope. The two states are kept next to the search key instead, by the
/// insert trigger (replaced) and a trigger on every flag change, so the
/// filters read only the small key table. Back-filled from the cache.
pub const MIGRATION_0008_FLAG_KEYS_DDL: &str = concat!(
    "
ALTER TABLE fts_keys ADD COLUMN is_seen INTEGER NOT NULL DEFAULT 0;
ALTER TABLE fts_keys ADD COLUMN is_flagged INTEGER NOT NULL DEFAULT 0;

UPDATE fts_keys SET
    is_seen = COALESCE((SELECT ",
    has_flag_expr!("m.flags", "seen"),
    " FROM messages m WHERE m.id = fts_keys.message_id), 0),
    is_flagged = COALESCE((SELECT ",
    has_flag_expr!("m.flags", "flagged"),
    " FROM messages m WHERE m.id = fts_keys.message_id), 0);

DROP TRIGGER IF EXISTS trg_fts_messages_ai;
CREATE TRIGGER trg_fts_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO fts_keys(message_id, account_id, folder_id, uid, has_body, is_seen, is_flagged)
        VALUES (new.id, new.account_id, new.folder_id, new.uid, ",
    has_body_expr!("new.id"),
    ", ",
    has_flag_expr!("new.flags", "seen"),
    ", ",
    has_flag_expr!("new.flags", "flagged"),
    ");
    INSERT INTO messages_fts(rowid, message_id, sender, recipients, subject, body, attachment_names)
        SELECT k.fts_rowid, ",
    fts_columns!("new"),
    " FROM fts_keys k WHERE k.message_id = new.id;
END;

CREATE TRIGGER trg_fts_messages_flags_au AFTER UPDATE OF flags ON messages BEGIN
    UPDATE fts_keys SET is_seen = ",
    has_flag_expr!("new.flags", "seen"),
    ", is_flagged = ",
    has_flag_expr!("new.flags", "flagged"),
    "
        WHERE message_id = new.id;
END;
"
);

/// Back to 0007: the flag trigger goes, the insert trigger is the 0007 one again.
pub const MIGRATION_0008_FLAG_KEYS_DOWN: &str = concat!(
    "
DROP TRIGGER IF EXISTS trg_fts_messages_flags_au;
DROP TRIGGER IF EXISTS trg_fts_messages_ai;
CREATE TRIGGER trg_fts_messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO fts_keys(message_id, account_id, folder_id, uid, has_body)
        VALUES (new.id, new.account_id, new.folder_id, new.uid, ",
    has_body_expr!("new.id"),
    ");
    INSERT INTO messages_fts(rowid, message_id, sender, recipients, subject, body, attachment_names)
        SELECT k.fts_rowid, ",
    fts_columns!("new"),
    " FROM fts_keys k WHERE k.message_id = new.id;
END;
ALTER TABLE fts_keys DROP COLUMN is_flagged;
ALTER TABLE fts_keys DROP COLUMN is_seen;
"
);

pub const MIGRATION_0008: Migration = Migration {
    id: "0008_flags_in_search_keys",
    version: 8,
    up: MIGRATION_0008_FLAG_KEYS_DDL,
    down: MIGRATION_0008_FLAG_KEYS_DOWN,
};

pub const MIGRATIONS: &[Migration] = &[
    MIGRATION_0001,
    MIGRATION_0002,
    MIGRATION_0003,
    MIGRATION_0004,
    MIGRATION_0005,
    MIGRATION_0006,
    MIGRATION_0007,
    MIGRATION_0008,
];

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

pub fn plan_migrations<'a>(migrations: &'a [Migration], applied: &[u32]) -> Result<Vec<&'a Migration>, String> {
    validate_registry(migrations)?;
    for version in applied {
        if !migrations.iter().any(|m| m.version == *version) {
            return Err(format!("applied version {version} is not in the registry"));
        }
    }
    Ok(migrations.iter().filter(|m| !applied.contains(&m.version)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migration(id: &'static str, version: u32) -> Migration {
        Migration { id, version, up: "", down: "" }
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
            assert!(SCHEMA_MIGRATIONS_DDL.contains(column), "schema_migrations DDL must define column {column}");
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
        assert_eq!(MIGRATIONS.last().unwrap().version as usize, MIGRATIONS.len(), "versions are 1..=n");
        assert_eq!(MIGRATIONS[0].version, 1);
        assert_eq!(MIGRATIONS[1].version, 2);
        assert_eq!(MIGRATIONS[2].version, 3);
        assert_eq!(MIGRATIONS[3].version, 4);
        assert_eq!(MIGRATIONS[4].version, 5);
        assert_eq!(MIGRATIONS[5].version, 6);
    }
}
