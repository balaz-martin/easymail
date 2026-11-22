//! Full-text search over the local encrypted cache (§14).
//!
//! The index (`messages_fts`, keyed by `fts_keys` since migration 0007; read and
//! starred state in `fts_keys` since 0008)
//! lives inside the SQLCipher database; no plaintext index exists outside it. Search covers sender,
//! recipients, subject, cached body and attachment filenames. Messages whose
//! body is not cached are counted separately so the UI never presents them as
//! searched in full (§14).

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};

use crate::MessageRecord;

/// Which folders a search covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchFolderScope {
    /// Every cached folder.
    All,
    /// The inbox of every account (the unified "Doručená pošta" view).
    UnifiedInbox,
    /// One folder by its local id.
    Folder(String),
}

/// Search request: text plus filters (§14).
#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub text: String,
    pub folder: SearchFolderScope,
    pub account_id: Option<String>,
    pub only_unread: bool,
    pub only_starred: bool,
    pub limit: usize,
}

/// Search result with the numbers the UI must announce (§14).
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    /// Matching messages, newest UID first, at most `limit`.
    pub messages: Vec<MessageRecord>,
    /// All matches in scope (may exceed `messages.len()`).
    pub total_matches: usize,
    /// Messages in scope (after filters) whose body is not cached; only their
    /// headers were searched.
    pub bodies_not_searched: usize,
}

/// FTS5 match expression for user text: every word must occur (prefix match).
///
/// Each word is quoted, so FTS5 operators typed by the user (`OR`, `NEAR`,
/// `*`, `:`, parentheses) are treated as text and cannot alter the query.
/// Returns `None` when the text holds nothing searchable.
pub fn build_match_expression(text: &str) -> Option<String> {
    let terms: Vec<String> = text
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    if terms.is_empty() { None } else { Some(terms.join(" AND ")) }
}

/// Inbox folders, on the folder column `col`.
fn inbox_predicate(col: &str) -> String {
    format!("(UPPER({col}) = 'INBOX' OR UPPER({col}) LIKE '%:INBOX' OR {col} = 'Doručená pošta')")
}

/// Scope and flag filters, all on `fts_keys k` (read and starred state are
/// kept there since migration 0008), appended to `sql`.
fn push_filters(query: &SearchQuery, sql: &mut String, args: &mut Vec<Value>) {
    match &query.folder {
        SearchFolderScope::All => {}
        SearchFolderScope::UnifiedInbox => {
            sql.push_str(" AND ");
            sql.push_str(&inbox_predicate("k.folder_id"));
        }
        SearchFolderScope::Folder(id) => {
            sql.push_str(" AND k.folder_id = ?");
            args.push(Value::Text(id.clone()));
        }
    }
    if let Some(account) = &query.account_id {
        sql.push_str(" AND k.account_id = ?");
        args.push(Value::Text(account.clone()));
    }
    if query.only_unread {
        sql.push_str(" AND k.is_seen = 0");
    }
    if query.only_starred {
        sql.push_str(" AND k.is_flagged = 1");
    }
}

fn search_error(_: rusqlite::Error) -> CoreError {
    CoreError::new_code(ErrorCode::StorageCorrupt, "search.exec_failed")
}

fn count(conn: &Connection, sql: &str, args: &[Value]) -> CoreResult<usize> {
    conn.query_row(sql, params_from_iter(args.iter()), |r| r.get::<_, i64>(0))
        .map(|n| n.max(0) as usize)
        .map_err(search_error)
}

/// The numbers a search announces (§14), computed apart from the first page:
/// counting every match and every message without a cached body takes longer
/// than finding the newest matches, so the UI can show the page first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchCounts {
    pub total_matches: usize,
    pub bodies_not_searched: usize,
}

/// Run a search: first page and counts. Empty or non-searchable text matches nothing.
pub fn search(conn: &Connection, query: &SearchQuery) -> CoreResult<SearchOutcome> {
    let messages = search_page(conn, query)?;
    let counts = search_counts(conn, query)?;
    Ok(SearchOutcome { messages, total_matches: counts.total_matches, bodies_not_searched: counts.bodies_not_searched })
}

/// `FROM … WHERE …` of the matches and its arguments, or `None` for text
/// that holds nothing searchable. Matches are joined to their key row by the
/// integer rowid; no text-id lookup per match.
fn match_clause(query: &SearchQuery) -> Option<(String, Vec<Value>)> {
    let expr = build_match_expression(&query.text)?;
    let mut filter_sql = String::new();
    let mut filter_args = Vec::new();
    push_filters(query, &mut filter_sql, &mut filter_args);
    let mut args = vec![Value::Text(expr)];
    args.extend(filter_args);
    Some((
        format!(
            "FROM messages_fts f JOIN fts_keys k WHERE k.fts_rowid = f.rowid AND messages_fts MATCH ? {filter_sql}"
        ),
        args,
    ))
}

/// The newest `limit` matches (newest UID first).
///
/// Two steps: the matches are ordered by the UID kept in `fts_keys` (one
/// integer-key lookup per match), and only the rows of the page are then read
/// in full. Ordering full message rows of every match made a common word slow
/// (§10.5).
pub fn search_page(conn: &Connection, query: &SearchQuery) -> CoreResult<Vec<MessageRecord>> {
    let Some((from_where, mut args)) = match_clause(query) else {
        return Ok(Vec::new());
    };
    args.push(Value::Integer(query.limit.min(i64::MAX as usize) as i64));
    let mut stmt = conn
        .prepare(&format!(
            "SELECT m.id, m.account_id, m.folder_id, m.uidvalidity, m.uid, m.message_id,
                    m.envelope, m.date, m.size, m.flags, m.body_cache_state, m.created_at, m.updated_at
             FROM (SELECT k.message_id AS mid, k.uid AS uid {from_where}
                   ORDER BY k.uid DESC, k.fts_rowid DESC LIMIT ?) page
             JOIN messages m ON m.id = page.mid
             ORDER BY page.uid DESC, m.date DESC;"
        ))
        .map_err(search_error)?;
    stmt.query_map(params_from_iter(args.iter()), |row| {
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
    })
    .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
    .map_err(search_error)
}

/// All matches in scope and the messages in scope whose body is not cached,
/// both from the small key table (no scan of messages or bodies).
pub fn search_counts(conn: &Connection, query: &SearchQuery) -> CoreResult<SearchCounts> {
    let mut filter_sql = String::new();
    let mut filter_args = Vec::new();
    push_filters(query, &mut filter_sql, &mut filter_args);
    let bodies_not_searched =
        count(conn, &format!("SELECT COUNT(*) FROM fts_keys k WHERE k.has_body = 0 {filter_sql};"), &filter_args)?;
    let unfiltered = filter_sql.is_empty();
    let total_matches = match match_clause(query) {
        // Without filters the index alone answers.
        Some(_) if unfiltered => count(
            conn,
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?;",
            &[Value::Text(build_match_expression(&query.text).unwrap_or_default())],
        )?,
        Some((from_where, args)) => count(conn, &format!("SELECT COUNT(*) {from_where};"), &args)?,
        None => 0,
    };
    Ok(SearchCounts { total_matches, bodies_not_searched })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountRecord, Database, FolderRecord, MessageBodyRecord, migrations};
    use easymail_crypto::generate_database_key;

    fn db() -> Database {
        let mut db = Database::open_in_memory(&generate_database_key()).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        db
    }

    fn account(db: &Database, id: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: id.into(),
                display_name: id.into(),
                email_address: format!("{id}@example.cz"),
                provider: "imap".into(),
                auth_method: "password".into(),
                imap_config: "{}".into(),
                smtp_config: "{}".into(),
                sync_preferences: "{}".into(),
                status: "active".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
    }

    fn folder(db: &Database, account_id: &str, name: &str) -> String {
        let id = format!("{account_id}:{name}");
        let now = chrono::Utc::now().to_rfc3339();
        db.folders()
            .upsert(&FolderRecord {
                id: id.clone(),
                account_id: account_id.into(),
                parent_id: None,
                remote_name: name.into(),
                special_use: None,
                uidvalidity: Some(1),
                sync_state: "synced".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
        id
    }

    fn message(db: &Database, folder_id: &str, uid: u32, from: &str, to: &str, subject: &str, flags: &str) -> String {
        let account_id = folder_id.split(':').next().unwrap();
        let id = format!("{folder_id}:{uid}");
        let now = chrono::Utc::now().to_rfc3339();
        let envelope = serde_json::json!({"from": from, "to": to, "subject": subject}).to_string();
        db.messages()
            .upsert(&MessageRecord {
                id: id.clone(),
                account_id: account_id.into(),
                folder_id: folder_id.into(),
                uidvalidity: 1,
                uid,
                message_id: None,
                envelope,
                date: "2026-11-01".into(),
                size: 100,
                flags: flags.into(),
                body_cache_state: "headers_only".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
        id
    }

    fn body(db: &Database, message_id: &str, text: &str) {
        db.messages()
            .save_body(&MessageBodyRecord {
                message_id: message_id.into(),
                text_content: Some(text.into()),
                parsing_state: "parsed".into(),
                content_hash: "h".into(),
                source_metadata: "{}".into(),
                created_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();
    }

    fn q(text: &str) -> SearchQuery {
        SearchQuery {
            text: text.into(),
            folder: SearchFolderScope::All,
            account_id: None,
            only_unread: false,
            only_starred: false,
            limit: 100,
        }
    }

    fn ids(outcome: &SearchOutcome) -> Vec<String> {
        outcome.messages.iter().map(|m| m.id.clone()).collect()
    }

    #[test]
    fn match_expression_quotes_every_word_and_neutralises_operators() {
        assert_eq!(build_match_expression("  "), None);
        assert_eq!(build_match_expression("* : ()"), None);
        assert_eq!(build_match_expression("faktura"), Some("\"faktura\"*".into()));
        assert_eq!(build_match_expression("faktura OR \"x"), Some("\"faktura\"* AND \"OR\"* AND \"\"\"x\"*".into()));
    }

    #[test]
    fn finds_sender_recipient_subject_body_and_attachment_name() {
        let db = db();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let m1 = message(&db, &inbox, 1, "Eva Nováková <eva@firma.cz>", "jan@seznam.cz", "Porada", "[]");
        let m2 = message(&db, &inbox, 2, "petr@x.cz", "jan@seznam.cz", "Objednávka", "[]");
        body(&db, &m2, "V příloze posílám fakturu za listopad.");
        db.connection()
            .execute(
                "INSERT INTO attachments VALUES ('at1', ?1, '2', 'smlouva_2026.pdf', 'application/pdf',
                 'application/pdf', 10, 'h', 'k', 'unchecked', 'now');",
                [&m1],
            )
            .unwrap();

        assert_eq!(ids(&search(db.connection(), &q("nováková")).unwrap()), vec![m1.clone()]);
        assert_eq!(ids(&search(db.connection(), &q("eva@firma.cz")).unwrap()), vec![m1.clone()]);
        assert_eq!(search(db.connection(), &q("seznam")).unwrap().total_matches, 2);
        assert_eq!(
            ids(&search(db.connection(), &q("objednavka")).unwrap()),
            vec![m2.clone()],
            "diacritics-insensitive"
        );
        assert_eq!(ids(&search(db.connection(), &q("faktur")).unwrap()), vec![m2.clone()], "body, prefix");
        assert_eq!(ids(&search(db.connection(), &q("smlouva")).unwrap()), vec![m1.clone()], "attachment name");
        assert!(search(db.connection(), &q("faktura porada")).unwrap().messages.is_empty(), "all words required");
        assert!(search(db.connection(), &q("")).unwrap().messages.is_empty());
    }

    #[test]
    fn index_follows_envelope_updates_body_changes_and_deletion() {
        let db = db();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let m1 = message(&db, &inbox, 1, "eva@firma.cz", "", "Stary predmet", "[]");
        message(&db, &inbox, 1, "eva@firma.cz", "", "Novy predmet", "[]"); // upsert, same uid
        assert!(search(db.connection(), &q("stary")).unwrap().messages.is_empty());
        assert_eq!(ids(&search(db.connection(), &q("novy")).unwrap()), vec![m1.clone()]);

        body(&db, &m1, "prvni verze");
        body(&db, &m1, "druha verze");
        assert!(search(db.connection(), &q("prvni")).unwrap().messages.is_empty());
        assert_eq!(search(db.connection(), &q("druha")).unwrap().total_matches, 1);

        db.messages().delete_permanent(&m1).unwrap();
        assert!(search(db.connection(), &q("novy")).unwrap().messages.is_empty());
        let rows: i64 = db.connection().query_row("SELECT COUNT(*) FROM messages_fts", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn filters_by_scope_account_and_flags_and_counts_unsearched_bodies() {
        let db = db();
        account(&db, "a");
        account(&db, "b");
        let a_in = folder(&db, "a", "INBOX");
        let a_sent = folder(&db, "a", "Sent");
        let b_in = folder(&db, "b", "INBOX");
        let read = message(&db, &a_in, 1, "x@x.cz", "", "Report", r#"["\\Seen"]"#);
        let starred = message(&db, &a_in, 2, "x@x.cz", "", "Report", r#"["\\Flagged"]"#);
        let sent = message(&db, &a_sent, 3, "a@example.cz", "", "Report", r#"["\\Seen"]"#);
        let other = message(&db, &b_in, 4, "x@x.cz", "", "Report", "[]");
        body(&db, &read, "text");

        let mut query = q("report");
        assert_eq!(search(db.connection(), &query).unwrap().total_matches, 4);

        query.folder = SearchFolderScope::UnifiedInbox;
        let inbox = search(db.connection(), &query).unwrap();
        assert_eq!(ids(&inbox), vec![other.clone(), starred.clone(), read.clone()]);
        assert_eq!(inbox.bodies_not_searched, 2, "inbox: only `read` has a cached body");

        query.folder = SearchFolderScope::Folder(a_sent.clone());
        assert_eq!(ids(&search(db.connection(), &query).unwrap()), vec![sent]);

        query.folder = SearchFolderScope::All;
        query.account_id = Some("b".into());
        assert_eq!(ids(&search(db.connection(), &query).unwrap()), vec![other.clone()]);

        query.account_id = Some("a".into());
        query.only_unread = true;
        assert_eq!(ids(&search(db.connection(), &query).unwrap()), vec![starred.clone()]);

        query.only_unread = false;
        query.only_starred = true;
        assert_eq!(ids(&search(db.connection(), &query).unwrap()), vec![starred]);
    }

    #[test]
    fn page_and_counts_separately_give_the_same_result_as_one_search() {
        let db = db();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let archive = folder(&db, "a", "Archiv");
        for uid in 1..=6 {
            let id = message(&db, &inbox, uid, "x@x.cz", "", "Newsletter", "[]");
            if uid % 2 == 0 {
                body(&db, &id, "obsah");
            }
        }
        message(&db, &archive, 6, "x@x.cz", "", "Newsletter", "[]"); // same UID in another folder
        let mut query = q("newsletter");
        query.limit = 3;
        let page = search_page(db.connection(), &query).unwrap();
        let counts = search_counts(db.connection(), &query).unwrap();
        let whole = search(db.connection(), &query).unwrap();
        assert_eq!(ids(&whole), page.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
        assert_eq!(page.iter().map(|m| m.uid).collect::<Vec<_>>(), vec![6, 6, 5]);
        assert_eq!(counts, SearchCounts { total_matches: 7, bodies_not_searched: 4 });
        assert_eq!((whole.total_matches, whole.bodies_not_searched), (7, 4));
        assert!(search_page(db.connection(), &q("  ")).unwrap().is_empty());
        assert_eq!(search_counts(db.connection(), &q("")).unwrap().total_matches, 0);
    }

    #[test]
    fn limit_caps_results_but_not_the_total() {
        let db = db();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        for uid in 1..=5 {
            message(&db, &inbox, uid, "x@x.cz", "", "Newsletter", "[]");
        }
        let mut query = q("newsletter");
        query.limit = 2;
        let outcome = search(db.connection(), &query).unwrap();
        assert_eq!(outcome.messages.len(), 2);
        assert_eq!(outcome.total_matches, 5);
        assert_eq!(outcome.messages[0].uid, 5);
    }

    #[test]
    fn migration_backfills_index_for_messages_cached_before_it() {
        let mut db = Database::open_in_memory(&generate_database_key()).unwrap();
        db.apply_migrations(&migrations::MIGRATIONS[..3]).unwrap();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let m1 = message(&db, &inbox, 1, "eva@firma.cz", "", "Pozvanka", "[]");
        body(&db, &m1, "Srdecne zveme na vecirek");
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        assert_eq!(ids(&search(db.connection(), &q("eva")).unwrap()), vec![m1.clone()]);
        assert_eq!(ids(&search(db.connection(), &q("vecirek")).unwrap()), vec![m1]);
    }

    #[test]
    fn keyed_index_is_built_from_older_data_survives_vacuum_and_can_be_rolled_back() {
        let mut db = Database::open_in_memory(&generate_database_key()).unwrap();
        db.apply_migrations(&migrations::MIGRATIONS[..6]).unwrap();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let m1 = message(&db, &inbox, 1, "eva@firma.cz", "", "Pozvanka", "[]");
        let m2 = message(&db, &inbox, 2, "eva@firma.cz", "", "Pozvanka", "[]");
        body(&db, &m1, "Srdecne zveme na vecirek");
        db.apply_migrations(migrations::MIGRATIONS).unwrap();

        let counts = search_counts(db.connection(), &q("pozvanka")).unwrap();
        assert_eq!(counts, SearchCounts { total_matches: 2, bodies_not_searched: 1 });
        assert_eq!(ids(&search(db.connection(), &q("vecirek")).unwrap()), vec![m1.clone()]);

        // Deleting messages shifts the rowids VACUUM hands out; the explicit
        // integer keys stay and keep pointing at the right index rows.
        for uid in 10..40 {
            let id = message(&db, &inbox, uid, "x@x.cz", "", "Smazat", "[]");
            if uid % 2 == 0 {
                db.messages().delete_permanent(&id).unwrap();
            }
        }
        db.vacuum().unwrap();
        body(&db, &m2, "dodatek k pozvance");
        assert_eq!(ids(&search(db.connection(), &q("dodatek")).unwrap()), vec![m2.clone()]);
        db.messages().delete_permanent(&m1).unwrap();
        assert!(search(db.connection(), &q("vecirek")).unwrap().messages.is_empty());
        let (keys, rows): (i64, i64) = db
            .connection()
            .query_row("SELECT (SELECT COUNT(*) FROM fts_keys), (SELECT COUNT(*) FROM messages_fts)", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let messages: i64 = db.connection().query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!((keys, rows), (messages, messages), "one key and one index row per message");

        // Down migration: back to the 0004 index, rebuilt from the cache.
        db.connection().execute_batch(migrations::MIGRATION_0007_KEYED_FTS_DOWN).unwrap();
        let back: i64 = db
            .connection()
            .query_row("SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'dodatek'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(back, 1);
    }

    #[test]
    fn read_and_starred_state_in_the_keys_follows_every_flag_change() {
        let mut db = Database::open_in_memory(&generate_database_key()).unwrap();
        db.apply_migrations(&migrations::MIGRATIONS[..7]).unwrap();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let seen = message(&db, &inbox, 1, "x@x.cz", "", "Report", r#"["\\Seen"]"#);
        let star = message(&db, &inbox, 2, "x@x.cz", "", "Report", r#"["\\Flagged"]"#);
        let plain = message(&db, &inbox, 3, "x@x.cz", "", "Report", "not json");
        db.apply_migrations(migrations::MIGRATIONS).unwrap(); // 0008 back-fills from the flags

        let run = |unread: bool, starred: bool| {
            let query = SearchQuery { only_unread: unread, only_starred: starred, ..q("report") };
            (ids(&search(db.connection(), &query).unwrap()), search_counts(db.connection(), &query).unwrap())
        };
        assert_eq!(run(true, false).0, vec![plain.clone(), star.clone()], "malformed flags count as unread");
        assert_eq!(run(false, true).0, vec![star.clone()]);
        assert_eq!(run(true, false).1.total_matches, 2);

        // Changed by the user (update_flags) and by a sync (upsert): both reach the keys.
        db.messages().update_flags(&plain, r#"["\\Seen","\\Flagged"]"#).unwrap();
        message(&db, &inbox, 1, "x@x.cz", "", "Report", "[]"); // sync: no longer read
        assert_eq!(run(true, false).0, vec![star.clone(), seen.clone()]);
        assert_eq!(run(false, true).0, vec![plain.clone(), star.clone()]);
        let new = message(&db, &inbox, 4, "x@x.cz", "", "Report", r#"["\\SEEN"]"#);
        assert!(!run(true, false).0.contains(&new), "flag names are case-insensitive");

        db.connection().execute_batch(migrations::MIGRATION_0008_FLAG_KEYS_DOWN).unwrap();
        let cols: i64 = db
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('fts_keys') WHERE name IN ('is_seen', 'is_flagged')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cols, 0, "down migration removes the columns");
        message(&db, &inbox, 5, "x@x.cz", "", "Po navratu", "[]");
        assert_eq!(search_counts(db.connection(), &q("navratu")).unwrap().total_matches, 1);
    }

    #[test]
    fn malformed_envelope_does_not_break_message_write() {
        let db = db();
        account(&db, "a");
        let inbox = folder(&db, "a", "INBOX");
        let now = chrono::Utc::now().to_rfc3339();
        db.messages()
            .upsert(&MessageRecord {
                id: "bad".into(),
                account_id: "a".into(),
                folder_id: inbox,
                uidvalidity: 1,
                uid: 9,
                message_id: None,
                envelope: "not json".into(),
                date: String::new(),
                size: 1,
                flags: "not json".into(),
                body_cache_state: "headers_only".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
        let mut query = q("anything");
        query.only_unread = true;
        assert!(search(db.connection(), &query).unwrap().messages.is_empty());
    }
}
