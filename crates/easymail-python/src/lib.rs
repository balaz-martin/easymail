//! PyO3 facade for EasyMailCore.
//!
//! Exposes a small, versioned facade for commands, queries, cancellation
//! and events. Transfers DTOs, never internal Rust objects, database handles
//! or wx references.
//!
//! Full facade per specification section 3.3, structured errors per section 3.5,
//! and dedicated draft/outbox/sending methods with persistent SQLite storage.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use easymail_core::logging::{LogEvent, LogLevel, Logger, RotatingFileSink};
use easymail_core::outbox_service::OutboxStore;
use easymail_core::{
    CommandDto, CoreConfig, CoreError, CoreResult, EasyMailCore, ErrorCode, OutboxItem, OutboxState, QueryDto,
    RemoteMessageOp, account_transfer, imap_folders, imap_ops, rules, transfer,
};
use easymail_crypto::{
    SecretStore, SecretStoreError, account_credential_key, create_default_secret_store, deterministic_account_id,
    deterministic_folder_id, get_default_database_path, get_easymail_app_dir, get_or_create_master_key,
    migrate_legacy_secret_files, store_verified,
};
use easymail_storage::{
    AccountRecord, Database, DraftRecord, FolderRecord, MessageBodyRecord, MessageRecord, OutboxRecord, RuleRecord,
    SearchFolderScope, SearchQuery,
};
use pyo3::prelude::*;
use uuid::Uuid;

/// Python-facing event envelope.
#[pyclass(skip_from_py_object)]
#[derive(Debug, Clone)]
pub struct EventEnvelopePy {
    #[pyo3(get)]
    pub schema_version: u32,
    #[pyo3(get)]
    pub event_id: String,
    #[pyo3(get)]
    pub request_id: Option<String>,
    #[pyo3(get)]
    pub account_id: Option<String>,
    #[pyo3(get)]
    pub occurred_at: String,
    #[pyo3(get)]
    pub event_type: String,
    #[pyo3(get)]
    pub payload: String,
}

impl From<easymail_core::EventEnvelope> for EventEnvelopePy {
    fn from(e: easymail_core::EventEnvelope) -> Self {
        Self {
            schema_version: e.schema_version,
            event_id: e.event_id,
            request_id: e.request_id,
            account_id: e.account_id,
            occurred_at: e.occurred_at,
            event_type: e.event_type,
            payload: e.payload.to_string(),
        }
    }
}

fn secret_error(e: SecretStoreError) -> CoreError {
    CoreError::new(&e.code, &e.message_key)
}

/// Store an account credential under both the id and the e-mail key, verified.
fn store_account_credential(
    store: &dyn SecretStore,
    account_id: &str,
    email: &str,
    secret: &str,
) -> Result<(), SecretStoreError> {
    store_verified(store, &account_credential_key(account_id), secret.as_bytes())?;
    let email_lower = email.trim().to_ascii_lowercase();
    if !email_lower.is_empty() {
        store_verified(store, &account_credential_key(&email_lower), secret.as_bytes())?;
    }
    Ok(())
}

/// Whether the secret store holds a credential for the account (id or e-mail key).
fn account_has_credential(store: &dyn SecretStore, account_id: &str, email: &str) -> bool {
    let present = |k: &str| {
        !k.is_empty() && matches!(store.retrieve(&account_credential_key(k)), Ok(Some(ref v)) if !v.is_empty())
    };
    let has_oauth_grant = !account_id.trim().is_empty()
        && matches!(
            store.retrieve(&easymail_core::oauth::oauth_grant_key(account_id.trim())),
            Ok(Some(ref v)) if !v.is_empty()
        );
    has_oauth_grant || present(account_id.trim()) || present(&email.trim().to_ascii_lowercase())
}

/// Unlock the encrypted database (§5):
/// 1. move secrets from legacy files into the OS credential store (one-time),
/// 2. read the master key from the OS store (never regenerated on store errors),
/// 3. open the SQLCipher database,
/// 4. move legacy database passwords into the OS store, verified,
/// 5. only then apply migrations (0003 drops the legacy password storage).
///
/// Any failure aborts before legacy copies are removed.
pub(crate) fn open_encrypted_storage_with(
    store: &dyn SecretStore,
    data_dir: &Path,
    db_path: &Path,
) -> Result<Database, CoreError> {
    migrate_legacy_secret_files(store, data_dir).map_err(secret_error)?;
    let key = get_or_create_master_key(store).map_err(secret_error)?;

    if let Some(parent) = db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    apply_pending_restore(db_path, &key);
    let mut db = Database::open(db_path, &key)?;

    let legacy = db.legacy_account_passwords()?;
    for entry in &legacy {
        store_account_credential(store, &entry.account_id, &entry.email_address, &entry.password)
            .map_err(secret_error)?;
    }

    let applied_before = db.get_applied_versions()?;
    db.apply_migrations(easymail_storage::migrations::MIGRATIONS)?;
    if !applied_before.contains(&3) {
        // Compact pages freed by the dropped password column (best effort).
        let _ = db.vacuum();
    }
    let _ = db.deduplicate_accounts();
    Ok(db)
}

// --- backups and restore (§5.5, §27.4 Storage) ----------------------------

const RESTORE_MARKER: &str = "restore-pending.json";
const RESTORE_RESULT: &str = "restore-result.json";

fn backups_dir(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join("backups")
}

/// A backup named by the user interface: only a file name inside the backups
/// folder, never a path elsewhere.
fn backup_file(db_path: &Path, name: &str) -> Result<PathBuf, CoreError> {
    let bad = || CoreError::new_code(ErrorCode::StorageCorrupt, "backup.invalid_name");
    let file = Path::new(name).file_name().and_then(|f| f.to_str()).ok_or_else(bad)?;
    // A backslash is a separator on Windows; reject it everywhere (same names on every platform).
    if file != name || name.contains('\\') || !file.ends_with(".db") {
        return Err(bad());
    }
    Ok(backups_dir(db_path).join(file))
}

/// Backups, newest first: `(name, bytes, modified RFC 3339)`.
fn list_backups(db_path: &Path) -> Vec<(String, u64, String)> {
    let mut out: Vec<(String, u64, String, std::time::SystemTime)> = std::fs::read_dir(backups_dir(db_path))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let meta = e.metadata().ok()?;
            (meta.is_file() && name.ends_with(".db")).then(|| {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let at: chrono::DateTime<chrono::Utc> = modified.into();
                (name, meta.len(), at.to_rfc3339(), modified)
            })
        })
        .collect();
    out.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.0.cmp(&a.0)));
    out.into_iter().map(|(n, b, at, _)| (n, b, at)).collect()
}

/// Open a backup with the key and check it: the same test a restore needs.
fn verify_backup(path: &Path, key: &[u8; easymail_storage::DATABASE_KEY_LEN]) -> Result<(), CoreError> {
    let copy = Database::open(path, key)?;
    check_backup_contents(&copy)
}

/// Integrity, and a schema this version can open (not one of a newer version).
fn check_backup_contents(copy: &Database) -> Result<(), CoreError> {
    copy.integrity_check()?;
    let known = easymail_storage::migrations::MIGRATIONS.iter().map(|m| m.version).max().unwrap_or(0);
    if copy.get_applied_versions()?.into_iter().any(|v| v > known) {
        return Err(CoreError::new_code(ErrorCode::MigrationFailed, "backup.newer_version"));
    }
    Ok(())
}

/// Restore scheduled by the user, done before the database is opened. The
/// backup is checked again; the current database is kept as a backup
/// (`pre-restore-…`); the outcome is left for the UI to announce. A failed
/// restore leaves the current database as it is.
fn apply_pending_restore(db_path: &Path, key: &[u8; easymail_storage::DATABASE_KEY_LEN]) {
    let dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    let marker = dir.join(RESTORE_MARKER);
    let Ok(text) = std::fs::read_to_string(&marker) else { return };
    let _ = std::fs::remove_file(&marker); // never a restore loop
    let name = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("backup").and_then(|b| b.as_str()).map(str::to_string))
        .unwrap_or_default();
    let outcome = (|| -> Result<String, CoreError> {
        let source = backup_file(db_path, &name)?;
        verify_backup(&source, key)?;
        let fail = |k: &str| CoreError::new_code(ErrorCode::StorageCorrupt, k);
        let keep = backups_dir(db_path).join(format!("pre-restore-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
        if db_path.exists() {
            std::fs::rename(db_path, &keep).map_err(|_| fail("restore.keep_failed"))?;
            // A journal left next to the restored file would be applied to it:
            // when one cannot be moved along, everything is put back.
            let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
            for ext in ["-wal", "-shm"] {
                let side = PathBuf::from(format!("{}{ext}", db_path.display()));
                if side.exists() {
                    let to = PathBuf::from(format!("{}{ext}", keep.display()));
                    if std::fs::rename(&side, &to).is_err() {
                        for (from, to) in moved {
                            let _ = std::fs::rename(to, from);
                        }
                        let _ = std::fs::rename(&keep, db_path);
                        return Err(fail("restore.keep_failed"));
                    }
                    moved.push((side, to));
                }
            }
        }
        if std::fs::copy(&source, db_path).is_err() {
            let _ = std::fs::rename(&keep, db_path); // put the current one back
            return Err(fail("restore.copy_failed"));
        }
        Ok(keep.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default())
    })();
    let result = match outcome {
        Ok(kept) => serde_json::json!({ "ok": true, "backup": name, "previous_kept_as": kept }),
        Err(e) => serde_json::json!({ "ok": false, "backup": name, "code": e.code, "message_key": e.message_key }),
    };
    let _ = std::fs::write(dir.join(RESTORE_RESULT), result.to_string());
}

/// Delete the oldest automatic backups beyond `keep` (`easymail-*.db`; backups
/// kept before a restore are left alone). Returns the removed names.
fn prune_backups(db_path: &Path, keep: usize) -> Vec<String> {
    list_backups(db_path)
        .into_iter()
        .filter(|(n, ..)| n.starts_with("easymail-"))
        .skip(keep.max(1))
        .filter(|(n, ..)| std::fs::remove_file(backups_dir(db_path).join(n)).is_ok())
        .map(|(n, ..)| n)
        .collect()
}

fn open_encrypted_storage(db_path: &str) -> Result<Database, CoreError> {
    let store = create_default_secret_store();
    open_encrypted_storage_with(store.as_ref(), &get_easymail_app_dir(), Path::new(db_path))
}

/// Real folder id of an account's role folder (`inbox` / `sent`) in the DB.
/// List-row DTO for a cached message (shared by listing and search).
/// Unix time of an RFC 5322 date header (`Mon, 17 Nov 2026 10:00:00 +0100`,
/// also with a trailing `(CET)` comment); `None` when it cannot be read, and
/// the UI then falls back to its own lenient parser.
fn rfc2822_timestamp(date: &str) -> Option<i64> {
    let d = date.trim();
    let d = match d.rfind(" (") {
        Some(i) if d.ends_with(')') => &d[..i],
        _ => d,
    };
    // The day of the week is optional and often wrong in real mail; like the
    // UI's parser, ignore it instead of rejecting the date.
    let d = match d.find(',') {
        Some(i) if i <= 4 => d[i + 1..].trim_start(),
        _ => d,
    };
    chrono::DateTime::parse_from_rfc2822(d).ok().map(|t| t.timestamp())
}

/// Header text for the list: RFC 2047 encoded words decoded here, which is
/// far cheaper than in the UI for tens of thousands of rows (§10.5).
fn list_header_text(v: Option<&serde_json::Value>) -> String {
    let raw = v.and_then(|v| v.as_str()).unwrap_or("");
    if raw.contains("=?") { easymail_core::decode_rfc2047(raw) } else { raw.to_string() }
}

fn message_row_json(r: &MessageRecord) -> serde_json::Value {
    let env: serde_json::Value = serde_json::from_str(&r.envelope).unwrap_or(serde_json::json!({}));
    let flags: Vec<String> = serde_json::from_str(&r.flags).unwrap_or_default();
    let is_read = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
    let is_flagged = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Flagged"));
    serde_json::json!({
        "id": r.id,
        "uid": r.uid,
        "uidvalidity": r.uidvalidity,
        "account_id": r.account_id,
        "folder_id": r.folder_id,
        "sender": list_header_text(env.get("from")),
        "recipients": list_header_text(env.get("to")),
        "folder": env.get("mailbox").and_then(|v| v.as_str()).unwrap_or("INBOX"),
        "subject": list_header_text(env.get("subject")),
        "date": r.date,
        "timestamp": rfc2822_timestamp(&r.date),
        "size": r.size,
        "flags": flags,
        "is_flagged": is_flagged,
        "is_read": is_read,
        "status": if is_read { "Přečteno" } else { "Nová" },
        "message_id": r.message_id,
        "in_reply_to": env.get("in_reply_to").and_then(|v| v.as_str()).unwrap_or(""),
        "references": env.get("references").and_then(|v| v.as_str()).unwrap_or(""),
        // The server's BODYSTRUCTURE when known, else an estimate from the
        // Content-Type; None when the header was synced before either was recorded.
        "has_attachments": env.get("has_attachments").and_then(|v| v.as_bool()).or_else(|| env
            .get("content_type")
            .and_then(|v| v.as_str())
            .filter(|ct| !ct.is_empty())
            .map(content_type_suggests_attachments)),
    })
}

/// Cached body and sender authentication of one message (one database read).
fn cached_message_json(db: Option<&Database>, message_id: &str) -> String {
    let body = db.and_then(|db| db.messages().get_body(message_id.trim()).ok().flatten());
    let Some(body) = body else { return serde_json::json!({ "body": null }).to_string() };
    let text = body.text_content.filter(|t| !t.trim().is_empty());
    let auth = serde_json::from_str::<serde_json::Value>(&body.source_metadata)
        .ok()
        .and_then(|m| m.get("authentication").filter(|a| a.is_object()).cloned());
    serde_json::json!({ "body": text, "authentication": auth }).to_string()
}

/// Message list of a folder as JSON. The database lock is held only while
/// the rows are read; turning them into JSON (the larger part with tens of
/// thousands of rows) happens after it is released, so the GUI's own database
/// calls (cached body of the selected message) do not wait for it (§10.5).
fn list_messages_json(db_opt: &Mutex<Option<Database>>, requested: &str, limit: usize) -> String {
    let records = {
        let Ok(guard) = db_opt.lock() else { return "[]".to_string() };
        let Some(db) = guard.as_ref() else { return "[]".to_string() };
        // `{account_id}:SENT` addresses the account's Sent folder by role.
        let fid = match requested.strip_suffix(":SENT") {
            Some(account_id) => match role_folder_id(db, account_id, imap_folders::ROLE_SENT) {
                Some(real) => real,
                None => return "[]".to_string(),
            },
            None => requested.to_string(),
        };
        match db.messages().list_by_folder(&fid, limit) {
            Ok(records) => records,
            Err(_) => return "[]".to_string(),
        }
    };
    let msgs: Vec<serde_json::Value> = records.iter().map(message_row_json).collect();
    serde_json::to_string(&msgs).unwrap_or_else(|_| "[]".to_string())
}

/// A top-level `multipart/mixed` (or a non-text single part) carries attachments;
/// `multipart/alternative` / `text/*` do not. Inline images in `multipart/related`
/// are not counted as attachments.
fn content_type_suggests_attachments(content_type: &str) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    let main = ct.split(';').next().unwrap_or("").trim();
    main == "multipart/mixed" || (!main.starts_with("multipart/") && !main.starts_with("text/") && !main.is_empty())
}

/// Search scope for a UI folder id: empty = every folder, `INBOX` = unified
/// inbox, `{account_id}:SENT` = that account's Sent folder (`None` when it is
/// not known yet), anything else = that folder id.
fn search_scope_for(db: &Database, folder_id: Option<&str>) -> Option<SearchFolderScope> {
    match folder_id.map(str::trim).filter(|f| !f.is_empty()) {
        None => Some(SearchFolderScope::All),
        Some(f) if f.eq_ignore_ascii_case("INBOX") => Some(SearchFolderScope::UnifiedInbox),
        Some(f) => match f.strip_suffix(":SENT") {
            Some(account_id) => role_folder_id(db, account_id, imap_folders::ROLE_SENT).map(SearchFolderScope::Folder),
            None => Some(SearchFolderScope::Folder(f.to_string())),
        },
    }
}

fn role_folder_id(db: &Database, account_id: &str, role: &str) -> Option<String> {
    if role == imap_folders::ROLE_INBOX {
        return Some(deterministic_folder_id(account_id, "INBOX"));
    }
    // Prefer the folder that actually holds the synchronised sent messages: a
    // server may flag several folders as \Sent and the core syncs only one.
    let from_messages = db.messages().folder_of_id_prefix(account_id, &format!("{account_id}:SENT:"));
    if from_messages.is_some() {
        return from_messages;
    }
    db.folders()
        .list_by_account(account_id)
        .ok()?
        .into_iter()
        .find(|f| f.special_use.as_deref() == Some("\\Sent"))
        .map(|f| f.id)
}

/// POP3 accounts: `{UIDL: local number}` of the stored messages of a folder
/// (the UIDL is kept in the message's envelope, see easymail_core::pop3).
fn pop3_uidls(db: &Database, account_id: &str, folder_id: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    let Ok(mut stmt) = db.connection().prepare(
        "SELECT json_extract(envelope, '$.pop3_uidl'), uid FROM messages
         WHERE account_id = ?1 AND folder_id = ?2 AND json_extract(envelope, '$.pop3_uidl') IS NOT NULL",
    ) else {
        return out;
    };
    let rows = stmt.query_map([account_id, folder_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)));
    if let Ok(rows) = rows {
        for (uidl, uid) in rows.flatten() {
            out.insert(uidl, serde_json::json!(uid));
        }
    }
    out
}

/// UIDL of a stored POP3 message, by its local id.
fn stored_pop3_uidl(db: &Database, message_id: &str) -> Option<String> {
    db.connection()
        .query_row("SELECT json_extract(envelope, '$.pop3_uidl') FROM messages WHERE id = ?1", [message_id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
}

/// Incremental-sync state for the core: `{account_id: {role: {uidvalidity, uids}}}` (§4.2).
fn known_sync_state(db: &Database, account_ids: &[String]) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for account_id in account_ids {
        let mut roles = serde_json::Map::new();
        for role in [imap_folders::ROLE_INBOX, imap_folders::ROLE_SENT] {
            let Some(folder_id) = role_folder_id(db, account_id, role) else { continue };
            if let Ok(Some((uidvalidity, uids))) = db.messages().known_folder_state(account_id, &folder_id) {
                let refresh =
                    db.messages().uids_missing_header_fields(account_id, &folder_id, 2000).unwrap_or_default();
                let mut state = serde_json::json!({ "uidvalidity": uidvalidity, "uids": uids, "refresh": refresh });
                let uidls = pop3_uidls(db, account_id, &folder_id);
                if !uidls.is_empty() {
                    state["uidls"] = serde_json::Value::Object(uidls);
                }
                roles.insert(role.to_string(), state);
            }
        }
        // Other folders, keyed by their server name: the open folder and, with
        // "synchronise all folders", every folder fetch only what is new.
        let special: Vec<Option<String>> = [imap_folders::ROLE_INBOX, imap_folders::ROLE_SENT]
            .iter()
            .map(|r| role_folder_id(db, account_id, r))
            .collect();
        for f in db.folders().list_by_account(account_id).unwrap_or_default() {
            if special.iter().any(|s| s.as_deref() == Some(f.id.as_str()))
                || f.remote_name.eq_ignore_ascii_case("INBOX")
                || roles.contains_key(&f.remote_name)
            {
                continue;
            }
            if let Ok(Some((uidvalidity, uids))) = db.messages().known_folder_state(account_id, &f.id) {
                let refresh = db.messages().uids_missing_header_fields(account_id, &f.id, 2000).unwrap_or_default();
                roles.insert(
                    f.remote_name.clone(),
                    serde_json::json!({ "uidvalidity": uidvalidity, "uids": uids, "refresh": refresh }),
                );
            }
        }
        out.insert(account_id.clone(), serde_json::Value::Object(roles));
    }
    serde_json::Value::Object(out)
}

/// Persist folders and fetched headers of one sync batch.
///
/// Messages reference existing folder rows (foreign keys are enforced by the
/// SQLCipher build), so folders are written first and every message uses the
/// real folder id. After a UIDVALIDITY change the folder's stale cached
/// headers are removed before the new ones are stored (§4.2).
/// Store a batch of synced folders and headers. Returns the inbox messages
/// that are new in an incremental sync (the inbox already had messages),
/// which are the scope of message rules (§14). The first download of a
/// mailbox is never processed by rules.
fn persist_sync_batch(db: &Database, account_id: &str, payload: &serde_json::Value) -> Vec<MessageRecord> {
    if account_id.is_empty() {
        return Vec::new();
    }
    let now = chrono::Utc::now().to_rfc3339();
    // `parent`: remote name of the parent folder; `selectable`: false for \Noselect.
    let upsert_folder_full = |remote: &str, special_use: Option<String>, parent: Option<&str>, selectable: bool| {
        let rec = FolderRecord {
            id: deterministic_folder_id(account_id, remote),
            account_id: account_id.to_string(),
            parent_id: parent.map(|p| deterministic_folder_id(account_id, p)),
            remote_name: remote.to_string(),
            special_use,
            uidvalidity: None,
            sync_state: if selectable { "synced" } else { "noselect" }.to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let _ = db.folders().upsert(&rec);
    };
    let upsert_folder = |remote: &str, special_use: Option<String>| upsert_folder_full(remote, special_use, None, true);

    if let Some(folders) = payload.get("folders").and_then(|v| v.as_array()) {
        let listed: HashSet<&str> =
            folders.iter().filter_map(|f| f.get("remote_name").and_then(|v| v.as_str())).collect();
        // Pass 1 stores every folder, pass 2 links children to parents that the
        // server listed (a parent may legitimately be missing from LIST).
        for pass in 0..2 {
            for f in folders {
                let rname = f.get("remote_name").and_then(|v| v.as_str()).unwrap_or("");
                if rname.is_empty() {
                    continue;
                }
                let spec = f.get("special_use").and_then(|v| v.as_str()).map(str::to_string);
                let delimiter = f.get("delimiter").and_then(|v| v.as_str());
                let selectable = f.get("selectable").and_then(|v| v.as_bool()).unwrap_or(true);
                let parent = imap_folders::parent_name(rname, delimiter).filter(|p| listed.contains(p));
                if pass == 0 || parent.is_some() {
                    upsert_folder_full(rname, spec, if pass == 0 { None } else { parent }, selectable);
                }
            }
        }
    }

    let Some(msgs) = payload.get("messages").and_then(|v| v.as_array()) else { return Vec::new() };
    let mut prepared_folders: HashSet<String> = HashSet::new();
    let mut records = Vec::with_capacity(msgs.len());
    // Senders of received mail, once per address and batch.
    let mut senders: Vec<(String, String)> = Vec::new();
    let mut seen_senders: HashSet<String> = HashSet::new();
    for m in msgs {
        let uid = m.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        if uid == 0 {
            continue;
        }
        let role = match m.get("folder_role").and_then(|v| v.as_str()) {
            Some(r) if r == imap_folders::ROLE_SENT => imap_folders::ROLE_SENT,
            Some(r) if r == imap_folders::ROLE_FOLDER => imap_folders::ROLE_FOLDER,
            _ => imap_folders::ROLE_INBOX,
        };
        let mailbox = match role {
            imap_folders::ROLE_INBOX => "INBOX".to_string(),
            _ => m.get("folder").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        };
        if mailbox.is_empty() {
            continue;
        }
        let folder_id = deterministic_folder_id(account_id, &mailbox);
        let uidvalidity = m.get("uidvalidity").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        if prepared_folders.insert(folder_id.clone()) {
            if db.folders().get_by_name(account_id, &mailbox).ok().flatten().is_none() {
                let spec = match role {
                    imap_folders::ROLE_SENT => Some("\\Sent".to_string()),
                    imap_folders::ROLE_INBOX => Some("\\Inbox".to_string()),
                    _ => None, // other folders keep what LIST reported
                };
                upsert_folder(&mailbox, spec);
            }
            if uidvalidity != 0 {
                let _ = db.messages().delete_stale_uidvalidity(account_id, &folder_id, uidvalidity);
            }
        }

        let sender = m.get("sender").and_then(|v| v.as_str()).unwrap_or("");
        let env = serde_json::json!({
            "from": sender,
            "to": m.get("recipients").and_then(|v| v.as_str()).unwrap_or(""),
            "subject": m.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
            "mailbox": mailbox,
            // Attachment indicator and threading headers (§14); empty for older rows.
            "content_type": m.get("content_type").and_then(|v| v.as_str()).unwrap_or(""),
            // From the server's BODYSTRUCTURE; null when it was not known.
            "has_attachments": m.get("has_attachments").and_then(|v| v.as_bool()),
            "in_reply_to": m.get("in_reply_to").and_then(|v| v.as_str()).unwrap_or(""),
            "references": m.get("references").and_then(|v| v.as_str()).unwrap_or(""),
            // POP3: the server's identity of the message (absent for IMAP).
            "pop3_uidl": m.get("pop3_uidl").and_then(|v| v.as_str()).filter(|u| !u.is_empty()),
        })
        .to_string();

        // Senders of received mail become contacts (written with the batch below).
        if role == imap_folders::ROLE_INBOX {
            let clean_email = easymail_core::extract_pure_email_address(sender);
            if clean_email.contains('@') && seen_senders.insert(clean_email.to_ascii_lowercase()) {
                senders.push((sender.to_string(), clean_email));
            }
        }

        records.push(MessageRecord {
            id: imap_folders::message_id(account_id, role, &mailbox, uid),
            account_id: account_id.to_string(),
            folder_id,
            uidvalidity,
            uid,
            message_id: m.get("message_id").and_then(|v| v.as_str()).map(str::to_string),
            envelope: env,
            date: m.get("date").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            size: m.get("size").and_then(|v| v.as_u64()).unwrap_or(1024) as u32,
            flags: m.get("flags").map(|v| v.to_string()).unwrap_or_else(|| "[]".to_string()),
            body_cache_state: "headers_only".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        });
    }
    let inbox_id = deterministic_folder_id(account_id, "INBOX");
    let inbox_had_messages = db.folder_has_messages(account_id, &inbox_id);
    let mut new_inbox = Vec::new();
    if !records.is_empty() {
        // One transaction for the whole batch, contacts included: committing
        // every contact separately made storing 80,000 headers take minutes
        // and held the database the whole time (§10.5).
        let _ = db.connection().execute("BEGIN IMMEDIATE;", []);
        for (name, email) in &senders {
            let _ = db.harvest_contact(name, email);
        }
        for rec in &records {
            let is_new = matches!(db.messages().get_by_id(&rec.id), Ok(None));
            if db.messages().upsert(rec).is_ok() && is_new && inbox_had_messages && rec.folder_id == inbox_id {
                new_inbox.push(rec.clone());
            }
        }
        let _ = db.connection().execute("COMMIT;", []);
    }
    new_inbox
}

/// Folders the core recognised as renamed: move their cache under the new
/// name and point rules at it. Returns the report for the UI.
fn apply_folder_renames(db: &Database, evt: &easymail_core::EventEnvelope) -> Option<serde_json::Value> {
    let account_id = evt.account_id.clone().unwrap_or_default();
    let pairs: Vec<(String, String)> = evt
        .payload
        .get("renamed")?
        .as_array()?
        .iter()
        .filter_map(|p| Some((p.get("from")?.as_str()?.to_string(), p.get("to")?.as_str()?.to_string())))
        .collect();
    let report: Vec<serde_json::Value> =
        pairs.iter().filter_map(|(from, to)| rename_cached_folder(db, &account_id, from, to)).collect();
    (!report.is_empty()).then(|| serde_json::json!({ "account_id": account_id, "renamed": report }))
}

/// Move the cache of a renamed folder (messages, bodies, search index) and
/// the move rules that target it to the new name. Both folder rows must exist.
fn rename_cached_folder(db: &Database, account_id: &str, from: &str, to: &str) -> Option<serde_json::Value> {
    let moved = db
        .rename_folder_cache(account_id, from, to, |rec| {
            let r = imap_folders::parse_message_ref(&rec.id);
            if r.role == imap_folders::ROLE_FOLDER {
                imap_folders::message_id(account_id, imap_folders::ROLE_FOLDER, to, rec.uid)
            } else {
                rec.id.clone() // INBOX / SENT ids name the role, not the folder
            }
        })
        .ok()?;
    let mut rules_updated = 0;
    for mut rule in load_rules(db) {
        if rule.account_id.as_deref() == Some(account_id)
            && let rules::RuleAction::Move { folder } = &mut rule.action
            && folder == from
        {
            *folder = to.to_string();
            if db.save_rule(&rule_record(&rule)).is_ok() {
                rules_updated += 1;
            }
        }
    }
    Some(serde_json::json!({
        "from": from, "to": to,
        "from_display": imap_folders::decode_imap_utf7(from), "to_display": imap_folders::decode_imap_utf7(to),
        "messages": moved, "rules": rules_updated,
    }))
}

/// A folder of the account that the user may rename or delete: a stored,
/// ordinary folder (not Inbox / Sent / Trash / Junk / Drafts) without subfolders.
fn editable_folder(db: &Database, account_id: &str, remote_name: &str) -> CoreResult<FolderRecord> {
    let folders = db.folders().list_by_account(account_id)?;
    let folder = folders
        .iter()
        .find(|f| f.remote_name == remote_name)
        .cloned()
        .ok_or_else(|| CoreError::new_code(ErrorCode::MessageNotFound, "folder.unknown_mailbox"))?;
    if remote_name.eq_ignore_ascii_case("INBOX") || folder.special_use.as_deref().is_some_and(|s| !s.is_empty()) {
        return Err(CoreError::new_code(ErrorCode::ImapConflict, "folder.special"));
    }
    if folders.iter().any(|f| f.parent_id.as_deref() == Some(folder.id.as_str())) {
        return Err(CoreError::new_code(ErrorCode::ImapConflict, "folder.has_subfolders"));
    }
    Ok(folder)
}

/// After a complete folder list: remove folders the server no longer has and
/// describe what was removed (cached messages, rules that move mail there),
/// so the user is told instead of data vanishing silently.
fn prune_unlisted_folders(db: &Database, evt: &easymail_core::EventEnvelope) -> Option<serde_json::Value> {
    if evt.payload.get("complete").and_then(|v| v.as_bool()) != Some(true) {
        return None; // an interrupted LIST never removes anything
    }
    let account_id = evt.account_id.clone().unwrap_or_default();
    let listed: HashSet<String> = evt
        .payload
        .get("folders")?
        .as_array()?
        .iter()
        .filter_map(|f| f.get("remote_name").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    let removed = db.prune_folders(&account_id, &listed).ok()?;
    if removed.is_empty() {
        return None;
    }
    let rules_list = load_rules(db);
    let folders: Vec<serde_json::Value> = removed
        .iter()
        .map(|r| {
            let rules = rules_list
                .iter()
                .filter(|rule| {
                    rule.account_id.as_deref() == Some(account_id.as_str())
                        && matches!(&rule.action, rules::RuleAction::Move { folder } if folder == &r.remote_name)
                })
                .count();
            serde_json::json!({
                "remote_name": r.remote_name,
                "display_name": imap_folders::decode_imap_utf7(&r.remote_name),
                "cached_messages": r.cached_messages,
                "rules": rules,
            })
        })
        .collect();
    Some(serde_json::json!({ "account_id": account_id, "folders": folders }))
}

/// Messages whose read / star state the user changed in the last minutes: a
/// server answer read before that change reached the server must not undo it.
static RECENT_LOCAL_FLAGS: std::sync::LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
const LOCAL_FLAG_GRACE: std::time::Duration = std::time::Duration::from_secs(120);

fn note_local_flag_change(message_id: &str) {
    if let Ok(mut map) = RECENT_LOCAL_FLAGS.lock() {
        map.retain(|_, t| t.elapsed() < LOCAL_FLAG_GRACE);
        map.insert(message_id.to_string(), std::time::Instant::now());
    }
}

fn changed_locally_just_now(message_id: &str) -> bool {
    RECENT_LOCAL_FLAGS
        .lock()
        .map(|m| m.get(message_id).is_some_and(|t| t.elapsed() < LOCAL_FLAG_GRACE))
        .unwrap_or(false)
}

/// Bring the cache in line with the server's read / star state of one folder
/// (`folder.flags`) and drop messages the server no longer has. Changes the
/// user made locally and that still wait for the server are kept (§6.2, §6.4).
/// Returns what changed for the UI: `{account_id, changed: [{id, is_read,
/// is_flagged}], removed: [ids]}`, or `None` when nothing changed.
fn apply_flag_state(db: &Database, evt: &easymail_core::EventEnvelope) -> Option<serde_json::Value> {
    let p = &evt.payload;
    let account_id = p.get("account_id").and_then(|v| v.as_str()).or(evt.account_id.as_deref())?.to_string();
    let role = p.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let folder = p.get("folder").and_then(|v| v.as_str()).unwrap_or("");
    let uidvalidity = p.get("uidvalidity").and_then(|v| v.as_u64())? as u32;
    let folder_id = match role {
        imap_folders::ROLE_INBOX | imap_folders::ROLE_SENT => role_folder_id(db, &account_id, role)?,
        _ => deterministic_folder_id(&account_id, folder),
    };
    let set = |key: &str| -> HashSet<u32> {
        p.get(key)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|u| u.as_u64()).map(|u| u as u32).collect())
            .unwrap_or_default()
    };
    let (unseen, flagged, removed) = (set("unseen"), set("flagged"), set("removed"));
    let pending: HashSet<(String, String)> = load_pending_flags(db)
        .iter()
        .map(|i| (i["message_id"].as_str().unwrap_or("").to_string(), i["flag"].as_str().unwrap_or("").to_string()))
        .collect();
    let rows = db.messages().flag_rows(&account_id, &folder_id, uidvalidity).ok()?;
    let (mut changed, mut gone) = (Vec::new(), Vec::new());
    db.connection().execute_batch("BEGIN IMMEDIATE;").ok()?;
    for (id, uid, flags_json) in rows {
        if removed.contains(&uid) {
            if db.messages().delete_permanent(&id).is_ok() {
                gone.push(id);
            }
            continue;
        }
        if changed_locally_just_now(&id) {
            continue;
        }
        let mut flags: Vec<String> = serde_json::from_str(&flags_json).unwrap_or_default();
        let has = |flags: &[String], f: &str| flags.iter().any(|x| x.eq_ignore_ascii_case(f));
        let target = |flags: &mut Vec<String>, f: &str, key: &str, on: bool| {
            if pending.contains(&(id.clone(), key.to_string())) || has(flags, f) == on {
                return false;
            }
            if on {
                flags.push(f.to_string());
            } else {
                flags.retain(|x| !x.eq_ignore_ascii_case(f));
            }
            true
        };
        let seen_changed = target(&mut flags, "\\Seen", "seen", !unseen.contains(&uid));
        let star_changed = target(&mut flags, "\\Flagged", "flagged", flagged.contains(&uid));
        if (seen_changed || star_changed)
            && db.messages().update_flags(&id, &serde_json::to_string(&flags).unwrap_or_else(|_| "[]".into())).is_ok()
        {
            changed.push(serde_json::json!({
                "id": id, "is_read": has(&flags, "\\Seen"), "is_flagged": has(&flags, "\\Flagged"),
            }));
        }
    }
    if db.connection().execute_batch("COMMIT;").is_err() {
        let _ = db.connection().execute_batch("ROLLBACK;");
        return None;
    }
    if changed.is_empty() && gone.is_empty() {
        return None;
    }
    Some(serde_json::json!({ "account_id": account_id, "folder_id": folder_id, "changed": changed, "removed": gone }))
}

/// New unread inbox mail of incremental syncs (never the first download of a
/// mailbox), collected until a sync ends; then reported once as `mail.new`
/// `{count, accounts}` for the UI's new-mail sound.
#[derive(Default)]
struct NewMailTally {
    count: usize,
    accounts: std::collections::BTreeSet<String>,
}

impl NewMailTally {
    fn add(&mut self, fresh: &[MessageRecord]) {
        for r in fresh {
            let seen = serde_json::from_str::<Vec<String>>(&r.flags)
                .unwrap_or_default()
                .iter()
                .any(|f| f.eq_ignore_ascii_case("\\Seen"));
            if !seen {
                self.count += 1;
                self.accounts.insert(r.account_id.clone());
            }
        }
    }

    /// The report for a finished sync (and a fresh start), or `None`.
    fn take(&mut self) -> Option<serde_json::Value> {
        let tally = std::mem::take(self);
        (tally.count > 0).then(|| serde_json::json!({ "count": tally.count, "accounts": tally.accounts }))
    }
}

/// Enabled rules from the database; rows that do not parse are skipped.
fn load_rules(db: &Database) -> Vec<rules::Rule> {
    db.list_rules().unwrap_or_default().into_iter().filter_map(|r| rule_from_record(&r)).collect()
}

/// Rules split into runnable ones and move rules whose target folder no longer
/// exists (they are not attempted; the user is told instead).
fn split_broken_rules(db: &Database, list: Vec<rules::Rule>) -> (Vec<rules::Rule>, Vec<rules::Rule>) {
    list.into_iter().partition(|r| match (&r.action, r.account_id.as_deref()) {
        (rules::RuleAction::Move { folder }, Some(acc)) => {
            db.folders().get_by_name(acc, folder).ok().flatten().is_some()
        }
        _ => true,
    })
}

fn rule_from_record(r: &RuleRecord) -> Option<rules::Rule> {
    let mut doc: serde_json::Value = serde_json::from_str(&r.conditions).ok()?;
    doc["id"] = serde_json::json!(r.id);
    doc["action"] = serde_json::from_str(&r.actions).ok()?;
    doc["enabled"] = serde_json::json!(r.is_enabled);
    doc["order"] = serde_json::json!(r.execution_order.max(0));
    serde_json::from_value(doc).ok()
}

fn rule_record(rule: &rules::Rule) -> RuleRecord {
    RuleRecord {
        id: rule.id.clone(),
        conditions:
            serde_json::json!({ "name": rule.name, "account_id": rule.account_id, "conditions": rule.conditions })
                .to_string(),
        actions: serde_json::to_string(&rule.action).unwrap_or_default(),
        execution_order: rule.order as i64,
        is_enabled: rule.enabled,
    }
}

/// Rule actions for messages (scope: given records only).
fn rule_work(rules_list: &[rules::Rule], records: &[MessageRecord]) -> Vec<(String, Vec<(String, rules::RuleAction)>)> {
    if rules_list.is_empty() {
        return Vec::new();
    }
    records
        .iter()
        .filter_map(|rec| {
            let env: serde_json::Value = serde_json::from_str(&rec.envelope).unwrap_or(serde_json::json!({}));
            let text = |k: &str| env.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let (from, to, subject) = (text("from"), text("to"), text("subject"));
            let input = rules::RuleInput { account_id: &rec.account_id, from: &from, to: &to, subject: &subject };
            let actions = rules::actions_for(rules_list, &input);
            (!actions.is_empty()).then(|| (rec.id.clone(), actions))
        })
        .collect()
}

/// Persist backend events (accounts, folders, headers, bodies, edits) in the
/// encrypted database. Runs on the persistence thread.
fn persist_events(db: &mut Database, events: &[easymail_core::EventEnvelope]) -> Vec<MessageRecord> {
    let mut new_inbox = Vec::new();
    for evt in events {
        if evt.event_type == "rule.applied" && evt.payload.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            // The server confirmed the rule action; now the local cache follows.
            let id = evt.payload.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            match evt.payload.get("action").and_then(|v| v.as_str()) {
                Some("move") => {
                    let _ = db.messages().delete_permanent(id);
                }
                Some("mark_read") => {
                    let _ = db.set_message_flag(id, "\\Seen", true);
                }
                Some("star") => {
                    let _ = db.set_message_flag(id, "\\Flagged", true);
                }
                _ => {}
            }
        }
        // Account first: folders and messages reference it (foreign keys).
        if evt.event_type == "account.created" {
            let email = evt.payload.get("email_address").and_then(|v| v.as_str()).unwrap_or("");
            let email_lower = email.to_ascii_lowercase();

            // Reuse existing account ID if this email already exists in DB
            let mut existing_id = None;
            if let Ok(records) = db.accounts().list() {
                for r in records {
                    if r.email_address.to_ascii_lowercase() == email_lower {
                        existing_id = Some(r.id);
                        break;
                    }
                }
            }

            let id = existing_id
                .or_else(|| {
                    evt.payload.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string())
                })
                .unwrap_or_else(|| deterministic_account_id(&email_lower));

            let name = evt.payload.get("display_name").and_then(|v| v.as_str()).unwrap_or(email);
            let provider = evt.payload.get("provider").and_then(|v| v.as_str()).unwrap_or("custom");
            let imap_cfg_str =
                evt.payload.get("imap_config").map(|v| v.to_string()).unwrap_or_else(|| "{}".to_string());
            let smtp_cfg_str =
                evt.payload.get("smtp_config").map(|v| v.to_string()).unwrap_or_else(|| "{}".to_string());
            let now = chrono::Utc::now().to_rfc3339();
            let rec = AccountRecord {
                id: id.to_string(),
                provider: provider.to_string(),
                display_name: name.to_string(),
                email_address: email.to_string(),
                status: "active".to_string(),
                auth_method: match evt.payload.get("auth_method").and_then(|v| v.as_str()) {
                    Some("oauth2") => "oauth2".to_string(),
                    _ => "password".to_string(),
                },
                imap_config: imap_cfg_str,
                smtp_config: smtp_cfg_str,
                sync_preferences: "{}".to_string(),
                created_at: now.clone(),
                updated_at: now,
            };
            let _ = db.accounts().create(&rec);
        }
        if evt.event_type == "folders.discovered" {
            persist_sync_batch(db, evt.account_id.as_deref().unwrap_or(""), &evt.payload);
        }
        if evt.event_type == "folder.synced" || evt.event_type == "account.created" {
            let fresh = persist_sync_batch(db, evt.account_id.as_deref().unwrap_or(""), &evt.payload);
            if evt.event_type == "folder.synced" {
                new_inbox.extend(fresh);
            }
        }
        if evt.event_type == "message.body_loaded" {
            let msg_id = evt.payload.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let body_text = evt.payload.get("text_body").and_then(|v| v.as_str()).unwrap_or("");
            if !msg_id.is_empty() && !body_text.trim().is_empty() {
                // The sender authentication found when the message was fetched
                // is kept with the body: it is shown again offline (§9.3).
                let previous = db.messages().get_body(msg_id).ok().flatten().map(|b| b.source_metadata);
                let source_metadata = match evt.payload.get("authentication") {
                    Some(auth) if !auth.is_null() => serde_json::json!({ "authentication": auth }).to_string(),
                    _ => previous.unwrap_or_else(|| "{}".to_string()),
                };
                let rec = MessageBodyRecord {
                    message_id: msg_id.to_string(),
                    text_content: Some(body_text.to_string()),
                    parsing_state: "parsed".to_string(),
                    content_hash: "".to_string(),
                    source_metadata,
                    created_at: chrono::Utc::now().to_rfc3339(),
                };
                let _ = db.messages().save_body(&rec);
            }
        }
        if evt.event_type == "account.updated" {
            // Persist edited non-secret settings (servers, ports, TLS, name).
            let id = evt.payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if let Ok(Some(mut rec)) = db.accounts().get_by_id(id) {
                let text = |k: &str| evt.payload.get(k).and_then(|v| v.as_str()).map(str::to_string);
                if let Some(v) = text("display_name") {
                    rec.display_name = v;
                }
                if let Some(cfg) = evt.payload.get("imap_config") {
                    rec.imap_config = cfg.to_string();
                }
                if let Some(cfg) = evt.payload.get("smtp_config") {
                    rec.smtp_config = cfg.to_string();
                }
                rec.updated_at = chrono::Utc::now().to_rfc3339();
                let _ = db.accounts().update(&rec);
            }
        }
    }
    new_inbox
}

fn json_string_list(params: &serde_json::Value, key: &str) -> Vec<String> {
    params
        .get(key)
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Writes the composer's draft (`composer.save_draft` params) to the encrypted
/// database before the save is acknowledged, so it survives closing the
/// editor, a crash or a restart (§12, §29 steps 7 and 10). Saving the same
/// `draft_id` again updates that draft and bumps its revision; it never
/// creates a second copy. Returns the stored record.
fn persist_draft(db: &Database, draft_id: &str, params: &serde_json::Value) -> Result<DraftRecord, CoreError> {
    let text = |k: &str| params.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let opt_text = |k: &str| params.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    let list = |k: &str| serde_json::to_string(&json_string_list(params, k)).unwrap_or_else(|_| "[]".to_string());
    let now = chrono::Utc::now().to_rfc3339();
    let record = DraftRecord {
        id: draft_id.to_string(),
        account_id: text("account_id"),
        revision: 1,
        to_addresses: list("to"),
        cc_addresses: list("cc"),
        bcc_addresses: list("bcc"),
        subject: text("subject"),
        body_plain: text("body"),
        body_html: None,
        in_reply_to: opt_text("in_reply_to"),
        references_header: opt_text("references"),
        attachments_json: params
            .get("attachments")
            .filter(|v| v.is_array())
            .map(|v| v.to_string())
            .unwrap_or_else(|| "[]".to_string()),
        autosave_at: now.clone(),
        remote_sync_state: "local".to_string(),
        updated_at: now,
    };
    db.drafts().save(&record)?;
    db.drafts().get_by_id(draft_id)?.ok_or_else(|| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.save_failed"))
}

/// Draft DTO in the shape the composer accepts as `initial_draft`.
fn draft_record_json(r: &DraftRecord) -> serde_json::Value {
    let list = |s: &str| serde_json::from_str::<Vec<String>>(s).unwrap_or_default();
    serde_json::json!({
        "id": r.id,
        "account_id": r.account_id,
        "revision": r.revision,
        "to": list(&r.to_addresses),
        "cc": list(&r.cc_addresses),
        "bcc": list(&r.bcc_addresses),
        "subject": r.subject,
        "body": r.body_plain,
        "attachments": serde_json::from_str::<serde_json::Value>(&r.attachments_json)
            .ok()
            .filter(|v| v.is_array())
            .unwrap_or_else(|| serde_json::json!([])),
        "in_reply_to": r.in_reply_to,
        "references": r.references_header,
        "autosave_at": r.autosave_at,
        "updated_at": r.updated_at,
    })
}

/// The outbox's durable store: the `outbox` table of the encrypted database
/// (§5, §7.1). Each call writes before returning. When a message is confirmed
/// SENT, the draft it was composed from is deleted in the same step, so a
/// cancelled, failed or ambiguous send always keeps the user's text.
struct DbOutboxStore {
    database: Arc<Mutex<Option<Database>>>,
}

impl DbOutboxStore {
    fn with_db<T>(&self, f: impl FnOnce(&Database) -> CoreResult<T>) -> CoreResult<T> {
        let guard = self
            .database
            .lock()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "outbox.storage_unavailable"))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "outbox.storage_unavailable"))?;
        f(db)
    }
}

fn outbox_record(item: &OutboxItem) -> OutboxRecord {
    OutboxRecord {
        id: item.id.clone(),
        account_id: item.account_id.clone(),
        serialized_message: item.serialized_message.clone(),
        state: item.state.as_str().to_string(),
        attempt_count: item.attempt_count,
        next_retry_at: item.next_retry_at.clone(),
        idempotency_key: item.idempotency_key.clone(),
        last_error: item.last_error.clone(),
        created_at: item.created_at.clone(),
        updated_at: item.updated_at.clone(),
        envelope: serde_json::json!({
            "sender": item.sender,
            "recipients": item.recipients,
            "subject": item.subject,
            "send_delay_seconds": item.send_delay_seconds,
            "draft_id": item.draft_id,
        })
        .to_string(),
    }
}

fn outbox_item(rec: OutboxRecord) -> CoreResult<OutboxItem> {
    let env: serde_json::Value = serde_json::from_str(&rec.envelope).unwrap_or(serde_json::json!({}));
    let text = |k: &str| env.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let recipients: Vec<String> =
        env.get("recipients").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let mut state: OutboxState = rec.state.parse()?;
    let mut last_error = rec.last_error;
    if recipients.is_empty() && matches!(state, OutboxState::Queued | OutboxState::FailedRetryable) {
        // A row without its envelope cannot be sent correctly (Bcc would be lost).
        state = OutboxState::FailedPermanent;
        last_error = Some("Ve frontě chybí adresy příjemců; zprávu nelze odeslat.".to_string());
    }
    Ok(OutboxItem {
        id: rec.id,
        account_id: rec.account_id,
        sender: text("sender"),
        recipients,
        subject: text("subject"),
        serialized_message: rec.serialized_message,
        state,
        attempt_count: rec.attempt_count,
        next_retry_at: rec.next_retry_at,
        idempotency_key: rec.idempotency_key,
        last_error,
        send_delay_seconds: env.get("send_delay_seconds").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        draft_id: env.get("draft_id").and_then(|v| v.as_str()).map(str::to_string),
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    })
}

impl OutboxStore for DbOutboxStore {
    fn save(&self, item: &OutboxItem) -> CoreResult<()> {
        self.with_db(|db| {
            db.outbox().save(&outbox_record(item))?;
            if item.state == OutboxState::Sent
                && let Some(draft_id) = item.draft_id.as_deref()
            {
                let _ = db.drafts().delete(draft_id);
            }
            Ok(())
        })
    }

    fn delete(&self, id: &str) -> CoreResult<()> {
        self.with_db(|db| db.outbox().delete(id))
    }

    fn load_all(&self) -> CoreResult<Vec<OutboxItem>> {
        self.with_db(|db| db.outbox().list_all()?.into_iter().map(outbox_item).collect())
    }
}

/// Remote name of the account's folder with this special-use (e.g. `\Trash`).
fn special_folder(db: &Database, account_id: &str, special_use: &str) -> Option<String> {
    db.folders()
        .list_by_account(account_id)
        .ok()?
        .into_iter()
        .find(|f| f.special_use.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(special_use)))
        .map(|f| f.remote_name)
}

/// Folder DTO for the UI: remote (encoded) name, readable name and role.
fn folder_json(f: &FolderRecord) -> serde_json::Value {
    serde_json::json!({
        "id": f.id,
        "account_id": f.account_id,
        "remote_name": f.remote_name,
        "display_name": imap_folders::decode_imap_utf7(&f.remote_name),
        "special_use": f.special_use,
        "parent_id": f.parent_id,
        "selectable": f.sync_state != "noselect",
    })
}

impl EasyMailCorePy {
    /// The stored accounts as non-secret transfer records `(id, settings)`.
    fn transfer_accounts(&self, error_key: &'static str) -> PyResult<Vec<(String, account_transfer::TransferAccount)>> {
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, error_key)))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, error_key)))?;
        let records = db.accounts().list().map_err(|e| core_error_to_pyerr(&e))?;
        Ok(records
            .into_iter()
            .map(|r| {
                let cfg = |s: &str| serde_json::from_str(s).unwrap_or(serde_json::json!({}));
                let acct = account_transfer::TransferAccount::from_stored(
                    &r.display_name,
                    &r.email_address,
                    &r.provider,
                    &r.auth_method,
                    &cfg(&r.imap_config),
                    &cfg(&r.smtp_config),
                );
                (r.id, acct)
            })
            .collect())
    }

    fn vcf_with_existing(&self, path: &str) -> PyResult<(transfer::VcardAnalysis, HashMap<String, (String, String)>)> {
        let raw =
            transfer::read_limited(Path::new(path), transfer::MAX_VCF_BYTES).map_err(|e| core_error_to_pyerr(&e))?;
        let analysis = transfer::parse_vcards(&String::from_utf8_lossy(&raw));
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "contact.list_failed")))?;
        let existing = guard
            .as_ref()
            .map(|db| db.list_contacts().unwrap_or_default())
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.email.to_ascii_lowercase(), (c.name, c.notes)))
            .collect();
        Ok((analysis, existing))
    }

    /// Server first, then the local cache (§4.3).
    fn remote_message_op(&self, py: Python<'_>, message_id: String, op: RemoteMessageOp) -> PyResult<String> {
        let inner = self.inner.clone();
        let id = message_id.clone();
        let op_c = op.clone();
        let outcome = py
            .detach(move || inner.read().unwrap().apply_remote_message_op(&id, &op_c))
            .map_err(|e| core_error_to_pyerr(&e))?;
        if !matches!(op, RemoteMessageOp::Copy { .. }) {
            // Local cache only; the server already confirmed the change.
            if let Ok(guard) = self.database.lock()
                && let Some(db) = guard.as_ref()
            {
                let _ = db.messages().delete_permanent(message_id.trim());
            }
        }
        Ok(outcome_json(&outcome))
    }

    fn trash_folder(&self, account_id: &str) -> PyResult<String> {
        self.database
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|db| special_folder(db, account_id, "\\Trash")))
            .ok_or_else(|| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::MessageNotFound, "folder.trash_not_found"))
            })
    }
}

/// Pending flag changes made offline (§6.4), kept in the encrypted database.
fn load_pending_flags(db: &Database) -> Vec<serde_json::Value> {
    db.load_settings("pending_flags")
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("items").and_then(|i| i.as_array()).cloned())
        .unwrap_or_default()
}

fn save_pending_flags(db: &Database, items: &[serde_json::Value]) -> Result<(), CoreError> {
    db.save_settings("pending_flags", &serde_json::json!({ "items": items }).to_string())
}

/// Add or replace (same message and flag: the last change wins). `base` is
/// the state before the first offline change; a change back to it cancels
/// the pending item, so a change another client made meanwhile is kept.
fn add_pending_flag(db: &Database, message_id: &str, flag: &str, value: bool) -> Result<(), CoreError> {
    let (same, mut items): (Vec<serde_json::Value>, Vec<serde_json::Value>) =
        load_pending_flags(db).into_iter().partition(|i| i["message_id"] == message_id && i["flag"] == flag);
    let base = same
        .first()
        .map(|i| i["base"].as_bool().unwrap_or_else(|| !i["value"].as_bool().unwrap_or(value)))
        .unwrap_or(!value);
    if value != base {
        items.push(serde_json::json!({ "message_id": message_id, "flag": flag, "value": value, "base": base }));
    }
    save_pending_flags(db, &items)
}

/// Apply pending flag changes on the server, oldest first, each after a look
/// at the message's current state (§6.4: conflicts are never overwritten
/// silently). Reported: `applied`, `already` (another client made the same
/// change), `conflicts` (messages deleted or moved elsewhere meanwhile, with
/// subject), `failed` (refused by the server) and `remaining` (no connection or
/// sign-in yet: kept for the next time).
fn apply_pending_flags(db_arc: &Arc<Mutex<Option<Database>>>, inner: &Arc<RwLock<EasyMailCore>>) -> serde_json::Value {
    use easymail_core::imap_ops::FlagOutcome;
    let items = db_arc.lock().ok().and_then(|g| g.as_ref().map(load_pending_flags)).unwrap_or_default();
    let (mut applied, mut already, mut failed) = (0, 0, 0);
    let (mut remaining, mut conflicts) = (Vec::new(), Vec::new());
    for (i, item) in items.iter().enumerate() {
        let id = item["message_id"].as_str().unwrap_or("");
        let flag = if item["flag"] == "flagged" { "\\Flagged" } else { "\\Seen" };
        let value = item["value"].as_bool().unwrap_or(true);
        let outcome = inner.read().unwrap().set_remote_flag_checked(id, flag, value);
        match outcome {
            Ok(FlagOutcome::Stored) => applied += 1,
            Ok(FlagOutcome::AlreadySet) => already += 1,
            Ok(FlagOutcome::Missing) => {
                let subject = db_arc
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|db| db.messages().get_by_id(id).ok().flatten()))
                    .map(|rec| message_row_json(&rec)["subject"].as_str().unwrap_or("").to_string())
                    .unwrap_or_default();
                conflicts.push(serde_json::json!({
                    "message_id": id, "subject": subject, "flag": item["flag"], "value": value,
                }));
            }
            Err(e)
                if e.message_key == "app.offline"
                    || matches!(
                        e.code.as_str(),
                        "NETWORK_UNAVAILABLE" | "AUTH_REQUIRED" | "AUTH_REJECTED" | "TOKEN_EXPIRED"
                    ) =>
            {
                remaining.extend(items[i..].iter().cloned());
                break;
            }
            Err(_) => failed += 1,
        }
    }
    if let Ok(guard) = db_arc.lock()
        && let Some(db) = guard.as_ref()
    {
        let _ = save_pending_flags(db, &remaining);
    }
    serde_json::json!({
        "applied": applied, "already": already, "failed": failed,
        "remaining": remaining.len(), "conflicts": conflicts,
    })
}

/// Read / star change (§4.3, §6.4): on the server first, then in the cache.
/// Without a connection the change is stored as pending ("pending") and
/// applied when the application is online again; a refusal by the server is
/// an error and changes nothing locally.
fn change_flag(
    db_arc: &Arc<Mutex<Option<Database>>>,
    inner: &Arc<RwLock<EasyMailCore>>,
    message_id: &str,
    flag: &str,
    value: bool,
) -> CoreResult<&'static str> {
    let imap_flag = match flag {
        "seen" => "\\Seen",
        "flagged" => "\\Flagged",
        _ => return Err(CoreError::new_code(ErrorCode::InternalError, "flag.unknown")),
    };
    note_local_flag_change(message_id);
    let status = match inner.read().unwrap().set_remote_flag(message_id, imap_flag, value) {
        Ok(()) => "done",
        Err(e) if e.message_key == "app.offline" || e.code == "NETWORK_UNAVAILABLE" => "pending",
        Err(e) => return Err(e),
    };
    let guard = db_arc.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "flag.save_failed"))?;
    if let Some(db) = guard.as_ref() {
        db.set_message_flag(message_id, imap_flag, value)?;
        if status == "pending" {
            add_pending_flag(db, message_id, flag, value)?;
        }
    }
    Ok(status)
}

/// Apply pending flags off the GUI thread and report the result as an event.
fn spawn_pending_flag_sync(db_arc: Arc<Mutex<Option<Database>>>, inner: Arc<RwLock<EasyMailCore>>) {
    let has_pending =
        db_arc.lock().ok().and_then(|g| g.as_ref().map(|db| !load_pending_flags(db).is_empty())).unwrap_or(false);
    if !has_pending {
        return;
    }
    let _ = std::thread::Builder::new().name("easymail-pending-flags".into()).spawn(move || {
        let report = apply_pending_flags(&db_arc, &inner);
        inner
            .read()
            .unwrap()
            .push_event(easymail_core::EventEnvelope::new("flags.pending_applied", None).with_payload(report));
    });
}

/// Write a whole file through a temporary file in the same directory, so an
/// interrupted export never leaves a half-written file under the final name.
/// Stored messages per kind of folder of one account, for the diagnostic
/// report: special folders by role, all other folders only as a sum (their
/// names can be personal and are not shown).
fn folder_breakdown(db: &Database, account_id: &str) -> String {
    let folders = db.folders().list_by_account(account_id).unwrap_or_default();
    let count = |fid: &str| -> i64 {
        db.connection()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE account_id = ?1 AND folder_id = ?2;",
                [account_id, fid],
                |row| row.get(0),
            )
            .unwrap_or(0)
    };
    let roles: [(&str, &str); 6] = [
        ("\\Inbox", "Doručená"),
        ("\\Sent", "Odeslaná"),
        ("\\Trash", "Koš"),
        ("\\Junk", "Nevyžádaná"),
        ("\\Drafts", "Koncepty"),
        ("\\All", "Všechny zprávy"),
    ];
    let mut parts: Vec<String> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for (flag, label) in roles {
        let found = folders.iter().find(|f| {
            f.special_use.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(flag))
                || (flag == "\\Inbox" && f.remote_name.eq_ignore_ascii_case("INBOX"))
        });
        match found {
            Some(f) => {
                used.insert(f.id.clone());
                parts.push(format!("{label} {}", count(&f.id)));
            }
            None => parts.push(format!("{label}: složka nenalezena")),
        }
    }
    let others: Vec<&FolderRecord> = folders.iter().filter(|f| !used.contains(&f.id)).collect();
    let noselect = others.iter().filter(|f| f.sync_state == "noselect").count();
    let other_messages: i64 = others.iter().map(|f| count(&f.id)).sum();
    let other_with_mail = others.iter().filter(|f| count(&f.id) > 0).count();
    parts.push(format!(
        "ostatní složky {} (z toho jen podsložky {}, se zprávami {}), zpráv {}",
        others.len(),
        noselect,
        other_with_mail,
        other_messages
    ));
    format!("Zprávy podle složek: {}", parts.join(", "))
}

/// Text of the diagnostic report. Contains no secrets, no message content and
/// no e-mail addresses (account names are not included; anything that looks
/// like an address is shortened as a last safeguard).
fn build_diagnostic_report(db: Option<&Database>, app_version: &str, offline: bool, log_lines: &[String]) -> String {
    use std::fmt::Write as _;
    let mut r = String::new();
    let yes_no = |b: bool| if b { "ano" } else { "ne" };
    let _ = writeln!(r, "EasyMail – diagnostické informace");
    let _ = writeln!(r, "Vytvořeno: {}", chrono::Utc::now().to_rfc3339());
    let _ = writeln!(r, "Verze aplikace: {}", if app_version.is_empty() { "neznámá" } else { app_version });
    let _ = writeln!(r, "Verze jádra: {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(r, "Systém: {} {}", std::env::consts::OS, std::env::consts::ARCH);
    let _ = writeln!(r, "Režim offline: {}", yes_no(offline));
    let Some(db) = db else {
        let _ = writeln!(r, "Databáze: není otevřená");
        return easymail_core::logging::mask_emails(&r);
    };
    let conn = db.connection();
    let schema: i64 =
        conn.query_row("SELECT COALESCE(MAX(version), 0) FROM schema_migrations;", [], |row| row.get(0)).unwrap_or(-1);
    let _ = writeln!(r, "Verze schématu databáze: {schema}");
    let _ = writeln!(r, "Neodeslané změny příznaků: {}", load_pending_flags(db).len());
    let accounts = db.accounts().list().unwrap_or_default();
    let _ = writeln!(r, "Účty: {}", accounts.len());
    let server = |cfg: &str| {
        let v: serde_json::Value = serde_json::from_str(cfg).unwrap_or_default();
        let protocol = v.get("protocol").and_then(|p| p.as_str()).map(|p| format!("{p}, ")).unwrap_or_default();
        format!(
            "{}:{} ({protocol}{})",
            v.get("host").and_then(|h| h.as_str()).unwrap_or("?"),
            v.get("port").map(|p| p.to_string()).unwrap_or_else(|| "?".into()),
            v.get("tls").and_then(|t| t.as_str()).unwrap_or("?"),
        )
    };
    for (i, a) in accounts.iter().enumerate() {
        let folders = db.folders().list_by_account(&a.id).map(|f| f.len()).unwrap_or(0);
        let messages: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages WHERE account_id = ?1;", [&a.id], |row| row.get(0))
            .unwrap_or(0);
        let _ = writeln!(
            r,
            "  Účet {}: poskytovatel={}, přihlášení={}, stav={}, IMAP={}, SMTP={}, složky={}, zprávy v mezipaměti={}",
            i + 1,
            a.provider,
            a.auth_method,
            a.status,
            server(&a.imap_config),
            server(&a.smtp_config),
            folders,
            messages
        );
        let _ = writeln!(r, "    {}", folder_breakdown(db, &a.id));
    }
    let mut states: Vec<(String, i64)> = Vec::new();
    if let Ok(mut stmt) = conn.prepare("SELECT state, COUNT(*) FROM outbox GROUP BY state ORDER BY state;")
        && let Ok(rows) = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
    {
        states = rows.flatten().collect();
    }
    let queue = if states.is_empty() {
        "prázdná".to_string()
    } else {
        states.iter().map(|(s, n)| format!("{s}={n}")).collect::<Vec<_>>().join(", ")
    };
    let _ = writeln!(r, "Fronta k odeslání: {queue}");
    let _ = writeln!(r);
    let _ = writeln!(r, "Poslední záznamy protokolu ({}):", log_lines.len());
    for line in log_lines {
        let _ = writeln!(r, "{line}");
    }
    let _ = writeln!(r);
    let _ = writeln!(
        r,
        "Zpráva neobsahuje hesla, tokeny, klíč databáze, předměty ani texty zpráv; e-mailové adresy jsou zkrácené."
    );
    easymail_core::logging::mask_emails(&r)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let tmp = path.with_extension("easymail-tmp");
    std::fs::write(&tmp, bytes).map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "export.write_failed"))?;
    std::fs::rename(&tmp, path).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        CoreError::new_code(ErrorCode::StorageCorrupt, "export.write_failed")
    })
}

fn outcome_json(outcome: &imap_ops::RemoteOutcome) -> String {
    let text = match outcome {
        imap_ops::RemoteOutcome::Done => "done",
        imap_ops::RemoteOutcome::MarkedDeleted => "marked_deleted",
    };
    serde_json::json!({ "outcome": text }).to_string()
}

fn core_error_to_pyerr(e: &CoreError) -> PyErr {
    Python::attach(|py| {
        let err = PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}: {}", e.code, e.message_key));
        let value = err.value(py);
        let _ = value.setattr("code", e.code.as_str());
        let _ = value.setattr("message_key", e.message_key.as_str());
        let _ = value.setattr("retryable", e.retryable);
        let _ = value.setattr("retry_after", e.retry_after);
        let _ = value.setattr("correlation_id", e.correlation_id.as_str());
        err
    })
}

fn parse_params(params_json: Option<&str>) -> PyResult<serde_json::Value> {
    match params_json {
        Some(s) => serde_json::from_str(s)
            .map_err(|_| PyErr::new::<pyo3::exceptions::PyValueError, _>("params_json must be a valid JSON value")),
        None => Ok(serde_json::json!({})),
    }
}

/// Python-facing facade for EasyMailCore.
#[pyclass]
pub struct EasyMailCorePy {
    /// Read lock for all regular calls (they take `&self` and may run network
    /// I/O); write lock only for start/shutdown. A slow server can therefore
    /// never block `poll_events` on the GUI thread (§3.2, §10.5).
    inner: Arc<RwLock<EasyMailCore>>,
    database: Arc<Mutex<Option<Database>>>,
    db_path: String,
    /// Events are persisted by a background thread, never on the GUI thread.
    persist_tx: Mutex<Option<std::sync::mpsc::Sender<easymail_core::EventEnvelope>>>,
    persist_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The application's rotating log files (§16); set by `start`.
    log_sink: Mutex<Option<Arc<RotatingFileSink>>>,
    /// Logger of the log files, also for errors reported by the UI.
    logger: Mutex<Option<Arc<Logger>>>,
}

#[pymethods]
impl EasyMailCorePy {
    #[new]
    #[pyo3(signature = (database_path = None))]
    fn new(database_path: Option<String>) -> Self {
        let effective_path = database_path.unwrap_or_else(|| get_default_database_path().to_string_lossy().to_string());
        let config = CoreConfig { database_path: effective_path.clone() };
        let database: Arc<Mutex<Option<Database>>> = Arc::new(Mutex::new(None));
        let core = EasyMailCore::new(config).with_outbox_store(Arc::new(DbOutboxStore { database: database.clone() }));
        Self {
            inner: Arc::new(RwLock::new(core)),
            database,
            db_path: effective_path,
            persist_tx: Mutex::new(None),
            persist_thread: Mutex::new(None),
            log_sink: Mutex::new(None),
            logger: Mutex::new(None),
        }
    }

    /// Start the backend: unlock the encrypted database and start the runtime.
    ///
    /// Raises `RuntimeError` (with `code` / `message_key` attributes) when the OS
    /// credential store or the encrypted database cannot be used. There is no
    /// silent fallback (§5.1, §5.4).
    fn start(&self, py: Python<'_>) -> PyResult<()> {
        if self.db_path == ":memory:" {
            return self.inner.write().unwrap().start().map_err(|e| core_error_to_pyerr(&e));
        }

        let db_path = self.db_path.clone();
        let opened = py.detach(|| open_encrypted_storage(&db_path));
        let db = opened.map_err(|e| core_error_to_pyerr(&e))?;
        let accounts = db.accounts().list().unwrap_or_default();
        let sent_folders: std::collections::HashMap<String, String> = accounts
            .iter()
            .filter_map(|a| {
                let folders = db.folders().list_by_account(&a.id).ok()?;
                let sent = folders.into_iter().find(|f| f.special_use.as_deref() == Some("\\Sent"))?;
                Some((a.id.clone(), sent.remote_name))
            })
            .collect();
        *self.database.lock().unwrap() = Some(db);

        // Persistence worker: batches events and writes them off the GUI thread.
        let (tx, rx) = std::sync::mpsc::channel::<easymail_core::EventEnvelope>();
        let db_arc = self.database.clone();
        let inner_arc = self.inner.clone();
        let handle = std::thread::Builder::new()
            .name("easymail-persist".to_string())
            .spawn(move || {
                // New unread inbox mail stored since the last finished sync:
                // reported once the sync ends, so the sound plays after all of it.
                let mut new_mail = NewMailTally::default();
                while let Ok(first) = rx.recv() {
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                    }
                    let mut work = Vec::new();
                    let mut removed_events = Vec::new();
                    let mut renamed_events = Vec::new();
                    let mut broken_rules = Vec::new();
                    let mut flag_events = Vec::new();
                    if let Ok(mut guard) = db_arc.lock()
                        && let Some(ref mut db) = *guard
                    {
                        let fresh = persist_events(db, &batch);
                        new_mail.add(&fresh);
                        // After the headers of the same batch: new messages are stored first.
                        for evt in batch.iter().filter(|e| e.event_type == "folder.flags") {
                            if let Some(payload) = apply_flag_state(db, evt) {
                                flag_events.push(payload);
                            }
                        }
                        if !fresh.is_empty() {
                            let (runnable, broken) = split_broken_rules(db, load_rules(db));
                            work = rule_work(&runnable, &fresh);
                            // Only report broken rules that would have matched this mail.
                            broken_rules = broken
                                .into_iter()
                                .filter(|r| !rule_work(std::slice::from_ref(r), &fresh).is_empty())
                                .map(|r| serde_json::json!({ "rule_id": r.id, "name": r.name }))
                                .collect();
                        }
                        for evt in batch.iter().filter(|e| e.event_type == "folders.discovered") {
                            // Renames first: their old folders must not be reported as removed.
                            if let Some(payload) = apply_folder_renames(db, evt) {
                                renamed_events.push(payload);
                            }
                            if let Some(payload) = prune_unlisted_folders(db, evt) {
                                removed_events.push(payload);
                            }
                        }
                    }
                    let sync_ended =
                        batch.iter().any(|e| matches!(e.event_type.as_str(), "sync.completed" | "sync.failed"));
                    if let Some(payload) = sync_ended.then(|| new_mail.take()).flatten() {
                        inner_arc
                            .read()
                            .unwrap()
                            .push_event(easymail_core::EventEnvelope::new("mail.new", None).with_payload(payload));
                    }
                    if !broken_rules.is_empty() {
                        inner_arc.read().unwrap().push_event(
                            easymail_core::EventEnvelope::new("rule.target_missing", None)
                                .with_payload(serde_json::json!({ "rules": broken_rules })),
                        );
                    }
                    for payload in flag_events {
                        inner_arc.read().unwrap().push_event(
                            easymail_core::EventEnvelope::new("messages.flags_updated", None).with_payload(payload),
                        );
                    }
                    for payload in renamed_events {
                        inner_arc.read().unwrap().push_event(
                            easymail_core::EventEnvelope::new("folders.renamed", None).with_payload(payload),
                        );
                    }
                    for payload in removed_events {
                        inner_arc.read().unwrap().push_event(
                            easymail_core::EventEnvelope::new("folders.removed", None).with_payload(payload),
                        );
                    }
                    // Outside the database lock: the actions run on the core runtime.
                    if !work.is_empty() {
                        inner_arc.read().unwrap().run_rule_actions(work);
                    }
                    // Folder lists are stored now: the UI may rebuild its tree from the database.
                    for evt in batch.iter().filter(|e| e.event_type == "folders.discovered") {
                        inner_arc.read().unwrap().push_event(
                            easymail_core::EventEnvelope::new("folders.updated", None)
                                .with_account_id(evt.account_id.clone().unwrap_or_default())
                                .with_payload(serde_json::json!({ "account_id": evt.account_id })),
                        );
                    }
                }
            })
            .ok();
        *self.persist_tx.lock().unwrap() = Some(tx);
        *self.persist_thread.lock().unwrap() = handle;

        // The runtime must run before commands are accepted (`core.not_started`).
        self.inner.write().unwrap().start().map_err(|e| core_error_to_pyerr(&e))?;

        // Load persisted accounts into the core (credentials stay in the OS store).
        let core = self.inner.read().unwrap();
        for acc in accounts {
            let imap_cfg: serde_json::Value = serde_json::from_str(&acc.imap_config).unwrap_or(serde_json::json!({}));
            let smtp_cfg: serde_json::Value = serde_json::from_str(&acc.smtp_config).unwrap_or(serde_json::json!({}));
            // No password here: the core reads it from the OS credential store.
            let params = serde_json::json!({
                "id": acc.id,
                "email_address": acc.email_address,
                "display_name": acc.display_name,
                "provider": acc.provider,
                "auth_method": acc.auth_method,
                "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("imap.seznam.cz"),
                "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                "imap_tls": imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or(""),
                "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("smtp.seznam.cz"),
                "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                "smtp_tls": smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or(""),
                "username": imap_cfg.get("username").and_then(|v| v.as_str()).unwrap_or(""),
                "incoming_protocol": imap_cfg.get("protocol").and_then(|v| v.as_str()).unwrap_or("imap"),
                // Register only; the UI starts an incremental sync afterwards.
                "register_only": true,
                "known_folders": { "sent": sent_folders.get(&acc.id).cloned().unwrap_or_default() },
            });
            let _ = core.execute(CommandDto { command_type: "account.create".to_string(), params });
        }

        // Structured log files with rotation (§16): every backend event from now on.
        let sink = Arc::new(RotatingFileSink::in_dir(get_easymail_app_dir().join("logs")));
        let logger = Arc::new(Logger::with_sink(LogLevel::Info, sink.clone()));
        let mut started = LogEvent::new(LogLevel::Info, "app", "app.started", Uuid::new_v4().to_string(), "");
        let _ = started.add_param("os", std::env::consts::OS);
        logger.log(&started);
        core.set_logger(logger.clone());
        *self.logger.lock().unwrap() = Some(logger);
        *self.log_sink.lock().unwrap() = Some(sink);

        // Resume the outgoing queue: interrupted sends become DELIVERY_UNKNOWN,
        // queued messages are sent; nothing is sent twice (§7.1, §29 step 10).
        core.restore_outbox().map_err(|e| core_error_to_pyerr(&e))?;
        drop(core);
        // Flag changes made offline in an earlier session.
        spawn_pending_flag_sync(self.database.clone(), self.inner.clone());
        Ok(())
    }

    /// Delete account and clean up database, credentials (OS store, via core) and core state.
    pub fn delete_account(&self, py: Python<'_>, account_id: String) -> PyResult<bool> {
        let acc_id = account_id.trim().to_string();
        let db_opt = self.database.clone();

        // 1. Delete from SQLite database
        py.detach(|| {
            if let Ok(guard) = db_opt.lock()
                && let Some(ref db) = *guard
            {
                let _ = db.delete_account(&acc_id);
            }
        });

        // 2. Delete from inner core and secret store
        let inner_c = self.inner.clone();
        let res = py.detach(move || inner_c.read().unwrap().delete_account(&acc_id));

        res.map(|_| true).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Alias for delete_account.
    pub fn remove_account(&self, py: Python<'_>, account_id: String) -> PyResult<bool> {
        self.delete_account(py, account_id)
    }

    /// Whether a credential is stored for the account (by id or e-mail).
    /// The secret itself never crosses the FFI boundary (§3.1, §5.2).
    pub fn has_account_credential(&self, account_id_or_email: &str) -> bool {
        let trimmed = account_id_or_email.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut email = trimmed.to_string();
        if let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
            && let Ok(Some(acc)) = db.accounts().get_by_id(trimmed)
        {
            email = acc.email_address;
        }
        let store = create_default_secret_store();
        account_has_credential(store.as_ref(), trimmed, &email)
    }

    #[pyo3(signature = (command_type, params_json = None))]
    fn execute(&self, command_type: String, params_json: Option<String>) -> PyResult<String> {
        let mut params = parse_params(params_json.as_deref())?;

        if command_type == "account.delete" || command_type == "account.remove" {
            let acct_id = params.get("id").or_else(|| params.get("account_id")).and_then(|v| v.as_str()).unwrap_or("");
            if !acct_id.is_empty()
                && let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                let _ = db.delete_account(acct_id);
            }
        }

        // Intercept contact saving to persist directly into SQLite
        if command_type == "contact.create" || command_type == "contact.update" {
            let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let email =
                params.get("email_address").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");
            let name =
                params.get("display_name").or_else(|| params.get("name")).and_then(|v| v.as_str()).unwrap_or(email);
            let notes = params.get("user_notes").or_else(|| params.get("notes")).and_then(|v| v.as_str()).unwrap_or("");

            if !email.is_empty()
                && let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                let new_id = Uuid::new_v4().to_string();
                let id = if id.trim().is_empty() { new_id.as_str() } else { id };
                db.save_contact(id, name, email, notes).map_err(|e| core_error_to_pyerr(&e))?;
                if let Some(fav) = params.get("is_favorite").and_then(|v| v.as_bool()) {
                    db.set_contact_favorite(email, fav).map_err(|e| core_error_to_pyerr(&e))?;
                }
            }
        }

        if command_type == "contact.delete" {
            let id = params.get("id").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");
            if !id.is_empty()
                && let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                // A failed delete is reported: the address book must not show
                // a contact as removed while it is still stored.
                db.delete_contact(id).map_err(|e| core_error_to_pyerr(&e))?;
            }
        }

        // Drafts are stored in the encrypted database first; the save is reported
        // as failed (and nothing is acknowledged) when that write fails (§12).
        if command_type == "composer.save_draft" {
            let draft_id = params
                .get("draft_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            if let Some(obj) = params.as_object_mut() {
                obj.insert("draft_id".to_string(), serde_json::json!(draft_id));
            }
            let guard = self.database.lock().map_err(|_| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "draft.save_failed"))
            })?;
            let db = guard.as_ref().ok_or_else(|| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "draft.save_failed"))
            })?;
            persist_draft(db, &draft_id, &params).map_err(|e| core_error_to_pyerr(&e))?;
        }

        if command_type == "composer.delete_draft" {
            let draft_id = params.get("draft_id").and_then(|v| v.as_str()).unwrap_or("");
            if !draft_id.is_empty() {
                let guard = self.database.lock().map_err(|_| {
                    core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "draft.delete_failed"))
                })?;
                if let Some(ref db) = *guard {
                    db.drafts().delete(draft_id).map_err(|e| core_error_to_pyerr(&e))?;
                }
            }
        }

        // Intercept message flag & delete commands to update SQLite immediately
        if command_type == "message.mark_read" || command_type == "message.set_read" {
            let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let is_read = params.get("is_read").and_then(|v| v.as_bool()).unwrap_or(true);
            if !msg_id.is_empty()
                && let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                let _ = db.set_message_flag(msg_id, "\\Seen", is_read);
            }
        }

        if command_type == "message.set_flagged" {
            let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let is_flagged = params.get("is_flagged").and_then(|v| v.as_bool()).unwrap_or(true);
            if !msg_id.is_empty()
                && let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                let _ = db.set_message_flag(msg_id, "\\Flagged", is_flagged);
            }
        }

        // Incremental sync: tell the core what is already stored, per account and
        // folder with its UIDVALIDITY, so nothing is downloaded twice (§4.2).
        // Folder inventory for every sync: stored names, and folders with cached
        // mail and their UIDVALIDITY (rename detection, §4.2).
        if matches!(command_type.as_str(), "sync.all" | "sync.account" | "sync.folder")
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            let ids: Vec<String> = match params.get("account_id").and_then(|v| v.as_str()) {
                Some(id) if command_type != "sync.all" => vec![id.to_string()],
                _ => db.accounts().list().unwrap_or_default().into_iter().map(|a| a.id).collect(),
            };
            let mut inventory = serde_json::Map::new();
            for id in ids {
                let folders = db.folders().list_by_account(&id).unwrap_or_default();
                let cached: Vec<serde_json::Value> = folders
                    .iter()
                    .filter_map(|f| {
                        let (uv, _) = db.messages().known_folder_state(&id, &f.id).ok().flatten()?;
                        Some(serde_json::json!({ "name": f.remote_name, "uidvalidity": uv }))
                    })
                    .collect();
                let names: Vec<&str> = folders.iter().map(|f| f.remote_name.as_str()).collect();
                inventory.insert(id.clone(), serde_json::json!({ "names": names, "cached": cached }));
            }
            if let Some(obj) = params.as_object_mut() {
                obj.insert("folder_inventory".to_string(), serde_json::Value::Object(inventory));
            }
        }

        // Opening Sent (`role: "sent"`): the stored Sent state, under its role key.
        if command_type == "sync.folder"
            && params.get("role").and_then(|v| v.as_str()) == Some(imap_folders::ROLE_SENT)
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            let account = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let known = known_sync_state(db, std::slice::from_ref(&account));
            if let Some(obj) = params.as_object_mut() {
                obj.insert("known".to_string(), known);
            }
        }

        // On-demand folder (Trash, Junk, custom): what is stored for that folder.
        if command_type == "sync.folder" && params.get("folder").and_then(|v| v.as_str()).is_some_and(|f| !f.is_empty())
        {
            let account = params.get("account_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let folder = params.get("folder").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if let Ok(guard) = self.database.lock()
                && let Some(ref db) = *guard
            {
                let fid = deterministic_folder_id(&account, &folder);
                let mut state = serde_json::Map::new();
                if let Ok(Some((uidvalidity, uids))) = db.messages().known_folder_state(&account, &fid) {
                    let refresh = db.messages().uids_missing_header_fields(&account, &fid, 2000).unwrap_or_default();
                    state.insert(
                        folder.clone(),
                        serde_json::json!({ "uidvalidity": uidvalidity, "uids": uids, "refresh": refresh }),
                    );
                }
                if let Some(obj) = params.as_object_mut() {
                    obj.insert("known".to_string(), serde_json::json!({ account: state }));
                }
            }
        }

        if (command_type == "sync.all" || command_type == "sync.account" || command_type == "account.create")
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            let explicit = params
                .get("account_id")
                .or_else(|| params.get("id"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    params
                        .get("email_address")
                        .and_then(|v| v.as_str())
                        .filter(|_| command_type == "account.create")
                        .map(|e| deterministic_account_id(&e.to_ascii_lowercase()))
                });
            let ids: Vec<String> = match explicit {
                Some(id) if command_type != "sync.all" => vec![id],
                _ => db.accounts().list().unwrap_or_default().into_iter().map(|a| a.id).collect(),
            };
            let known = known_sync_state(db, &ids);
            if let Some(obj) = params.as_object_mut() {
                obj.insert("known".to_string(), known);
            }
        }

        // POP3 message: fetched by its UIDL, which the database keeps.
        if command_type == "message.get_body"
            && params.get("pop3_uidl").is_none()
            && let Some(id) = params.get("message_id").and_then(|v| v.as_str()).map(str::to_string)
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
            && let Some(uidl) = stored_pop3_uidl(db, &id)
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert("pop3_uidl".to_string(), serde_json::json!(uidl));
        }

        let cmd = CommandDto { command_type, params };
        self.inner.read().unwrap().execute(cmd).map_err(|e| core_error_to_pyerr(&e))
    }

    fn cancel(&self, request_id: String) -> PyResult<()> {
        self.inner.read().unwrap().cancel(&request_id).map_err(|e| core_error_to_pyerr(&e))
    }

    fn poll_events(&self, py: Python<'_>, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelopePy> {
        let inner = self.inner.clone();
        let events = py.detach(move || inner.read().unwrap().poll_events(max_items, timeout_ms));
        if !events.is_empty()
            && let Ok(guard) = self.persist_tx.lock()
            && let Some(tx) = guard.as_ref()
        {
            for evt in &events {
                let _ = tx.send(evt.clone());
            }
        }
        events.into_iter().map(EventEnvelopePy::from).collect()
    }

    #[pyo3(signature = (query_type, params_json = None))]
    fn query(&self, query_type: String, params_json: Option<String>) -> PyResult<String> {
        let params = parse_params(params_json.as_deref())?;

        if query_type == "account.list"
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
            && let Ok(records) = db.accounts().list()
            && !records.is_empty()
        {
            let store = create_default_secret_store();
            let mut accs = Vec::new();
            for r in records {
                let imap_cfg: serde_json::Value = serde_json::from_str(&r.imap_config).unwrap_or(serde_json::json!({}));
                let smtp_cfg: serde_json::Value = serde_json::from_str(&r.smtp_config).unwrap_or(serde_json::json!({}));

                // Never return the secret; only whether one exists.
                let has_credential = account_has_credential(store.as_ref(), &r.id, &r.email_address);

                accs.push(serde_json::json!({
                    "id": r.id,
                    "provider": r.provider,
                    "display_name": r.display_name,
                    "email_address": r.email_address,
                    "has_credential": has_credential,
                    "status": r.status,
                    "auth_method": r.auth_method,
                    "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                    "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                    "imap_tls": imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                    "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                    "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                    "smtp_tls": smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                    "username": imap_cfg.get("username").and_then(|v| v.as_str()).unwrap_or(""),
                    "incoming_protocol": imap_cfg.get("protocol").and_then(|v| v.as_str()).unwrap_or("imap"),
                }));
            }
            return Ok(serde_json::to_string(&accs).unwrap_or_else(|_| "[]".to_string()));
        }

        // Drafts come from the encrypted database, so they are there after a restart.
        if query_type == "draft.list" || query_type == "draft.get" {
            let guard = self.database.lock().map_err(|_| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "draft.query_failed"))
            })?;
            if let Some(ref db) = *guard {
                let text = |k: &str| params.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                let value = if query_type == "draft.get" {
                    db.drafts()
                        .get_by_id(text("draft_id").unwrap_or(""))
                        .map_err(|e| core_error_to_pyerr(&e))?
                        .map(|r| draft_record_json(&r))
                        .unwrap_or(serde_json::Value::Null)
                } else {
                    let records = match text("account_id") {
                        Some(acc) => db.drafts().list_by_account(acc),
                        None => db.drafts().list_all(),
                    }
                    .map_err(|e| core_error_to_pyerr(&e))?;
                    serde_json::Value::Array(records.iter().map(draft_record_json).collect())
                };
                return Ok(value.to_string());
            }
        }

        if query_type == "contact.list"
            && let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            // The encrypted database is the only contact store (§4.1).
            let contacts = db.list_contacts().map_err(|e| core_error_to_pyerr(&e))?;
            let favorites = db.favorite_contacts().unwrap_or_default();
            let res: Vec<serde_json::Value> = contacts
                .into_iter()
                .map(|c| {
                    serde_json::json!({
                        "id": c.id,
                        "email_address": c.email,
                        "display_name": c.name,
                        "user_notes": c.notes,
                        "source": "database",
                        "is_favorite": favorites.contains(&c.email),
                    })
                })
                .collect();
            return Ok(serde_json::to_string(&res).unwrap_or_else(|_| "[]".to_string()));
        }

        let q = QueryDto { query_type, params };
        let result = self.inner.read().unwrap().query(q).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(result.to_string())
    }

    #[pyo3(signature = (folder_id = "INBOX", limit = 100000))]
    fn list_messages(&self, py: Python<'_>, folder_id: &str, limit: usize) -> PyResult<String> {
        let db_opt = self.database.clone();
        let requested = folder_id.to_string();
        Ok(py.detach(move || list_messages_json(&db_opt, &requested, limit)))
    }

    /// Body already stored in the local encrypted cache, or `None`. Never contacts
    /// the server, so it is safe to call from the GUI thread (§3.2, §10.5).
    /// Watch the account's inbox with IMAP IDLE (§6.2); `mailbox.changed`
    /// events follow. Returns false when it is already watched.
    fn start_idle(&self, account_id: String) -> PyResult<bool> {
        self.inner.read().unwrap().start_idle(&account_id).map_err(|e| core_error_to_pyerr(&e))
    }

    #[pyo3(signature = (account_id = None))]
    fn stop_idle(&self, account_id: Option<String>) {
        match account_id {
            Some(id) => self.inner.read().unwrap().stop_idle(&id),
            None => self.inner.read().unwrap().stop_all_idle(),
        }
    }

    fn idle_accounts(&self) -> Vec<String> {
        self.inner.read().unwrap().idle_accounts()
    }

    /// Sender authentication (SPF / DKIM / DMARC) recorded when the message
    /// was fetched, as JSON (`verdict`, `short_cs`, `text_cs`, ...), or `None`.
    fn get_message_authentication(&self, message_id: String) -> Option<String> {
        let guard = self.database.lock().ok()?;
        let db = guard.as_ref()?;
        let body = db.messages().get_body(message_id.trim()).ok().flatten()?;
        let meta: serde_json::Value = serde_json::from_str(&body.source_metadata).ok()?;
        meta.get("authentication").filter(|a| a.is_object()).map(|a| a.to_string())
    }

    /// Body and sender authentication of a message from the local cache, for
    /// the GUI thread: never waits. JSON `{"busy": true}` when the database is
    /// in use by another thread (a folder load, a sync batch); then the UI asks
    /// `load_cached_message` from a worker. Otherwise `{"body": text|null,
    /// "authentication": object|null}` (§3.2, §10.5).
    fn peek_cached_message(&self, message_id: String) -> String {
        match self.database.try_lock() {
            Ok(guard) => cached_message_json(guard.as_ref(), &message_id),
            Err(std::sync::TryLockError::WouldBlock) => serde_json::json!({ "busy": true }).to_string(),
            Err(std::sync::TryLockError::Poisoned(_)) => serde_json::json!({ "body": null }).to_string(),
        }
    }

    /// Same as `peek_cached_message`, but waits for the database with the GIL
    /// released. Called from a worker thread only.
    fn load_cached_message(&self, py: Python<'_>, message_id: String) -> String {
        let db = self.database.clone();
        py.detach(move || match db.lock() {
            Ok(guard) => cached_message_json(guard.as_ref(), &message_id),
            Err(_) => serde_json::json!({ "body": null }).to_string(),
        })
    }

    fn get_cached_message_body(&self, message_id: String) -> Option<String> {
        let guard = self.database.lock().ok()?;
        let db = guard.as_ref()?;
        db.messages()
            .get_body(message_id.trim())
            .ok()
            .flatten()
            .and_then(|b| b.text_content)
            .filter(|t| !t.trim().is_empty())
    }

    /// Full-text search over the local encrypted cache (§14). Reads only the
    /// database (never the network) and releases the GIL; the UI still calls
    /// it from a worker thread. Returns a JSON object:
    /// `{messages, total_matches, returned, bodies_not_searched, scope_known, counts_pending}`.
    /// `bodies_not_searched` counts messages in scope whose body is not cached,
    /// so only their headers were searched. With `with_counts = false` only the
    /// first page is read (shown at once); the counts then come from
    /// `search_counts` and `counts_pending` is true (§10.5).
    #[pyo3(signature = (query, folder_id = None, limit = 500, account_id = None, only_unread = false,
                        only_starred = false, with_counts = true))]
    #[allow(clippy::too_many_arguments)]
    fn search_messages(
        &self,
        py: Python<'_>,
        query: String,
        folder_id: Option<String>,
        limit: usize,
        account_id: Option<String>,
        only_unread: bool,
        only_starred: bool,
        with_counts: bool,
    ) -> PyResult<String> {
        let db_opt = self.database.clone();
        let result: Result<serde_json::Value, CoreError> = py.detach(move || {
            let guard =
                db_opt.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "search.db_unavailable"))?;
            let db =
                guard.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "search.db_unavailable"))?;
            let Some(scope) = search_scope_for(db, folder_id.as_deref()) else {
                return Ok(serde_json::json!({
                    "messages": [], "total_matches": 0, "returned": 0,
                    "bodies_not_searched": 0, "scope_known": false, "counts_pending": false,
                }));
            };
            let q = SearchQuery {
                text: query,
                folder: scope,
                account_id: account_id.filter(|a| !a.trim().is_empty()),
                only_unread,
                only_starred,
                limit,
            };
            let page = db.search_page(&q)?;
            let counts = if with_counts { Some(db.search_counts(&q)?) } else { None };
            let msgs: Vec<serde_json::Value> = page.iter().map(message_row_json).collect();
            Ok(serde_json::json!({
                "returned": msgs.len(),
                "messages": msgs,
                "total_matches": counts.map(|c| c.total_matches).unwrap_or(page.len()),
                "bodies_not_searched": counts.map(|c| c.bodies_not_searched).unwrap_or(0),
                "scope_known": true,
                "counts_pending": counts.is_none(),
            }))
        });
        result.map(|v| v.to_string()).map_err(|e| core_error_to_pyerr(&e))
    }

    /// The counts of a search whose first page was read with
    /// `with_counts = false`: `{total_matches, bodies_not_searched, scope_known}`.
    #[pyo3(signature = (query, folder_id = None, account_id = None, only_unread = false, only_starred = false))]
    fn search_counts(
        &self,
        py: Python<'_>,
        query: String,
        folder_id: Option<String>,
        account_id: Option<String>,
        only_unread: bool,
        only_starred: bool,
    ) -> PyResult<String> {
        let db_opt = self.database.clone();
        let result: Result<serde_json::Value, CoreError> = py.detach(move || {
            let guard =
                db_opt.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "search.db_unavailable"))?;
            let db =
                guard.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "search.db_unavailable"))?;
            let Some(scope) = search_scope_for(db, folder_id.as_deref()) else {
                return Ok(serde_json::json!({"total_matches": 0, "bodies_not_searched": 0, "scope_known": false}));
            };
            let counts = db.search_counts(&SearchQuery {
                text: query,
                folder: scope,
                account_id: account_id.filter(|a| !a.trim().is_empty()),
                only_unread,
                only_starred,
                limit: 0,
            })?;
            Ok(serde_json::json!({
                "total_matches": counts.total_matches,
                "bodies_not_searched": counts.bodies_not_searched,
                "scope_known": true,
            }))
        });
        result.map(|v| v.to_string()).map_err(|e| core_error_to_pyerr(&e))
    }

    fn get_or_fetch_message_body(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        if let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
            && let Ok(Some(cached_body)) = db.messages().get_body(&message_id)
            && let Some(text) = cached_body.text_content
            && !text.trim().is_empty()
        {
            return Ok(text);
        }

        let msg_id_c = message_id.clone();
        let inner_c = self.inner.clone();
        let result = py.detach(move || inner_c.read().unwrap().get_or_fetch_message_body(&msg_id_c));
        match result {
            Ok(body) => {
                if !body.trim().is_empty()
                    && let Ok(guard) = self.database.lock()
                    && let Some(ref db) = *guard
                {
                    let rec = MessageBodyRecord {
                        message_id: message_id.clone(),
                        text_content: Some(body.clone()),
                        parsing_state: "parsed".to_string(),
                        content_hash: "".to_string(),
                        source_metadata: "{}".to_string(),
                        created_at: chrono::Utc::now().to_rfc3339(),
                    };
                    let _ = db.messages().save_body(&rec);
                }
                Ok(body)
            }
            Err(e) => Ok(format!("Chyba při načítání textu zprávy: {}", e.message_key)),
        }
    }

    fn list_message_attachments(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        let inner_c = self.inner.clone();
        let result = py.detach(move || inner_c.read().unwrap().list_message_attachments(&message_id));
        match result {
            Ok(list) => Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    fn save_message_attachment(
        &self,
        py: Python<'_>,
        message_id: String,
        attachment_index: usize,
        target_path: String,
    ) -> PyResult<bool> {
        let path = std::path::PathBuf::from(target_path);
        let inner_c = self.inner.clone();
        let result =
            py.detach(move || inner_c.read().unwrap().save_message_attachment(&message_id, attachment_index, &path));
        match result {
            Ok(saved) => Ok(saved),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    fn save_draft(&self, draft_json: String) -> PyResult<String> {
        self.execute("composer.save_draft".to_string(), Some(draft_json))
    }

    fn delete_draft(&self, draft_id: String) -> PyResult<String> {
        let params = serde_json::json!({ "draft_id": draft_id });
        self.execute("composer.delete_draft".to_string(), Some(params.to_string()))
    }

    /// Queue a composed message (the only way to send, §7.1). Returns JSON
    /// `{outbox_id, status, send_delay_seconds}` once the message is stored in
    /// the encrypted database; raises on any error, with nothing queued.
    fn enqueue_outbox(&self, py: Python<'_>, message_json: String) -> PyResult<String> {
        let params = parse_params(Some(&message_json))?;

        // Remember recipients for address autocomplete.
        if let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            for key in ["to", "cc", "bcc"] {
                for recipient in params.get(key).and_then(|v| v.as_array()).into_iter().flatten() {
                    let raw = recipient.as_str().unwrap_or("");
                    let pure = easymail_core::extract_pure_email_address(raw);
                    if pure.contains('@') {
                        let _ = db.save_contact(&Uuid::new_v4().to_string(), raw, &pure, "");
                    }
                }
            }
        }

        let inner = self.inner.clone();
        let item = py
            .detach(move || inner.read().unwrap().enqueue_outbox(&params, None))
            .map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::json!({
            "outbox_id": item.id,
            "status": item.state.as_str(),
            "send_delay_seconds": item.send_delay_seconds,
        })
        .to_string())
    }

    fn cancel_outbox(&self, outbox_id: String) -> PyResult<String> {
        let params = serde_json::json!({ "outbox_id": outbox_id });
        self.execute("outbox.cancel_send".to_string(), Some(params.to_string()))
    }

    /// Delete a message (§4.3): to the account's Trash, or permanently when
    /// `permanent` (the UI has confirmed it). The server operation runs first;
    /// the local cache record is removed only after the server confirmed it.
    /// Raises on any failure, with nothing changed locally. Returns JSON
    /// `{"outcome": "done" | "marked_deleted"}`.
    #[pyo3(signature = (message_id, permanent = false))]
    fn delete_message(&self, py: Python<'_>, message_id: String, permanent: bool) -> PyResult<String> {
        let op = if permanent {
            RemoteMessageOp::Permanent
        } else {
            let account = imap_folders::parse_message_ref(&message_id).account_id.unwrap_or_default();
            let trash = self
                .database
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|db| special_folder(db, &account, "\\Trash")));
            RemoteMessageOp::Trash { trash }
        };
        self.remote_message_op(py, message_id, op)
    }

    /// Move or copy a message to `target_folder` (encoded remote name, from
    /// `list_folders`). A moved message's local record is removed after the
    /// server confirmed the move; a copy changes nothing locally.
    #[pyo3(signature = (message_id, target_folder, is_copy = false))]
    fn move_message(
        &self,
        py: Python<'_>,
        message_id: String,
        target_folder: String,
        is_copy: bool,
    ) -> PyResult<String> {
        let op = if is_copy {
            RemoteMessageOp::Copy { target: target_folder }
        } else {
            RemoteMessageOp::Move { target: target_folder }
        };
        self.remote_message_op(py, message_id, op)
    }

    /// Folders of an account as discovered by the last sync (JSON list).
    fn list_folders(&self, account_id: String) -> PyResult<String> {
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "folder.query_failed")))?;
        let Some(db) = guard.as_ref() else { return Ok("[]".to_string()) };
        let folders = db.folders().list_by_account(&account_id).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::Value::Array(folders.iter().map(folder_json).collect()).to_string())
    }

    /// Create a folder on the server and record it locally. Returns the folder JSON.
    #[pyo3(signature = (account_id, name, parent = None))]
    fn create_folder(
        &self,
        py: Python<'_>,
        account_id: String,
        name: String,
        parent: Option<String>,
    ) -> PyResult<String> {
        let inner = self.inner.clone();
        let acc = account_id.clone();
        let parent_c = parent.clone();
        let remote = py
            .detach(move || inner.read().unwrap().create_remote_folder(&acc, &name, parent_c.as_deref()))
            .map_err(|e| core_error_to_pyerr(&e))?;
        let now = chrono::Utc::now().to_rfc3339();
        let rec = FolderRecord {
            id: deterministic_folder_id(&account_id, &remote),
            parent_id: parent.as_deref().filter(|p| !p.is_empty()).map(|p| deterministic_folder_id(&account_id, p)),
            account_id,
            remote_name: remote,
            special_use: None,
            uidvalidity: None,
            sync_state: "created".to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        if let Ok(guard) = self.database.lock()
            && let Some(db) = guard.as_ref()
        {
            db.folders().upsert(&rec).map_err(|e| core_error_to_pyerr(&e))?;
        }
        Ok(folder_json(&rec).to_string())
    }

    /// Delete an ordinary folder on the server (the user confirmed it), then
    /// its cached messages. JSON `{remote_name, display_name, cached_messages, rules}`;
    /// `rules`: move rules that targeted it (they no longer run).
    fn delete_folder(&self, py: Python<'_>, account_id: String, remote_name: String) -> PyResult<String> {
        {
            let guard = self.database.lock().unwrap();
            if let Some(db) = guard.as_ref() {
                editable_folder(db, &account_id, &remote_name).map_err(|e| core_error_to_pyerr(&e))?;
            }
        }
        let inner = self.inner.clone();
        let (acc, name) = (account_id.clone(), remote_name.clone());
        py.detach(move || inner.read().unwrap().delete_remote_folder(&acc, &name))
            .map_err(|e| core_error_to_pyerr(&e))?;
        let guard = self.database.lock().unwrap();
        let Some(db) = guard.as_ref() else { return Ok("{}".to_string()) };
        let listed: HashSet<String> = db
            .folders()
            .list_by_account(&account_id)
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.remote_name)
            .filter(|n| n != &remote_name)
            .chain(std::iter::once("INBOX".to_string()))
            .collect();
        let removed = db.prune_folders(&account_id, &listed).map_err(|e| core_error_to_pyerr(&e))?;
        let cached: i64 = removed.iter().filter(|r| r.remote_name == remote_name).map(|r| r.cached_messages).sum();
        let rules = load_rules(db)
            .iter()
            .filter(|r| {
                r.account_id.as_deref() == Some(account_id.as_str())
                    && matches!(&r.action, rules::RuleAction::Move { folder } if folder == &remote_name)
            })
            .count();
        Ok(serde_json::json!({
            "remote_name": remote_name,
            "display_name": imap_folders::decode_imap_utf7(&remote_name),
            "cached_messages": cached,
            "rules": rules,
        })
        .to_string())
    }

    /// Rename an ordinary folder on the server; its cached messages and the
    /// rules that move mail there follow. JSON as one `folders.renamed` entry.
    fn rename_folder(
        &self,
        py: Python<'_>,
        account_id: String,
        remote_name: String,
        new_name: String,
    ) -> PyResult<String> {
        let old = {
            let guard = self.database.lock().unwrap();
            match guard.as_ref() {
                Some(db) => Some(editable_folder(db, &account_id, &remote_name).map_err(|e| core_error_to_pyerr(&e))?),
                None => None,
            }
        };
        let inner = self.inner.clone();
        let (acc, from) = (account_id.clone(), remote_name.clone());
        let to = py
            .detach(move || inner.read().unwrap().rename_remote_folder(&acc, &from, &new_name))
            .map_err(|e| core_error_to_pyerr(&e))?;
        let unchanged = serde_json::json!({ "from": remote_name, "to": to, "messages": 0, "rules": 0,
            "from_display": imap_folders::decode_imap_utf7(&remote_name), "to_display": imap_folders::decode_imap_utf7(&to) });
        let (Some(old), true) = (old, to != remote_name) else { return Ok(unchanged.to_string()) };
        let guard = self.database.lock().unwrap();
        let Some(db) = guard.as_ref() else { return Ok(unchanged.to_string()) };
        let now = chrono::Utc::now().to_rfc3339();
        let new_folder = FolderRecord {
            id: deterministic_folder_id(&account_id, &to),
            remote_name: to.clone(),
            created_at: now.clone(),
            updated_at: now,
            ..old
        };
        db.folders().upsert(&new_folder).map_err(|e| core_error_to_pyerr(&e))?;
        let report = rename_cached_folder(db, &account_id, &remote_name, &to).unwrap_or(unchanged);
        Ok(report.to_string())
    }

    /// Server-side counts of a folder (JSON `{messages, unseen, uidvalidity}`).
    fn folder_status(&self, py: Python<'_>, account_id: String, remote_name: String) -> PyResult<String> {
        let inner = self.inner.clone();
        let status = py
            .detach(move || inner.read().unwrap().remote_folder_status(&account_id, &remote_name))
            .map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::to_string(&status).unwrap_or_else(|_| "{}".to_string()))
    }

    /// Remote name and server count of the account's Trash (for the
    /// confirmation text). Raises `MESSAGE_NOT_FOUND` when no Trash is known.
    fn trash_status(&self, py: Python<'_>, account_id: String) -> PyResult<String> {
        let trash = self.trash_folder(&account_id)?;
        let inner = self.inner.clone();
        let name = trash.clone();
        let status = py
            .detach(move || inner.read().unwrap().remote_folder_status(&account_id, &name))
            .map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::json!({
            "remote_name": trash,
            "display_name": imap_folders::decode_imap_utf7(&trash),
            "messages": status.messages,
        })
        .to_string())
    }

    /// Application settings document (JSON object) or `{}` when none is stored (§16).
    fn get_settings(&self) -> PyResult<String> {
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "settings.read_failed")))?;
        let Some(db) = guard.as_ref() else { return Ok("{}".to_string()) };
        Ok(db.load_settings("app").map_err(|e| core_error_to_pyerr(&e))?.unwrap_or_else(|| "{}".to_string()))
    }

    /// Store the settings document (a JSON object). Raises when not stored.
    fn save_settings(&self, settings_json: String) -> PyResult<()> {
        let guard = self.database.lock().map_err(|_| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "settings.write_failed"))
        })?;
        let db = guard.as_ref().ok_or_else(|| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "settings.write_failed"))
        })?;
        db.save_settings("app", &settings_json).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Shortcut overrides as a JSON list of `{action_id, scope, key_combination, is_enabled, is_override}`.
    fn get_keybindings(&self) -> PyResult<String> {
        let guard = self.database.lock().map_err(|_| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "keybindings.read_failed"))
        })?;
        let Some(db) = guard.as_ref() else { return Ok("[]".to_string()) };
        let rows = db.list_keybindings().map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string()))
    }

    /// Replace all shortcut overrides (one transaction).
    fn save_keybindings(&self, rows_json: String) -> PyResult<()> {
        let rows: Vec<easymail_storage::KeybindingRecord> = serde_json::from_str(&rows_json).map_err(|_| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::InternalError, "keybindings.invalid_json"))
        })?;
        let guard = self.database.lock().map_err(|_| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "keybindings.write_failed"))
        })?;
        let db = guard.as_ref().ok_or_else(|| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "keybindings.write_failed"))
        })?;
        db.replace_keybindings(&rows).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Rules in execution order (JSON list of rule documents).
    fn list_rules(&self) -> PyResult<String> {
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.read_failed")))?;
        let Some(db) = guard.as_ref() else { return Ok("[]".to_string()) };
        let mut list = load_rules(db);
        list.sort_by_key(|r| r.order);
        Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()))
    }

    /// Validate and store a rule (new or edited); returns its id.
    fn save_rule(&self, rule_json: String) -> PyResult<String> {
        let mut rule: rules::Rule = serde_json::from_str(&rule_json)
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::InternalError, "rule.invalid")))?;
        if rule.id.trim().is_empty() {
            rule.id = Uuid::new_v4().to_string();
        }
        rule.validate().map_err(|e| core_error_to_pyerr(&e))?;
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.save_failed")))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.save_failed")))?;
        db.save_rule(&rule_record(&rule)).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(rule.id)
    }

    fn delete_rule(&self, rule_id: String) -> PyResult<bool> {
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.delete_failed")))?;
        let db = guard
            .as_ref()
            .ok_or_else(|| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.delete_failed")))?;
        db.delete_rule(&rule_id).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Apply the enabled rules to the cached inbox of an account now (explicit
    /// scope chosen by the user). Returns the number of messages with actions;
    /// results arrive as `rule.applied` events.
    fn apply_rules_now(&self, account_id: String) -> PyResult<usize> {
        let work = {
            let guard = self
                .database
                .lock()
                .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "rule.read_failed")))?;
            let Some(db) = guard.as_ref() else { return Ok(0) };
            let inbox = deterministic_folder_id(&account_id, "INBOX");
            let records = db.messages().list_by_folder(&inbox, 100_000).map_err(|e| core_error_to_pyerr(&e))?;
            let (runnable, _broken) = split_broken_rules(db, load_rules(db));
            rule_work(&runnable, &records)
        };
        let count = work.len();
        if count > 0 {
            self.inner.read().unwrap().run_rule_actions(work);
        }
        Ok(count)
    }

    /// Analyse an MBOX file before import (§15): JSON
    /// `{messages, malformed, oversized, total_bytes}`. Nothing is changed.
    fn analyze_mbox(&self, py: Python<'_>, path: String, variant: String) -> PyResult<String> {
        py.detach(move || {
            let v = transfer::MboxVariant::parse(&variant)?;
            let raw = transfer::read_limited(Path::new(&path), transfer::MAX_MBOX_BYTES)?;
            let a = transfer::split_mbox(&raw, v);
            Ok(serde_json::json!({ "messages": a.messages.len(), "malformed": a.malformed,
                                   "oversized": a.oversized, "total_bytes": a.total_bytes })
            .to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Import an analysed MBOX file into a server folder (the user confirmed
    /// the summary). Malformed entries are skipped; returns the report JSON.
    fn import_mbox(
        &self,
        py: Python<'_>,
        path: String,
        variant: String,
        account_id: String,
        target_folder: String,
    ) -> PyResult<String> {
        let inner = self.inner.clone();
        py.detach(move || {
            let v = transfer::MboxVariant::parse(&variant)?;
            let raw = transfer::read_limited(Path::new(&path), transfer::MAX_MBOX_BYTES)?;
            let a = transfer::split_mbox(&raw, v);
            let mut report = inner.read().unwrap().append_messages(&account_id, &target_folder, &a.messages, None)?;
            report["malformed"] = serde_json::json!(a.malformed);
            report["oversized"] = serde_json::json!(a.oversized);
            Ok(report.to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Export messages (exact server copies) to an mboxrd file. Messages that
    /// cannot be fetched are listed in `failed_ids`; the file is written only
    /// when at least one message was exported, through a temporary file.
    fn export_mbox(&self, py: Python<'_>, message_ids: Vec<String>, path: String) -> PyResult<String> {
        let inner = self.inner.clone();
        py.detach(move || {
            let mut out = Vec::new();
            let mut failed = Vec::new();
            // One connection per account and folder, not one per message.
            for (id, result) in inner.read().unwrap().fetch_message_sources(&message_ids) {
                match result {
                    Ok(raw) => transfer::append_mboxrd(&mut out, &raw),
                    Err(e) if e.message_key == "app.offline" => return Err(e),
                    Err(_) => failed.push(id),
                }
            }
            let exported = message_ids.len() - failed.len();
            if exported > 0 {
                write_atomically(Path::new(&path), &out)?;
            }
            Ok(serde_json::json!({ "exported": exported, "failed_ids": failed }).to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Export all contacts to a vCard file; returns the number written.
    fn export_vcf(&self, py: Python<'_>, path: String) -> PyResult<usize> {
        let contacts = {
            let guard = self.database.lock().map_err(|_| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "contact.list_failed"))
            })?;
            let db = guard.as_ref().ok_or_else(|| {
                core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "contact.list_failed"))
            })?;
            db.list_contacts().map_err(|e| core_error_to_pyerr(&e))?
        };
        py.detach(move || {
            let cards: Vec<transfer::VcardContact> = contacts
                .into_iter()
                .map(|c| transfer::VcardContact { name: c.name, email: c.email, note: c.notes })
                .collect();
            write_atomically(Path::new(&path), transfer::write_vcards(&cards).as_bytes())?;
            Ok(cards.len())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Preview a vCard import: each contact with `status` new | duplicate | changed.
    fn analyze_vcf(&self, path: String) -> PyResult<String> {
        let (analysis, existing) = self.vcf_with_existing(&path)?;
        let rows: Vec<serde_json::Value> = analysis
            .contacts
            .iter()
            .map(|c| {
                let status = match existing.get(&c.email.to_ascii_lowercase()) {
                    None => "new",
                    Some((name, note)) if name == &c.name && note == &c.note => "duplicate",
                    Some(_) => "changed",
                };
                serde_json::json!({ "name": c.name, "email": c.email, "note": c.note, "status": status })
            })
            .collect();
        Ok(serde_json::json!({ "contacts": rows, "invalid": analysis.invalid }).to_string())
    }

    /// Import a vCard file: new contacts are added; existing ones are changed
    /// only with `update_existing` (the user confirmed overwriting).
    fn import_vcf(&self, path: String, update_existing: bool) -> PyResult<String> {
        let (analysis, existing) = self.vcf_with_existing(&path)?;
        let guard = self
            .database
            .lock()
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "contact.save_failed")))?;
        let db = guard.as_ref().ok_or_else(|| {
            core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "contact.save_failed"))
        })?;
        let (mut added, mut updated, mut skipped) = (0, 0, 0);
        for c in &analysis.contacts {
            match existing.get(&c.email.to_ascii_lowercase()) {
                None => {
                    db.save_contact(&Uuid::new_v4().to_string(), &c.name, &c.email, &c.note)
                        .map_err(|e| core_error_to_pyerr(&e))?;
                    added += 1;
                }
                Some((name, note)) if update_existing && (name != &c.name || note != &c.note) => {
                    db.save_contact("", &c.name, &c.email, &c.note).map_err(|e| core_error_to_pyerr(&e))?;
                    updated += 1;
                }
                Some(_) => skipped += 1,
            }
        }
        Ok(serde_json::json!({ "added": added, "updated": updated, "skipped": skipped,
                               "invalid": analysis.invalid })
        .to_string())
    }

    /// Export the settings of the given accounts (all when `account_ids` is
    /// empty) to an account file (ADR 0012). Passwords and tokens are never
    /// written. Returns the number of accounts written.
    fn export_accounts(&self, py: Python<'_>, path: String, account_ids: Vec<String>) -> PyResult<usize> {
        let chosen: Vec<account_transfer::TransferAccount> = self
            .transfer_accounts("account_export.list_failed")?
            .into_iter()
            .filter(|(id, _)| account_ids.is_empty() || account_ids.contains(id))
            .map(|(_, a)| a)
            .collect();
        if chosen.is_empty() {
            return Err(core_error_to_pyerr(&CoreError::new_code(
                ErrorCode::MessageNotFound,
                "account_export.nothing",
            )));
        }
        py.detach(move || {
            let text = account_transfer::write_export(
                &chosen,
                &chrono::Utc::now().to_rfc3339(),
                concat!("EasyMail ", env!("CARGO_PKG_VERSION")),
            );
            write_atomically(Path::new(&path), text.as_bytes())?;
            Ok(chosen.len())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Preview of an account import (ADR 0012, §15): every entry of the file
    /// with its status against the existing accounts (new, unchanged,
    /// changed, conflict, duplicate, invalid). Changes nothing; the UI then
    /// creates or updates the chosen accounts with `account.create` / `account.update`.
    fn analyze_accounts_file(&self, py: Python<'_>, path: String) -> PyResult<String> {
        let existing = self.transfer_accounts("account_import.list_failed")?;
        py.detach(move || {
            let meta = std::fs::metadata(&path)
                .map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "import.not_found"))?;
            if meta.len() > account_transfer::MAX_FILE_BYTES {
                return Err(CoreError::new_code(ErrorCode::AttachmentBlocked, "account_import.too_large"));
            }
            let bytes = std::fs::read(&path)
                .map_err(|_| CoreError::new_code(ErrorCode::MessageNotFound, "import.read_failed"))?;
            let analysis = account_transfer::analyze_import(account_transfer::parse_export(&bytes)?, &existing);
            serde_json::to_string(&analysis)
                .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "account_import.analysis_failed"))
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Work offline on/off (§6.4). Going online sends queued messages that are due.
    fn set_offline(&self, offline: bool) -> PyResult<()> {
        self.inner.read().unwrap().set_offline(offline).map_err(|e| core_error_to_pyerr(&e))?;
        if !offline {
            spawn_pending_flag_sync(self.database.clone(), self.inner.clone());
        }
        Ok(())
    }

    /// Change the read (`seen`) or star (`flagged`) state of a message (§6.2):
    /// the server first, then the cache. Offline the change is kept as pending
    /// (applied when going online) and the cache shows it. Returns "done" or
    /// "pending"; raises when the server refused it (nothing changed).
    fn change_message_flag(&self, py: Python<'_>, message_id: String, flag: String, value: bool) -> PyResult<String> {
        let (db, inner) = (self.database.clone(), self.inner.clone());
        py.detach(move || change_flag(&db, &inner, &message_id, &flag, value))
            .map(str::to_string)
            .map_err(|e| core_error_to_pyerr(&e))
    }

    /// Check the Sent folder for a message with an unknown delivery result
    /// (§7.1). Returns JSON `{"found": bool}`; found means it is now SENT.
    fn check_outbox_in_sent(&self, py: Python<'_>, outbox_id: String) -> PyResult<String> {
        let inner = self.inner.clone();
        let found = py
            .detach(move || inner.read().unwrap().reconcile_outbox(&outbox_id))
            .map_err(|e| core_error_to_pyerr(&e))?;
        Ok(serde_json::json!({ "found": found }).to_string())
    }

    /// Number of flag changes waiting for a connection.
    /// Diagnostic report (§2.2 item 13, §16): versions, account setup without
    /// addresses, counts, queue states and the latest log records. The UI shows
    /// it in full before anything is saved; `save_text_file` then writes
    /// exactly the text that was shown.
    #[pyo3(signature = (app_version = "", max_log_lines = 200))]
    fn diagnostic_report(&self, app_version: &str, max_log_lines: usize) -> String {
        let lines = self.log_sink.lock().unwrap().as_ref().map(|s| s.recent_lines(max_log_lines)).unwrap_or_default();
        let offline = self.inner.read().unwrap().is_offline();
        let guard = self.database.lock().unwrap();
        build_diagnostic_report(guard.as_ref(), app_version, offline, &lines)
    }

    /// Write a text file atomically (diagnostic report the user has seen).
    fn save_text_file(&self, py: Python<'_>, path: String, text: String) -> PyResult<()> {
        py.detach(move || write_atomically(Path::new(&path), text.as_bytes())).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Record an unexpected UI error in the log (§16): exception type and the
    /// code locations only (`file:line:function`), never the exception text,
    /// which may contain message data. Anything else is cut off.
    fn log_ui_error(&self, error_type: &str, frames: Vec<String>) {
        let Some(logger) = self.logger.lock().unwrap().clone() else { return };
        let clean = |s: &str, max: usize| -> String {
            s.chars().filter(|c| c.is_ascii_alphanumeric() || "._:<>-".contains(*c)).take(max).collect()
        };
        let mut record = LogEvent::new(LogLevel::Error, "ui", "ui.unhandled_exception", Uuid::new_v4().to_string(), "");
        let _ = record.add_param("error_type", clean(error_type, 80));
        let frames: Vec<String> = frames.iter().rev().take(12).rev().map(|f| clean(f, 120)).collect();
        let _ = record.add_param("frames", frames);
        logger.log(&record);
    }

    fn pending_flag_count(&self) -> usize {
        self.database.lock().ok().and_then(|g| g.as_ref().map(|db| load_pending_flags(db).len())).unwrap_or(0)
    }

    fn is_offline(&self) -> bool {
        self.inner.read().unwrap().is_offline()
    }

    /// Storage overview (§27.4): JSON `{data_dir, database_path, database_bytes,
    /// backups: [{name, bytes, modified}], restore_pending}`.
    fn storage_info(&self) -> String {
        let db_path = PathBuf::from(&self.db_path);
        let dir = db_path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let wal = PathBuf::from(format!("{}-wal", db_path.display()));
        let pending = std::fs::read_to_string(dir.join(RESTORE_MARKER))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("backup").cloned());
        serde_json::json!({
            "data_dir": dir.to_string_lossy(),
            "database_path": db_path.to_string_lossy(),
            "database_bytes": size(&db_path) + size(&wal),
            "backups": list_backups(&db_path).into_iter()
                .map(|(name, bytes, modified)| serde_json::json!({ "name": name, "bytes": bytes, "modified": modified }))
                .collect::<Vec<_>>(),
            "restore_pending": pending,
        })
        .to_string()
    }

    /// Encrypted, verified backup now (§5.5); afterwards only the newest
    /// `keep` automatic backups are kept. JSON `{backup, counts, removed}`.
    #[pyo3(signature = (keep = 5))]
    fn backup_database(&self, py: Python<'_>, keep: usize) -> PyResult<String> {
        if self.db_path == ":memory:" {
            return Err(core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "storage.not_persistent")));
        }
        let db_arc = self.database.clone();
        let db_path = PathBuf::from(&self.db_path);
        py.detach(move || {
            let key = get_or_create_master_key(create_default_secret_store().as_ref()).map_err(secret_error)?;
            let dir = backups_dir(&db_path);
            std::fs::create_dir_all(&dir)
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "backup.dir_failed"))?;
            let name = format!("easymail-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
            let counts = {
                let guard = db_arc.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.busy"))?;
                let db =
                    guard.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "storage.not_open"))?;
                db.backup_to(&dir.join(&name), &key)?
            };
            let removed = prune_backups(&db_path, keep);
            Ok(serde_json::json!({
                "backup": name,
                "counts": counts.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
                "removed": removed,
            })
            .to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Check a backup and restore it at the next start (the open database is
    /// never replaced while running). Raises when the backup cannot be used.
    fn schedule_restore(&self, py: Python<'_>, backup_name: String) -> PyResult<()> {
        let db_path = PathBuf::from(&self.db_path);
        py.detach(move || {
            let key = get_or_create_master_key(create_default_secret_store().as_ref()).map_err(secret_error)?;
            let path = backup_file(&db_path, &backup_name)?;
            verify_backup(&path, &key)?;
            let dir = db_path.parent().unwrap_or_else(|| Path::new("."));
            std::fs::write(dir.join(RESTORE_MARKER), serde_json::json!({ "backup": backup_name }).to_string())
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "restore.schedule_failed"))
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Portable backup to a file the user chose, encrypted with the backup
    /// password (restorable after a reinstall or on another computer).
    /// JSON `{path, counts}`.
    fn export_backup_file(&self, py: Python<'_>, target_path: String, passphrase: String) -> PyResult<String> {
        let db_arc = self.database.clone();
        py.detach(move || {
            let guard = db_arc.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.busy"))?;
            let db = guard.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "storage.not_open"))?;
            let counts = db.export_with_passphrase(Path::new(&target_path), &passphrase)?;
            Ok(serde_json::json!({
                "path": target_path,
                "counts": counts.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
            })
            .to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Restore from a portable backup file: opened with its password and
    /// checked, converted to this computer's key into the backups folder, and
    /// restored at the next start like any backup. Returns the backup's name.
    fn import_backup_file(&self, py: Python<'_>, source_path: String, passphrase: String) -> PyResult<String> {
        let db_path = PathBuf::from(&self.db_path);
        py.detach(move || {
            let key = get_or_create_master_key(create_default_secret_store().as_ref()).map_err(secret_error)?;
            let source = Database::open_with_passphrase(Path::new(&source_path), &passphrase)?;
            check_backup_contents(&source)?;
            let dir = backups_dir(&db_path);
            std::fs::create_dir_all(&dir)
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "backup.dir_failed"))?;
            let name = format!("imported-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
            source.backup_to(&dir.join(&name), &key)?;
            drop(source);
            let parent = db_path.parent().unwrap_or_else(|| Path::new("."));
            std::fs::write(parent.join(RESTORE_MARKER), serde_json::json!({ "backup": name }).to_string())
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "restore.schedule_failed"))?;
            Ok(name)
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    fn cancel_restore(&self) {
        let db_path = PathBuf::from(&self.db_path);
        let _ = std::fs::remove_file(db_path.parent().unwrap_or_else(|| Path::new(".")).join(RESTORE_MARKER));
    }

    fn delete_backup(&self, backup_name: String) -> PyResult<()> {
        let path = backup_file(Path::new(&self.db_path), &backup_name).map_err(|e| core_error_to_pyerr(&e))?;
        std::fs::remove_file(path)
            .map_err(|_| core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageCorrupt, "backup.delete_failed")))
    }

    /// Outcome of a restore done at this start (JSON), once; `None` otherwise.
    fn take_restore_result(&self) -> Option<String> {
        let db_path = PathBuf::from(&self.db_path);
        let file = db_path.parent().unwrap_or_else(|| Path::new(".")).join(RESTORE_RESULT);
        let text = std::fs::read_to_string(&file).ok()?;
        let _ = std::fs::remove_file(&file);
        Some(text)
    }

    /// Database maintenance (§26.5): a safe checkpoint, an encrypted backup
    /// that is verified by opening it like a restore, and only then VACUUM and
    /// an integrity check. Returns JSON `{backup_path, counts}`; nothing is
    /// compacted when the backup could not be verified.
    fn maintain_database(&self, py: Python<'_>) -> PyResult<String> {
        if self.db_path == ":memory:" {
            return Err(core_error_to_pyerr(&CoreError::new_code(ErrorCode::StorageLocked, "storage.not_persistent")));
        }
        let db_arc = self.database.clone();
        let db_path = std::path::PathBuf::from(&self.db_path);
        py.detach(move || {
            let key = get_or_create_master_key(create_default_secret_store().as_ref()).map_err(secret_error)?;
            let dir = db_path.parent().unwrap_or_else(|| Path::new(".")).join("backups");
            std::fs::create_dir_all(&dir)
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "backup.dir_failed"))?;
            let target = dir.join(format!("easymail-{}.db", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
            let guard = db_arc.lock().map_err(|_| CoreError::new_code(ErrorCode::StorageLocked, "storage.busy"))?;
            let db = guard.as_ref().ok_or_else(|| CoreError::new_code(ErrorCode::StorageLocked, "storage.not_open"))?;
            db.integrity_check()?;
            let counts = db.backup_to(&target, &key)?;
            db.vacuum()?;
            db.integrity_check()?;
            Ok(serde_json::json!({
                "backup_path": target.to_string_lossy(),
                "counts": counts.into_iter().collect::<std::collections::BTreeMap<_, _>>(),
            })
            .to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Experimental HTML view (ADR 0010): the sanitized page of a message, or
    /// `None` when it has no HTML part. May use the network (run off the GUI thread).
    fn get_message_html(&self, py: Python<'_>, message_id: String) -> PyResult<Option<String>> {
        let inner = self.inner.clone();
        py.detach(move || inner.read().unwrap().message_html_document(&message_id)).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Message source as inert text for display (Ctrl+U, §26.3). Bytes that
    /// are not UTF-8 are shown as replacement characters; nothing is rendered.
    fn get_message_source(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        let inner = self.inner.clone();
        let raw = py
            .detach(move || inner.read().unwrap().fetch_message_source(&message_id))
            .map_err(|e| core_error_to_pyerr(&e))?;
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }

    /// Save the exact message bytes as an .eml file (Ctrl+Shift+S, §15).
    /// The path comes from a save dialog that already confirmed overwriting.
    fn save_message_source(&self, py: Python<'_>, message_id: String, target_path: String) -> PyResult<usize> {
        let inner = self.inner.clone();
        py.detach(move || {
            let raw = inner.read().unwrap().fetch_message_source(&message_id)?;
            std::fs::write(&target_path, &raw)
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "eml.write_failed"))?;
            Ok(raw.len())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Parse a saved .eml file into a read-only message view (Ctrl+O, §15).
    /// Untrusted input: size limit, parsing limits, no remote content.
    fn open_eml_file(&self, py: Python<'_>, path: String) -> PyResult<String> {
        py.detach(move || {
            let raw = easymail_core::read_eml_file(Path::new(&path))?;
            Ok(easymail_core::message_view_from_raw(&raw).to_string())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Save attachment `index` of an opened .eml file to the chosen path.
    fn save_eml_attachment(
        &self,
        py: Python<'_>,
        eml_path: String,
        index: usize,
        target_path: String,
    ) -> PyResult<String> {
        py.detach(move || {
            let raw = easymail_core::read_eml_file(Path::new(&eml_path))?;
            let parsed = easymail_core::parse_raw_mime(&String::from_utf8_lossy(&raw));
            let saved = easymail_core::save_parsed_attachment(&parsed, index, Path::new(&target_path))?;
            Ok(saved.to_string_lossy().into_owned())
        })
        .map_err(|e: CoreError| core_error_to_pyerr(&e))
    }

    /// Permanently empty the account's Trash (the UI confirmed it with the
    /// count and account name). Returns the number of removed messages.
    fn empty_trash(&self, py: Python<'_>, account_id: String) -> PyResult<u32> {
        let trash = self.trash_folder(&account_id)?;
        let inner = self.inner.clone();
        py.detach(move || inner.read().unwrap().empty_remote_folder(&account_id, &trash))
            .map_err(|e| core_error_to_pyerr(&e))
    }

    fn mark_message_read(&self, py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
        self.set_message_read(py, message_id, is_read)
    }

    fn set_message_read(&self, _py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
        if let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            let _ = db.set_message_flag(&message_id, "\\Seen", is_read);
        }
        let params = serde_json::json!({ "message_id": message_id, "is_read": is_read });
        let _ = self.execute("message.mark_read".to_string(), Some(params.to_string()))?;
        Ok(true)
    }

    fn set_message_flagged(&self, _py: Python<'_>, message_id: String, is_flagged: bool) -> PyResult<bool> {
        if let Ok(guard) = self.database.lock()
            && let Some(ref db) = *guard
        {
            let _ = db.set_message_flag(&message_id, "\\Flagged", is_flagged);
        }
        let params = serde_json::json!({ "message_id": message_id, "is_flagged": is_flagged });
        let _ = self.execute("message.set_flagged".to_string(), Some(params.to_string()))?;
        Ok(true)
    }

    fn shutdown(&self, py: Python<'_>, timeout_ms: u64) -> PyResult<()> {
        let inner = self.inner.clone();
        let result = py.detach(move || inner.write().unwrap().shutdown(timeout_ms));
        // Flush: closing the channel ends the worker after it wrote everything queued.
        self.persist_tx.lock().unwrap().take();
        if let Some(handle) = self.persist_thread.lock().unwrap().take() {
            py.detach(move || {
                let _ = handle.join();
            });
        }
        result.map_err(|e| core_error_to_pyerr(&e))
    }
}

/// Files and folders of the application data directory that "remove local
/// data" deletes. Anything else found there is left alone.
const LOCAL_DATA_ENTRIES: &[&str] = &[
    "easymail.db",
    "easymail.db-wal",
    "easymail.db-shm",
    "backups",
    "logs",
    "gui_session.json",
    // Legacy files of early builds (secrets are migrated out of them on start).
    "credentials.json",
    "db.key",
];

/// Remove everything EasyMail keeps on this computer (uninstaller, §19):
/// the account secrets and OAuth grants in the OS credential store, the
/// database key, and the known files of the data directory. Mail on the
/// servers is not touched. The database is only opened when it exists, so no
/// new key is created on the way. Returns what was done; errors are listed,
/// never secrets.
fn remove_local_data_with(store: &dyn SecretStore, dir: &Path) -> serde_json::Value {
    let mut errors: Vec<String> = Vec::new();
    let mut accounts_removed = 0usize;
    let db_path = dir.join("easymail.db");
    if db_path.exists() {
        match store.retrieve(easymail_crypto::MASTER_KEY_NAME) {
            Ok(Some(raw)) if raw.len() == easymail_crypto::DATABASE_KEY_LEN => {
                let mut key = [0u8; easymail_crypto::DATABASE_KEY_LEN];
                key.copy_from_slice(&raw);
                match Database::open(&db_path, &key).and_then(|db| db.accounts().list()) {
                    Ok(accounts) => {
                        for a in accounts {
                            let keys = [
                                account_credential_key(&a.id),
                                account_credential_key(&a.email_address.to_ascii_lowercase()),
                                easymail_core::oauth::oauth_grant_key(&a.id),
                            ];
                            let mut ok = true;
                            for k in &keys {
                                if store.delete(k).is_err() {
                                    ok = false;
                                }
                            }
                            if ok {
                                accounts_removed += 1;
                            } else {
                                errors.push("secret.delete_failed".into());
                            }
                        }
                    }
                    Err(_) => errors.push("storage.accounts_unreadable".into()),
                }
            }
            Ok(_) => errors.push("crypto.master_key_missing".into()),
            Err(_) => errors.push("crypto.os_store_unavailable".into()),
        }
    }
    if store.delete(easymail_crypto::MASTER_KEY_NAME).is_err() {
        errors.push("crypto.master_key_delete_failed".into());
    }
    let mut files_removed = 0usize;
    for name in LOCAL_DATA_ENTRIES {
        let path = dir.join(name);
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else if path.exists() {
            std::fs::remove_file(&path)
        } else {
            continue;
        };
        match result {
            Ok(()) => files_removed += 1,
            Err(_) => errors.push(format!("file.delete_failed:{name}")),
        }
    }
    let dir_removed =
        std::fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(false) && std::fs::remove_dir(dir).is_ok();
    serde_json::json!({
        "accounts_removed": accounts_removed,
        "files_removed": files_removed,
        "data_dir_removed": dir_removed,
        "errors": errors,
    })
}

/// `remove_local_data()` for the uninstaller: data directory and OS credential
/// store of this user. JSON result, see `remove_local_data_with`.
#[pyfunction]
fn remove_local_data(py: Python<'_>) -> String {
    py.detach(|| {
        let store = create_default_secret_store();
        remove_local_data_with(store.as_ref(), &get_easymail_app_dir()).to_string()
    })
}

#[pymodule]
fn easymail_python(m: &Bound<'_, pyo3::types::PyModule>) -> PyResult<()> {
    m.add_class::<EasyMailCorePy>()?;
    m.add_class::<EventEnvelopePy>()?;
    m.add_function(wrap_pyfunction!(remove_local_data, m)?)?;
    Ok(())
}

#[cfg(test)]
mod storage_unlock_tests {
    use super::*;
    use easymail_crypto::{InMemorySecretStore, MASTER_KEY_NAME, write_legacy_secret_file_for_tests};
    use std::collections::HashMap;

    #[test]
    fn removing_local_data_deletes_secrets_and_known_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemorySecretStore::new();
        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db")).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: "acc:jan@seznam.cz".into(),
                provider: "seznam".into(),
                display_name: "Jan".into(),
                email_address: "Jan@Seznam.cz".into(),
                status: "active".into(),
                auth_method: "password".into(),
                imap_config: "{}".into(),
                smtp_config: "{}".into(),
                sync_preferences: "{}".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
        drop(db);
        store.store(&account_credential_key("acc:jan@seznam.cz"), b"heslo").unwrap();
        store.store(&account_credential_key("jan@seznam.cz"), b"heslo").unwrap();
        store.store(&easymail_core::oauth::oauth_grant_key("acc:jan@seznam.cz"), b"{}").unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        std::fs::write(dir.path().join("logs").join("easymail.log"), "x").unwrap();
        std::fs::write(dir.path().join("gui_session.json"), "{}").unwrap();
        std::fs::write(dir.path().join("cizi.txt"), "patri nekomu jinemu").unwrap();

        let report = remove_local_data_with(&store, dir.path());
        assert_eq!(report["accounts_removed"], 1);
        assert_eq!(report["errors"], serde_json::json!([]));
        for key in [
            account_credential_key("acc:jan@seznam.cz"),
            account_credential_key("jan@seznam.cz"),
            easymail_core::oauth::oauth_grant_key("acc:jan@seznam.cz"),
            MASTER_KEY_NAME.to_string(),
        ] {
            assert!(store.retrieve(&key).unwrap().is_none(), "{key} still stored");
        }
        assert!(!dir.path().join("easymail.db").exists() && !dir.path().join("logs").exists());
        assert!(dir.path().join("cizi.txt").exists(), "unknown files are kept");
        assert_eq!(report["data_dir_removed"], false);

        // Nothing left (or never installed): succeeds and creates no key.
        let empty = tempfile::tempdir().unwrap();
        let fresh = InMemorySecretStore::new();
        let report = remove_local_data_with(&fresh, &empty.path().join("EasyMail"));
        assert_eq!(report["errors"], serde_json::json!([]));
        assert!(fresh.retrieve(MASTER_KEY_NAME).unwrap().is_none());
    }

    struct ReadOnlyStore(InMemorySecretStore);
    impl SecretStore for ReadOnlyStore {
        fn store(&self, _: &str, _: &[u8]) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
        fn retrieve(&self, k: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
            self.0.retrieve(k)
        }
        fn delete(&self, _: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
    }

    /// Build the on-disk state left by earlier revisions: XOR credentials file,
    /// plaintext db.key and a database (migrations 0001+0002) with a password column.
    fn legacy_fixture(dir: &Path) -> [u8; 32] {
        let key = easymail_crypto::generate_database_key();
        let mut entries = HashMap::new();
        entries.insert(MASTER_KEY_NAME.to_string(), key.to_vec());
        write_legacy_secret_file_for_tests(&dir.join("credentials.json"), &entries);
        std::fs::write(dir.join("db.key"), key).unwrap();

        let mut db = Database::open(&dir.join("easymail.db"), &key).unwrap();
        db.apply_migrations(&easymail_storage::migrations::MIGRATIONS[..2]).unwrap();
        db.connection()
            .execute_batch(
                "INSERT INTO accounts (id, provider, display_name, email_address, status,
                     auth_method, imap_config, smtp_config, sync_preferences, password,
                     created_at, updated_at)
                 VALUES ('acc:jan@seznam.cz', 'seznam', 'Jan', 'Jan@seznam.cz', 'active',
                     'password', '{}', '{}', '{}', 'legacy-secret', '2026-01-01', '2026-01-01');",
            )
            .unwrap();
        key
    }

    #[test]
    fn legacy_secrets_move_to_secret_store_and_database_drops_password_column() {
        let dir = tempfile::tempdir().unwrap();
        let key = legacy_fixture(dir.path());
        let store = InMemorySecretStore::new();

        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db")).unwrap();

        assert_eq!(store.retrieve(MASTER_KEY_NAME).unwrap(), Some(key.to_vec()));
        for k in ["acc:jan@seznam.cz", "jan@seznam.cz"] {
            assert_eq!(
                store.retrieve(&account_credential_key(k)).unwrap(),
                Some(b"legacy-secret".to_vec()),
                "credential for {k}"
            );
        }
        assert!(!dir.path().join("credentials.json").exists());
        assert!(!dir.path().join("db.key").exists());
        assert_eq!(
            db.get_applied_versions().unwrap(),
            (1..=easymail_storage::migrations::MIGRATIONS.len() as u32).collect::<Vec<u32>>()
        );
        assert!(db.legacy_account_passwords().unwrap().is_empty());
        assert_eq!(db.accounts().list().unwrap().len(), 1);
        drop(db);

        // Second start: everything comes from the secret store only.
        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db")).unwrap();
        assert_eq!(db.accounts().list().unwrap().len(), 1);
        assert!(account_has_credential(&store, "acc:jan@seznam.cz", "Jan@seznam.cz"));
    }

    #[test]
    fn unavailable_secret_store_fails_safely_and_keeps_legacy_copies() {
        let dir = tempfile::tempdir().unwrap();
        legacy_fixture(dir.path());
        let store = ReadOnlyStore(InMemorySecretStore::new());

        let err =
            open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db")).err().expect("must fail");
        assert_eq!(err.code, "STORAGE_LOCKED");
        assert!(dir.path().join("credentials.json").exists());
        assert!(dir.path().join("db.key").exists());
    }

    #[test]
    fn fresh_install_creates_key_in_store_and_writes_no_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemorySecretStore::new();
        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db")).unwrap();
        assert_eq!(
            db.get_applied_versions().unwrap(),
            (1..=easymail_storage::migrations::MIGRATIONS.len() as u32).collect::<Vec<u32>>()
        );
        assert!(store.retrieve(MASTER_KEY_NAME).unwrap().is_some());
        assert!(!dir.path().join("db.key").exists());
        assert!(!dir.path().join("credentials.json").exists());
    }
}

#[cfg(test)]
mod sync_persistence_tests {
    #[test]
    #[ignore = "profiling: cargo test --release -p easymail-python persist_profile -- --ignored --nocapture"]
    fn persist_profile() {
        use super::*;
        use std::time::Instant;
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let batch = |lo: u32| -> serde_json::Value {
            let headers: Vec<serde_json::Value> = (lo..lo + 200).map(|u| header(u, 5, "inbox", "INBOX")).collect();
            serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": headers})
        };
        for (i, lo) in (1..=20_000u32).step_by(200).enumerate() {
            let t = Instant::now();
            persist_sync_batch(&db, acct, &batch(lo));
            if i % 25 == 0 {
                println!("batch at {lo:>6}: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let inbox = deterministic_folder_id(acct, "INBOX");
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut no_folders = batch(40_001);
        no_folders.as_object_mut().unwrap().remove("folders");
        let t = Instant::now();
        persist_sync_batch(&db, acct, &no_folders);
        println!("batch without folder list: {:.1} ms", ms(t));
        let t = Instant::now();
        persist_sync_batch(&db, acct, &serde_json::json!({"folders": [{"remote_name": "INBOX"}]}));
        println!("folder list only: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = db.folders().get_by_name(acct, "INBOX");
        println!("get_by_name: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = db.folders().upsert(&FolderRecord {
            id: inbox.clone(),
            account_id: acct.into(),
            parent_id: None,
            remote_name: "INBOX".into(),
            special_use: None,
            uidvalidity: None,
            sync_state: "synced".into(),
            created_at: "x".into(),
            updated_at: "x".into(),
        });
        println!("folder upsert: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = db.messages().delete_stale_uidvalidity(acct, &inbox, 5);
        println!("delete_stale_uidvalidity: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = db.folder_has_messages(acct, &inbox);
        println!("folder_has_messages: {:.1} ms", ms(t));
        let t = Instant::now();
        for u in 1..=200 {
            let _ = db.messages().get_by_id(&format!("{acct}:INBOX:{u}"));
        }
        println!("200 x get_by_id: {:.1} ms", ms(t));
        let t = Instant::now();
        let _ = db.connection().execute("BEGIN IMMEDIATE;", []);
        for u in 30_001..30_201u32 {
            let h = header(u, 5, "inbox", "INBOX");
            let rec = MessageRecord {
                id: format!("{acct}:INBOX:{u}"),
                account_id: acct.into(),
                folder_id: inbox.clone(),
                uidvalidity: 5,
                uid: u,
                message_id: None,
                envelope: h.to_string(),
                date: "x".into(),
                size: 1,
                flags: "[]".into(),
                body_cache_state: "headers_only".into(),
                created_at: "x".into(),
                updated_at: "x".into(),
            };
            let _ = db.messages().upsert(&rec);
        }
        let _ = db.connection().execute("COMMIT;", []);
        println!("200 x upsert (new, one transaction): {:.1} ms", ms(t));
        for (label, from) in [("same sender", "Eva <eva@firma.cz>"), ("distinct senders", "")] {
            let t = Instant::now();
            let _ = db.connection().execute("BEGIN IMMEDIATE;", []);
            for u in 50_001..50_201u32 {
                let u = if from.is_empty() { u + 1000 } else { u };
                let sender =
                    if from.is_empty() { format!("Odesilatel{u} <o{u}@domena{u}.cz>") } else { from.to_string() };
                let env =
                    serde_json::json!({"from": sender, "to": "Jan <jan@seznam.cz>", "subject": format!("Zpráva {u}")});
                let rec = MessageRecord {
                    id: format!("{acct}:INBOX:{u}"),
                    account_id: acct.into(),
                    folder_id: inbox.clone(),
                    uidvalidity: 5,
                    uid: u,
                    message_id: None,
                    envelope: env.to_string(),
                    date: "x".into(),
                    size: 1,
                    flags: "[]".into(),
                    body_cache_state: "headers_only".into(),
                    created_at: "x".into(),
                    updated_at: "x".into(),
                };
                let _ = db.messages().upsert(&rec);
            }
            let _ = db.connection().execute("COMMIT;", []);
            println!("200 x upsert, envelope with from/to, {label}: {:.1} ms", ms(t));
        }
        let t = Instant::now();
        let _ = db.harvest_contact("Eva", "eva@firma.cz");
        println!("harvest_contact: {:.1} ms", ms(t));
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -p easymail-python list_messages_benchmark -- --ignored --nocapture"]
    fn list_messages_benchmark() {
        use super::*;
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let t = std::time::Instant::now();
        for chunk in (1..=80_000u32).collect::<Vec<_>>().chunks(200) {
            let headers: Vec<serde_json::Value> = chunk
                .iter()
                .map(|u| {
                    let mut h = header(*u, 5, "inbox", "INBOX");
                    h["sender"] = serde_json::json!(format!("Odesílatel {} <o{}@example.test>", u % 500, u % 500));
                    h["subject"] = serde_json::json!(format!("=?utf-8?q?Faktura_=C4=8D=C3=ADslo?= {u}"));
                    h["content_type"] = serde_json::json!("multipart/mixed; boundary=x");
                    h
                })
                .collect();
            persist_sync_batch(
                &db,
                acct,
                &serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": headers}),
            );
        }
        println!("persist 80000 headers in batches of 200: {:.1} s", t.elapsed().as_secs_f64());
        let contacts: i64 = db.connection().query_row("SELECT COUNT(*) FROM contacts", [], |r| r.get(0)).unwrap();
        assert_eq!(contacts, 500, "one contact per sender");
        let shared = Mutex::new(Some(db));
        let fid = format!("{acct}:INBOX");
        for limit in [200usize, 100_000] {
            let t = std::time::Instant::now();
            let json = list_messages_json(&shared, &fid, limit);
            let total = t.elapsed();
            let guard = shared.lock().unwrap();
            let t = std::time::Instant::now();
            let rows = guard.as_ref().unwrap().messages().list_by_folder(&fid, limit).unwrap().len();
            let read = t.elapsed();
            drop(guard);
            println!(
                "limit {limit}: rows {rows}, read under lock {:.0} ms, total {:.0} ms, {:.1} MiB JSON",
                read.as_secs_f64() * 1000.0,
                total.as_secs_f64() * 1000.0,
                json.len() as f64 / 1_048_576.0
            );
        }
    }

    use super::*;

    pub(crate) fn db_with_account(id: &str) -> Database {
        let key = easymail_crypto::generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: id.to_string(),
                provider: "seznam".to_string(),
                display_name: "Jan".to_string(),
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
        db
    }

    fn header(uid: u32, uv: u32, role: &str, folder: &str) -> serde_json::Value {
        serde_json::json!({
            "uid": uid, "uidvalidity": uv, "sender": "Eva <eva@firma.cz>", "recipients": "Jan <jan@seznam.cz>",
            "subject": format!("Zpráva {uid}"), "date": "Mon, 17 Nov 2026 10:00:00 +0100", "size": 100,
            "flags": ["\\Seen"], "folder": folder, "folder_role": role,
        })
    }

    #[test]
    fn pop3_uidls_are_stored_and_handed_back_for_the_next_sync() {
        let acct = "acc:eva@firma.cz";
        let db = db_with_account(acct);
        let mut a = header(1, easymail_core::pop3::POP3_UIDVALIDITY, "inbox", "INBOX");
        a["pop3_uidl"] = serde_json::json!("uid-a");
        let mut b = header(2, easymail_core::pop3::POP3_UIDVALIDITY, "inbox", "INBOX");
        b["pop3_uidl"] = serde_json::json!("uid-b");
        let imap = header(3, easymail_core::pop3::POP3_UIDVALIDITY, "inbox", "INBOX"); // no UIDL
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [{"remote_name": "INBOX", "special_use": "\\Inbox"}], "messages": [a, b, imap],
            }),
        );
        let known = known_sync_state(&db, &[acct.to_string()]);
        assert_eq!(known[acct]["inbox"]["uidls"], serde_json::json!({ "uid-a": 1, "uid-b": 2 }));
        let parsed = imap_folders::parse_known(&serde_json::json!({ "known": known }), acct);
        assert_eq!(parsed["inbox"].uidls.get("uid-b"), Some(&2));
        assert_eq!(stored_pop3_uidl(&db, &format!("{acct}:INBOX:1")).as_deref(), Some("uid-a"));
        assert_eq!(stored_pop3_uidl(&db, &format!("{acct}:INBOX:3")), None);
    }

    #[test]
    fn synced_headers_are_persisted_and_reported_as_known_per_folder() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let payload = serde_json::json!({
            "folders": [
                {"remote_name": "INBOX", "special_use": "\\Inbox"},
                {"remote_name": "Odeslan&AOE-", "special_use": "\\Sent", "display_name": "Odeslaná"},
            ],
            "messages": [
                header(1, 5, "inbox", "INBOX"), header(2, 5, "inbox", "INBOX"),
                header(9, 77, "sent", "Odeslan&AOE-"),
            ],
        });
        persist_sync_batch(&db, acct, &payload);

        let inbox = db.messages().list_by_folder(&format!("{acct}:INBOX"), 0).unwrap();
        assert_eq!(inbox.len(), 2, "headers must really be stored (foreign keys are enforced)");
        assert!(inbox.iter().any(|m| m.id == format!("{acct}:INBOX:1")));
        let sent_id = role_folder_id(&db, acct, imap_folders::ROLE_SENT).unwrap();
        let sent = db.messages().list_by_folder(&sent_id, 0).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].id, format!("{acct}:SENT:9"));
        let env: serde_json::Value = serde_json::from_str(&sent[0].envelope).unwrap();
        assert_eq!(env["to"], "Jan <jan@seznam.cz>");
        assert_eq!(env["mailbox"], "Odeslan&AOE-");

        let known = known_sync_state(&db, &[acct.to_string()]);
        let mut inbox_uids: Vec<u64> =
            known[acct]["inbox"]["uids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        inbox_uids.sort();
        assert_eq!(inbox_uids, vec![1, 2]);
        assert_eq!(known[acct]["inbox"]["uidvalidity"], 5);
        assert_eq!(known[acct]["sent"]["uids"], serde_json::json!([9]));

        // A second identical batch does not duplicate anything.
        persist_sync_batch(&db, acct, &payload);
        assert_eq!(db.messages().list_by_folder(&format!("{acct}:INBOX"), 0).unwrap().len(), 2);
    }

    #[test]
    fn uidvalidity_change_replaces_only_that_folders_cache() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [{"remote_name": "INBOX"}, {"remote_name": "Sent", "special_use": "\\Sent"}],
                "messages": [header(1, 5, "inbox", "INBOX"), header(2, 5, "inbox", "INBOX"), header(9, 77, "sent", "Sent")],
            }),
        );
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "messages": [header(1, 6, "inbox", "INBOX")],
            }),
        );
        let known = known_sync_state(&db, &[acct.to_string()]);
        assert_eq!(known[acct]["inbox"], serde_json::json!({"uidvalidity": 6, "uids": [1], "refresh": []}));
        assert_eq!(known[acct]["sent"]["uids"], serde_json::json!([9]), "other folders untouched");
    }

    #[test]
    fn sent_view_uses_the_folder_holding_synced_sent_messages() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        // Two folders flagged \Sent; the core synchronised "Odeslan&AOE-", which sorts after "Sent".
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [
                    {"remote_name": "INBOX"},
                    {"remote_name": "Sent", "special_use": "\\Sent"},
                    {"remote_name": "Odeslan&AOE-", "special_use": "\\Sent"},
                ],
                "messages": [header(3, 9, "sent", "Odeslan&AOE-")],
            }),
        );
        assert_eq!(
            role_folder_id(&db, acct, imap_folders::ROLE_SENT).as_deref(),
            Some("acc:jan@seznam.cz:Odeslan&AOE-")
        );
        let known = known_sync_state(&db, &[acct.to_string()]);
        assert_eq!(known[acct]["sent"]["uids"], serde_json::json!([3]));
    }

    #[test]
    fn renamed_folder_moves_its_cache_and_rules_and_is_not_reported_removed() {
        let acct = "acc:jan@seznam.cz";
        let mut db = db_with_account(acct);
        let discovered = |names: &[&str], renamed: serde_json::Value| {
            let folders: Vec<serde_json::Value> = names.iter().map(|n| serde_json::json!({"remote_name": n})).collect();
            easymail_core::EventEnvelope::new("folders.discovered", None).with_account_id(acct).with_payload(
                serde_json::json!({"account_id": acct, "folders": folders, "complete": true, "renamed": renamed}),
            )
        };
        persist_events(&mut db, &[discovered(&["INBOX", "Staré"], serde_json::json!([]))]);
        let mut h = header(3, 9, "folder", "Staré");
        h["folder_role"] = serde_json::json!("folder");
        persist_sync_batch(&db, acct, &serde_json::json!({ "messages": [h] }));
        db.save_rule(&rule_record(&rules::Rule {
            id: "r".into(),
            name: "r".into(),
            account_id: Some(acct.into()),
            conditions: vec![rules::Condition {
                field: rules::Field::From,
                op: rules::Op::Contains,
                value: "x".into(),
            }],
            action: rules::RuleAction::Move { folder: "Staré".into() },
            enabled: true,
            order: 1,
        }))
        .unwrap();

        let evt = discovered(&["INBOX", "Archiv"], serde_json::json!([{"from": "Staré", "to": "Archiv"}]));
        persist_events(&mut db, std::slice::from_ref(&evt));
        let report = apply_folder_renames(&db, &evt).expect("renamed");
        assert_eq!(report["renamed"][0]["messages"], 1);
        assert_eq!(report["renamed"][0]["rules"], 1);
        assert!(prune_unlisted_folders(&db, &evt).is_none(), "nothing left to report as removed");
        let new_id = imap_folders::message_id(acct, imap_folders::ROLE_FOLDER, "Archiv", 3);
        let rec = db.messages().get_by_id(&new_id).unwrap().expect("moved");
        assert_eq!(message_row_json(&rec)["folder"], "Archiv");
        assert_eq!(load_rules(&db)[0].action, rules::RuleAction::Move { folder: "Archiv".into() });
    }

    #[test]
    fn server_flag_state_updates_the_cache_but_never_a_waiting_local_change() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let mut read = header(1, 7, "inbox", "INBOX");
        read["flags"] = serde_json::json!(["\\Seen"]);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "INBOX"}],
                "messages": [read, header(2, 7, "inbox", "INBOX"), header(3, 7, "inbox", "INBOX"),
                             header(4, 7, "inbox", "INBOX")]}),
        );
        let id = |uid: u32| imap_folders::message_id(acct, imap_folders::ROLE_INBOX, "INBOX", uid);
        // Message 3: marked read offline, still waiting for the server.
        db.set_message_flag(&id(3), "\\Seen", true).unwrap();
        add_pending_flag(&db, &id(3), "seen", true).unwrap();
        // On the server: 1 unread again, 2 read and starred, 3 still unread, 4 gone.
        let evt = easymail_core::EventEnvelope::new("folder.flags", None)
            .with_account_id(acct.to_string())
            .with_payload(serde_json::json!({"account_id": acct, "folder": "INBOX", "role": "inbox", "uidvalidity": 7,
                               "unseen": [1, 3], "flagged": [2], "removed": [4]}));
        let report = apply_flag_state(&db, &evt).unwrap();
        assert_eq!(report["removed"], serde_json::json!([id(4)]));
        let changed: HashMap<String, (bool, bool)> = report["changed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["id"].as_str().unwrap().to_string(), (c["is_read"] == true, c["is_flagged"] == true)))
            .collect();
        assert_eq!(changed.get(&id(1)), Some(&(false, false)));
        assert_eq!(changed.get(&id(2)), Some(&(true, true)));
        assert!(!changed.contains_key(&id(3)), "the waiting local change wins");
        let row = |uid| message_row_json(&db.messages().get_by_id(&id(uid)).unwrap().unwrap());
        assert_eq!((row(1)["is_read"].clone(), row(2)["is_flagged"].clone()), (false.into(), true.into()));
        assert_eq!(row(3)["is_read"], true);
        assert!(db.messages().get_by_id(&id(4)).unwrap().is_none());
        // Nothing new: nothing to report.
        assert!(apply_flag_state(&db, &evt).is_none());
        // A change the user just made is not undone by an older server answer.
        note_local_flag_change(&id(2));
        let evt2 = easymail_core::EventEnvelope::new("folder.flags", None).with_payload(serde_json::json!({
            "account_id": acct, "folder": "INBOX", "role": "inbox", "uidvalidity": 7,
            "unseen": [1, 2, 3], "flagged": [], "removed": []}));
        assert!(apply_flag_state(&db, &evt2).is_none());
    }

    /// Windows does not let a database another process (here: a connection)
    /// still has open be renamed: the restore is refused, nothing changes.
    /// The restart therefore waits for the previous instance to exit.
    #[cfg(windows)]
    #[test]
    fn restore_of_a_database_still_open_changes_nothing() {
        let dir = std::env::temp_dir().join(format!("em-restore-open-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("easymail.db");
        let key = easymail_crypto::generate_database_key();
        let mut db = Database::open(&db_path, &key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        db.save_settings("marker", "{\"v\":1}").unwrap();
        std::fs::create_dir_all(backups_dir(&db_path)).unwrap();
        db.backup_to(&backups_dir(&db_path).join("easymail-20260101-000000.db"), &key).unwrap();
        db.save_settings("marker", "{\"v\":2}").unwrap();

        std::fs::write(dir.join(RESTORE_MARKER), r#"{"backup": "easymail-20260101-000000.db"}"#).unwrap();
        apply_pending_restore(&db_path, &key); // `db` is still open
        let result: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(RESTORE_RESULT)).unwrap()).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["message_key"], "restore.keep_failed");
        drop(db);
        let db = Database::open(&db_path, &key).unwrap();
        assert_eq!(db.load_settings("marker").unwrap().as_deref(), Some("{\"v\":2}"), "the current state stays");
        assert!(list_backups(&db_path).iter().all(|b| !b.0.starts_with("pre-restore-")));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backups_are_listed_pruned_and_restored_at_the_next_start() {
        let dir = std::env::temp_dir().join(format!("em-restore-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("easymail.db");
        let key = easymail_crypto::generate_database_key();
        {
            let mut db = Database::open(&db_path, &key).unwrap();
            db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
            db.save_settings("marker", "{\"v\":1}").unwrap();
            std::fs::create_dir_all(backups_dir(&db_path)).unwrap();
            db.backup_to(&backups_dir(&db_path).join("easymail-20260101-000000.db"), &key).unwrap();
            db.save_settings("marker", "{\"v\":2}").unwrap(); // a later change
        }
        // Only file names inside the backups folder are accepted.
        assert!(backup_file(&db_path, "..\\x.db").is_err() && backup_file(&db_path, "x.txt").is_err());
        assert_eq!(list_backups(&db_path)[0].0, "easymail-20260101-000000.db");

        // Scheduled restore: applied before the database opens; the current one is kept.
        std::fs::write(dir.join(RESTORE_MARKER), r#"{"backup": "easymail-20260101-000000.db"}"#).unwrap();
        apply_pending_restore(&db_path, &key);
        assert!(!dir.join(RESTORE_MARKER).exists(), "never a restore loop");
        let result: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(RESTORE_RESULT)).unwrap()).unwrap();
        assert_eq!(result["ok"], true);
        let db = Database::open(&db_path, &key).unwrap();
        assert_eq!(db.load_settings("marker").unwrap().as_deref(), Some("{\"v\":1}"), "the backup's state");
        drop(db);
        let kept = result["previous_kept_as"].as_str().unwrap().to_string();
        let previous = Database::open(&backups_dir(&db_path).join(&kept), &key).unwrap();
        assert_eq!(previous.load_settings("marker").unwrap().as_deref(), Some("{\"v\":2}"), "nothing is lost");
        drop(previous);

        // A broken backup is refused and the database stays.
        std::fs::write(backups_dir(&db_path).join("easymail-20260102-000000.db"), b"not a database").unwrap();
        std::fs::write(dir.join(RESTORE_MARKER), r#"{"backup": "easymail-20260102-000000.db"}"#).unwrap();
        apply_pending_restore(&db_path, &key);
        let result: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(RESTORE_RESULT)).unwrap()).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(
            Database::open(&db_path, &key).unwrap().load_settings("marker").unwrap().as_deref(),
            Some("{\"v\":1}")
        );

        // Retention: the newest automatic backups stay, pre-restore copies too.
        for n in 3..9 {
            std::fs::write(backups_dir(&db_path).join(format!("easymail-2026010{n}-000000.db")), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let removed = prune_backups(&db_path, 3);
        assert_eq!(removed.len(), 5);
        let left: Vec<String> = list_backups(&db_path).into_iter().map(|b| b.0).collect();
        assert!(left.contains(&"easymail-20260108-000000.db".to_string()) && left.contains(&kept));
        assert_eq!(left.iter().filter(|n| n.starts_with("easymail-")).count(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sender_authentication_is_kept_with_the_body() {
        let acct = "acc:jan@seznam.cz";
        let mut db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "INBOX"}],
                                                          "messages": [header(1, 7, "inbox", "INBOX")]}),
        );
        let id = imap_folders::message_id(acct, imap_folders::ROLE_INBOX, "INBOX", 1);
        let body = |auth: serde_json::Value| {
            easymail_core::EventEnvelope::new("message.body_loaded", None)
                .with_payload(serde_json::json!({"message_id": id, "text_body": "Text", "authentication": auth}))
        };
        persist_events(&mut db, &[body(serde_json::json!({"verdict": "pass", "short_cs": "Odesílatel ověřen"}))]);
        let meta = |db: &Database| -> serde_json::Value {
            serde_json::from_str(&db.messages().get_body(&id).unwrap().unwrap().source_metadata).unwrap()
        };
        assert_eq!(meta(&db)["authentication"]["verdict"], "pass");
        // Loaded again from the in-memory cache (no result in the event): the stored one stays.
        persist_events(&mut db, &[body(serde_json::Value::Null)]);
        assert_eq!(meta(&db)["authentication"]["verdict"], "pass");
    }

    #[test]
    fn every_account_has_its_own_inbox() {
        let (jan, eva) = ("acc:jan@seznam.cz", "acc:eva@gmail.com");
        let db = db_with_account(jan);
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: eva.into(),
                provider: "gmail".into(),
                display_name: "Eva".into(),
                email_address: "eva@gmail.com".into(),
                status: "active".into(),
                auth_method: "oauth2".into(),
                imap_config: "{}".into(),
                smtp_config: "{}".into(),
                sync_preferences: "{}".into(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
        for (acct, uids) in [(jan, [1u32, 2]), (eva, [7, 8])] {
            let messages: Vec<serde_json::Value> = uids.iter().map(|u| header(*u, 3, "inbox", "INBOX")).collect();
            persist_sync_batch(
                &db,
                acct,
                &serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": messages}),
            );
        }
        let uids = |fid: &str| -> Vec<u32> {
            let mut v: Vec<u32> = db.messages().list_by_folder(fid, 0).unwrap().iter().map(|r| r.uid).collect();
            v.sort_unstable();
            v
        };
        assert_eq!(uids(&format!("{jan}:INBOX")), vec![1, 2], "only Jan's inbox");
        assert_eq!(uids(&format!("{eva}:INBOX")), vec![7, 8], "only Eva's inbox");
        assert_eq!(uids("INBOX"), vec![1, 2, 7, 8], "the unified inbox still lists every account");
    }

    #[test]
    fn only_new_unread_mail_is_reported_for_the_sound() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        // First download of the inbox: nothing is "new mail".
        let first = persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": [header(1, 7, "inbox", "INBOX")]}),
        );
        let mut tally = NewMailTally::default();
        tally.add(&first);
        assert!(tally.take().is_none());
        let mut unread = header(2, 7, "inbox", "INBOX");
        unread["flags"] = serde_json::json!([]);
        let fresh =
            persist_sync_batch(&db, acct, &serde_json::json!({"messages": [unread, header(3, 7, "inbox", "INBOX")]}));
        assert_eq!(fresh.len(), 2, "both are new in an incremental sync");
        // Several batches of one sync, then the sync ends: one report for all.
        let mut more = header(4, 7, "inbox", "INBOX");
        more["flags"] = serde_json::json!([]);
        let later = persist_sync_batch(&db, acct, &serde_json::json!({"messages": [more]}));
        tally.add(&fresh);
        tally.add(&later);
        assert_eq!(
            tally.take().unwrap(),
            serde_json::json!({"count": 2, "accounts": [acct]}),
            "a message already read elsewhere makes no sound"
        );
        assert!(tally.take().is_none(), "reported once");
    }

    #[test]
    fn pending_flags_replace_each_other_and_survive_in_the_db() {
        let db = db_with_account("acc:jan@seznam.cz");
        add_pending_flag(&db, "m1", "seen", true).unwrap();
        add_pending_flag(&db, "m1", "flagged", true).unwrap();
        add_pending_flag(&db, "m1", "seen", false).unwrap();
        let items = load_pending_flags(&db);
        assert_eq!(items.len(), 1, "read and back to unread offline: nothing to send");
        assert_eq!(
            items[0],
            serde_json::json!({ "message_id": "m1", "flag": "flagged", "value": true, "base": false })
        );
        add_pending_flag(&db, "m2", "seen", false).unwrap();
        add_pending_flag(&db, "m2", "seen", true).unwrap();
        add_pending_flag(&db, "m2", "seen", false).unwrap();
        assert_eq!(load_pending_flags(&db)[1]["base"], true, "the state before the first change is kept");
        // Items stored before `base` existed: the opposite of their value.
        save_pending_flags(&db, &[serde_json::json!({ "message_id": "m3", "flag": "seen", "value": true })]).unwrap();
        add_pending_flag(&db, "m3", "seen", false).unwrap();
        assert!(load_pending_flags(&db).is_empty());
        save_pending_flags(&db, &[]).unwrap();
        assert!(load_pending_flags(&db).is_empty());
    }

    #[test]
    fn move_rules_to_missing_folders_are_not_run() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "INBOX"}, {"remote_name": "Finance"}]}),
        );
        let rule = |id: &str, folder: &str| rules::Rule {
            id: id.into(),
            name: id.into(),
            account_id: Some(acct.into()),
            conditions: vec![rules::Condition {
                field: rules::Field::Subject,
                op: rules::Op::Contains,
                value: "x".into(),
            }],
            action: rules::RuleAction::Move { folder: folder.into() },
            enabled: true,
            order: 1,
        };
        let star = rules::Rule { action: rules::RuleAction::Star, ..rule("star", "") };
        let (ok, broken) = split_broken_rules(&db, vec![rule("ok", "Finance"), rule("gone", "Smazaná"), star]);
        assert_eq!(ok.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["ok", "star"]);
        assert_eq!(broken.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["gone"]);
    }

    #[test]
    fn folders_gone_from_the_server_are_removed_safely_and_reported() {
        let acct = "acc:jan@seznam.cz";
        let mut db = db_with_account(acct);
        let list = |names: &[&str], complete: bool| {
            let folders: Vec<serde_json::Value> = names
                .iter()
                .map(|n| serde_json::json!({ "remote_name": n, "delimiter": "/", "selectable": true }))
                .collect();
            easymail_core::EventEnvelope::new("folders.discovered", None)
                .with_account_id(acct)
                .with_payload(serde_json::json!({ "account_id": acct, "folders": folders, "complete": complete }))
        };
        let first = list(&["INBOX", "Staré", "Staré/Dítě", "Projekty"], true);
        persist_events(&mut db, std::slice::from_ref(&first));
        let mut h = header(4, 1, "folder", "Staré");
        h["folder_role"] = serde_json::json!("folder");
        persist_sync_batch(&db, acct, &serde_json::json!({ "messages": [h] }));
        db.save_rule(&rule_record(&rules::Rule {
            id: "r".into(),
            name: "Do starých".into(),
            account_id: Some(acct.into()),
            conditions: vec![rules::Condition {
                field: rules::Field::From,
                op: rules::Op::Contains,
                value: "x".into(),
            }],
            action: rules::RuleAction::Move { folder: "Staré".into() },
            enabled: true,
            order: 1,
        }))
        .unwrap();

        // An interrupted LIST removes nothing.
        let partial = list(&["INBOX"], false);
        persist_events(&mut db, std::slice::from_ref(&partial));
        assert!(prune_unlisted_folders(&db, &partial).is_none());
        assert!(db.folders().get_by_name(acct, "Projekty").unwrap().is_some());

        // "Staré" is gone on the server, its child is still listed.
        let now = list(&["INBOX", "Staré/Dítě", "Projekty"], true);
        persist_events(&mut db, std::slice::from_ref(&now));
        let report = prune_unlisted_folders(&db, &now).expect("reported");
        assert_eq!(
            report["folders"],
            serde_json::json!([
            { "remote_name": "Staré", "display_name": "Staré", "cached_messages": 1, "rules": 1 }])
        );
        assert!(db.folders().get_by_name(acct, "Staré").unwrap().is_none());
        let child = db.folders().get_by_name(acct, "Staré/Dítě").unwrap().expect("child survives the parent");
        assert_eq!(child.parent_id, None);
        assert!(
            db.messages()
                .get_by_id(&imap_folders::message_id(acct, imap_folders::ROLE_FOLDER, "Staré", 4))
                .unwrap()
                .is_none()
        );
        assert!(db.folders().get_by_name(acct, "INBOX").unwrap().is_some());
        assert!(prune_unlisted_folders(&db, &now).is_none(), "nothing more to remove");
        assert_eq!(load_rules(&db).len(), 1, "rules are kept; the user is told about them");
    }

    #[test]
    fn folder_list_is_stored_even_without_new_mail() {
        let acct = "acc:jan@seznam.cz";
        let mut db = db_with_account(acct);
        let evt = easymail_core::EventEnvelope::new("folders.discovered", None).with_account_id(acct).with_payload(
            serde_json::json!({ "account_id": acct, "folders": [
                {"remote_name": "Projekty", "delimiter": "/", "selectable": true},
                {"remote_name": "Projekty/Nová", "delimiter": "/", "selectable": true}]}),
        );
        assert!(persist_events(&mut db, &[evt]).is_empty(), "no messages, no rule scope");
        let child = db.folders().get_by_name(acct, "Projekty/Nová").unwrap().expect("stored");
        assert_eq!(child.parent_id, Some(deterministic_folder_id(acct, "Projekty")));
    }

    #[test]
    fn folder_hierarchy_comes_from_the_list_delimiter() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [
                {"remote_name": "INBOX", "delimiter": ".", "selectable": true},
                {"remote_name": "INBOX.Archiv", "delimiter": ".", "selectable": false},
                {"remote_name": "INBOX.Archiv.2026", "delimiter": "."},
                {"remote_name": "Flat", "delimiter": null},
            ]}),
        );
        let get = |n: &str| folder_json(&db.folders().get_by_name(acct, n).unwrap().unwrap());
        assert_eq!(get("INBOX.Archiv.2026")["parent_id"], deterministic_folder_id(acct, "INBOX.Archiv"));
        assert_eq!(get("INBOX.Archiv")["parent_id"], deterministic_folder_id(acct, "INBOX"));
        assert_eq!(get("INBOX.Archiv")["selectable"], false);
        assert!(get("Flat")["parent_id"].is_null());
        assert!(get("INBOX")["parent_id"].is_null());
        // A later message batch for the folder keeps its place in the hierarchy.
        let mut h = header(1, 3, "folder", "INBOX.Archiv.2026");
        h["folder_role"] = serde_json::json!("folder");
        persist_sync_batch(&db, acct, &serde_json::json!({"messages": [h]}));
        assert_eq!(get("INBOX.Archiv.2026")["parent_id"], deterministic_folder_id(acct, "INBOX.Archiv"));
    }

    #[test]
    fn on_demand_folders_get_their_own_ids_and_never_touch_rules_or_inbox() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "Ko&AWE-", "special_use": "\\Trash"}],
                                                          "messages": [header(1, 5, "inbox", "INBOX")]}),
        );
        let mut h = header(9, 3, "folder", "Ko&AWE-");
        h["folder_role"] = serde_json::json!("folder");
        let fresh = persist_sync_batch(&db, acct, &serde_json::json!({"messages": [h]}));
        assert!(fresh.is_empty(), "rules run on the inbox only");
        let id = imap_folders::message_id(acct, imap_folders::ROLE_FOLDER, "Ko&AWE-", 9);
        let rec = db.messages().get_by_id(&id).unwrap().expect("stored under its folder id");
        assert_eq!(rec.folder_id, deterministic_folder_id(acct, "Ko&AWE-"));
        let trash = db.folders().get_by_name(acct, "Ko&AWE-").unwrap().unwrap();
        assert_eq!(trash.special_use.as_deref(), Some("\\Trash"), "role from LIST is kept");
        assert_eq!(imap_folders::parse_message_ref(&id).mailbox.as_deref(), Some("Ko&AWE-"));
        let rows = db.messages().list_by_folder(&deterministic_folder_id(acct, "Ko&AWE-"), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(db.messages().list_by_folder(&deterministic_folder_id(acct, "INBOX"), 10).unwrap().len(), 1);
    }

    #[test]
    fn rules_apply_only_to_new_inbox_mail_and_local_state_follows_the_server() {
        let acct = "acc:jan@seznam.cz";
        let mut db = db_with_account(acct);
        let rule = rules::Rule {
            id: "r1".into(),
            name: "Faktury".into(),
            account_id: Some(acct.into()),
            conditions: vec![rules::Condition {
                field: rules::Field::Subject,
                op: rules::Op::Contains,
                value: "zpráva 2".into(),
            }],
            action: rules::RuleAction::Move { folder: "Finance".into() },
            enabled: true,
            order: 1,
        };
        db.save_rule(&rule_record(&rule)).unwrap();
        assert_eq!(load_rules(&db), vec![rule]);

        // First download of the mailbox: nothing is processed by rules.
        let first = persist_sync_batch(&db, acct, &serde_json::json!({"messages": [header(1, 5, "inbox", "INBOX")]}));
        assert!(first.is_empty());
        // Incremental sync: the new message is in scope and matches.
        let fresh = persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"messages": [header(2, 5, "inbox", "INBOX"), header(1, 5, "inbox", "INBOX")]}),
        );
        assert_eq!(fresh.iter().map(|r| r.uid).collect::<Vec<_>>(), vec![2]);
        let work = rule_work(&load_rules(&db), &fresh);
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].1[0].1, rules::RuleAction::Move { folder: "Finance".into() });

        // A failed move leaves the message; a confirmed one removes it locally.
        let applied = |ok: bool| {
            easymail_core::EventEnvelope::new("rule.applied", None).with_payload(serde_json::json!({
            "message_id": format!("{acct}:INBOX:2"), "action": "move", "ok": ok }))
        };
        persist_events(&mut db, &[applied(false)]);
        assert!(db.messages().get_by_id(&format!("{acct}:INBOX:2")).unwrap().is_some());
        persist_events(&mut db, &[applied(true)]);
        assert!(db.messages().get_by_id(&format!("{acct}:INBOX:2")).unwrap().is_none());
    }

    #[test]
    fn diagnostic_report_has_setup_and_counts_but_no_personal_data() {
        let acct = "acc:jan.novak@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [{"remote_name": "INBOX"}, {"remote_name": "Faktury Novák"},
                            {"remote_name": "[Gmail]/Ko&AWE-", "special_use": "\\Trash"}],
                "messages": [header(1, 5, "inbox", "INBOX"), header(2, 7, "folder", "Faktury Novák")]}),
        );
        let logs =
            vec![r#"{"event_code":"sync.completed","params":{"account":"acc:jan.novak@seznam.cz"}}"#.to_string()];
        let report = build_diagnostic_report(Some(&db), "1.0", true, &logs);
        for expected in [
            "Verze aplikace: 1.0",
            "Režim offline: ano",
            "Účty: 1",
            "poskytovatel=seznam",
            "přihlášení=password",
            "zprávy v mezipaměti=2",
            "Fronta k odeslání: prázdná",
            "Poslední záznamy protokolu (1)",
            "sync.completed",
            "Zprávy podle složek: Doručená 1, Odeslaná: složka nenalezena, Koš 0, Nevyžádaná: složka nenalezena",
            "ostatní složky 1 (z toho jen podsložky 0, se zprávami 1), zpráv 1",
        ] {
            assert!(report.contains(expected), "missing {expected:?} in\n{report}");
        }
        assert!(!report.contains("jan.novak"), "address leaked:\n{report}");
        assert!(!report.contains("Jan"), "display name leaked:\n{report}");
        assert!(!report.contains("Faktury") && !report.contains("Novák"), "folder name leaked:\n{report}");
        let none = build_diagnostic_report(None, "", false, &[]);
        assert!(none.contains("Databáze: není otevřená"));
    }

    #[test]
    fn only_ordinary_folders_without_subfolders_can_be_renamed_or_deleted() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [{"remote_name": "INBOX"}, {"remote_name": "Ko&AWE-", "special_use": "\\Trash"},
                            {"remote_name": "Archiv", "delimiter": "/"}, {"remote_name": "Archiv/2025", "delimiter": "/"},
                            {"remote_name": "Projekty", "delimiter": "/"}],
                "messages": [header(4, 9, "folder", "Projekty")]}),
        );
        let code = |name: &str| editable_folder(&db, acct, name).map(|_| ()).unwrap_err().message_key;
        assert_eq!(code("INBOX"), "folder.special");
        assert_eq!(code("Ko&AWE-"), "folder.special");
        assert_eq!(code("Archiv"), "folder.has_subfolders");
        assert_eq!(code("Neni"), "folder.unknown_mailbox");
        assert!(editable_folder(&db, acct, "Archiv/2025").is_ok() && editable_folder(&db, acct, "Projekty").is_ok());

        // Rename: the cache moves to the new folder row.
        let old = editable_folder(&db, acct, "Projekty").unwrap();
        db.folders()
            .upsert(&FolderRecord {
                id: deterministic_folder_id(acct, "Zakazky"),
                remote_name: "Zakazky".into(),
                ..old
            })
            .unwrap();
        let report = rename_cached_folder(&db, acct, "Projekty", "Zakazky").unwrap();
        assert_eq!(report["messages"], 1);
        assert!(db.folders().get_by_name(acct, "Projekty").unwrap().is_none());
        let moved = db.messages().list_by_folder(&deterministic_folder_id(acct, "Zakazky"), 0).unwrap();
        assert_eq!(moved[0].id, imap_folders::message_id(acct, imap_folders::ROLE_FOLDER, "Zakazky", 4));
    }

    #[test]
    fn sync_state_covers_other_folders_so_they_fetch_only_new_mail() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
            "folders": [{"remote_name": "INBOX"}, {"remote_name": "Projekty"}],
            "messages": [header(1, 5, "inbox", "INBOX"), header(3, 9, "folder", "Projekty")]}),
        );
        let known = known_sync_state(&db, &[acct.to_string()]);
        assert_eq!(known[acct]["Projekty"]["uids"], serde_json::json!([3]));
        assert_eq!(known[acct]["Projekty"]["uidvalidity"], 9);
        assert!(known[acct].get("INBOX").is_none(), "the inbox stays under its role key");
        let parsed = imap_folders::parse_known(&serde_json::json!({"known": known}), acct);
        assert!(parsed.contains_key("Projekty") && parsed.contains_key("inbox"));
    }

    #[test]
    fn list_rows_carry_decoded_headers_and_a_sort_time() {
        assert_eq!(rfc2822_timestamp("Mon, 17 Nov 2026 10:00:00 +0100"), Some(1_794_906_000));
        assert_eq!(rfc2822_timestamp("Mon, 17 Nov 2026 10:00:00 +0100 (CET)"), Some(1_794_906_000));
        assert_eq!(rfc2822_timestamp("nesmysl"), None);
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let mut h = header(1, 5, "inbox", "INBOX");
        h["subject"] = serde_json::json!("=?utf-8?q?Faktura_=C4=8D=C3=ADslo?= 7");
        h["sender"] = serde_json::json!("=?utf-8?b?UGV0ciDFoGtvZGE=?= <petr@x.cz>");
        persist_sync_batch(&db, acct, &serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": [h]}));
        let row = message_row_json(&db.messages().get_by_id(&format!("{acct}:INBOX:1")).unwrap().unwrap());
        assert_eq!(row["subject"], "Faktura číslo 7");
        assert_eq!(row["sender"], "Petr Škoda <petr@x.cz>");
        assert_eq!(row["timestamp"], 1_794_906_000);
    }

    #[test]
    fn older_messages_are_listed_for_a_header_refresh_and_the_refresh_keeps_their_body() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({"folders": [{"remote_name": "INBOX"}],
                                                          "messages": [header(1, 5, "inbox", "INBOX")]}),
        );
        let inbox = deterministic_folder_id(acct, "INBOX");
        // A row as stored by an older version: envelope without content_type.
        db.connection()
            .execute("UPDATE messages SET envelope = json_remove(envelope, '$.content_type') WHERE uid = 1;", [])
            .unwrap();
        assert_eq!(db.messages().uids_missing_header_fields(acct, &inbox, 500).unwrap(), vec![1]);
        let known = known_sync_state(&db, &[acct.to_string()]);
        assert_eq!(known[acct]["inbox"]["refresh"], serde_json::json!([1]));

        let id = format!("{acct}:INBOX:1");
        db.messages()
            .save_body(&MessageBodyRecord {
                message_id: id.clone(),
                text_content: Some("tělo".into()),
                parsing_state: "parsed".into(),
                content_hash: String::new(),
                source_metadata: "{}".into(),
                created_at: chrono::Utc::now().to_rfc3339(),
            })
            .unwrap();
        let mut h = header(1, 5, "inbox", "INBOX");
        h["content_type"] = serde_json::json!("multipart/mixed; boundary=x");
        h["message_id"] = serde_json::json!("<m1@x>");
        persist_sync_batch(&db, acct, &serde_json::json!({"messages": [h]}));
        assert!(db.messages().uids_missing_header_fields(acct, &inbox, 500).unwrap().is_empty());
        let row = message_row_json(&db.messages().get_by_id(&id).unwrap().unwrap());
        assert_eq!(row["has_attachments"], true);
        assert_eq!(row["message_id"], "<m1@x>");
        assert_eq!(db.messages().get_body(&id).unwrap().unwrap().text_content.as_deref(), Some("tělo"), "body kept");
    }

    #[test]
    fn attachment_indicator_and_threading_headers_reach_the_ui() {
        assert!(content_type_suggests_attachments("multipart/mixed; boundary=x"));
        assert!(content_type_suggests_attachments("application/pdf"));
        assert!(!content_type_suggests_attachments("multipart/alternative; boundary=x"));
        assert!(!content_type_suggests_attachments("text/plain; charset=utf-8"));

        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        let mut h = header(3, 5, "inbox", "INBOX");
        h["content_type"] = serde_json::json!("multipart/mixed; boundary=q");
        h["references"] = serde_json::json!("<a@x.cz> <b@x.cz>");
        h["in_reply_to"] = serde_json::json!("<b@x.cz>");
        h["message_id"] = serde_json::json!("<c@x.cz>");
        persist_sync_batch(&db, acct, &serde_json::json!({"folders": [{"remote_name": "INBOX"}], "messages": [h]}));
        let rec = db.messages().get_by_id(&format!("{acct}:INBOX:3")).unwrap().unwrap();
        let row = message_row_json(&rec);
        assert_eq!(row["has_attachments"], true);
        assert_eq!(row["references"], "<a@x.cz> <b@x.cz>");
        assert_eq!(row["in_reply_to"], "<b@x.cz>");
        assert_eq!(row["message_id"], "<c@x.cz>");

        persist_sync_batch(&db, acct, &serde_json::json!({"messages": [header(4, 5, "inbox", "INBOX")]}));
        let old = message_row_json(&db.messages().get_by_id(&format!("{acct}:INBOX:4")).unwrap().unwrap());
        assert!(old["has_attachments"].is_null(), "unknown is not reported as 'no attachments'");
    }

    #[test]
    fn synced_headers_are_searchable_within_the_ui_view_scope() {
        let acct = "acc:jan@seznam.cz";
        let db = db_with_account(acct);
        persist_sync_batch(
            &db,
            acct,
            &serde_json::json!({
                "folders": [{"remote_name": "INBOX"}, {"remote_name": "Sent", "special_use": "\\Sent"}],
                "messages": [header(1, 5, "inbox", "INBOX"), header(9, 7, "sent", "Sent")],
            }),
        );
        let run = |folder: Option<&str>, text: &str| {
            let scope = search_scope_for(&db, folder).expect("scope known");
            db.search_messages(&SearchQuery {
                text: text.into(),
                folder: scope,
                account_id: None,
                only_unread: false,
                only_starred: false,
                limit: 50,
            })
            .unwrap()
        };

        // Sender is indexed from the envelope's `from` (the 0001 index never had it).
        assert_eq!(run(None, "eva@firma.cz").total_matches, 2);
        let inbox = run(Some("INBOX"), "zprava");
        assert_eq!(inbox.messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec![format!("{acct}:INBOX:1")]);
        assert_eq!(inbox.bodies_not_searched, 1, "header-only message is reported, not presented as searched");
        let sent = run(Some(&format!("{acct}:SENT")), "zprava");
        assert_eq!(sent.messages[0].id, format!("{acct}:SENT:9"));
        assert!(search_scope_for(&db, Some("acc:nikdo@x.cz:SENT")).is_none());
        assert_eq!(message_row_json(&sent.messages[0])["status"], "Přečteno");
    }
}

#[cfg(test)]
mod draft_persistence_tests {
    use super::*;

    fn open_file_db(path: &Path, key: &[u8; 32]) -> Database {
        let mut db = Database::open(path, key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        db
    }

    fn add_account(db: &Database, id: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        db.accounts()
            .create(&AccountRecord {
                id: id.to_string(),
                provider: "seznam".to_string(),
                display_name: "Jan".to_string(),
                email_address: "jan@seznam.cz".to_string(),
                status: "active".to_string(),
                auth_method: "password".to_string(),
                imap_config: "{}".to_string(),
                smtp_config: "{}".to_string(),
                sync_preferences: "{}".to_string(),
                created_at: now.clone(),
                updated_at: now,
            })
            .unwrap();
    }

    fn params(body: &str) -> serde_json::Value {
        serde_json::json!({
            "account_id": "acc-1", "to": ["Eva <eva@firma.cz>"], "cc": [], "bcc": ["tajna@firma.cz"],
            "subject": "Nabídka", "body": body, "in_reply_to": "<a@firma.cz>", "references": "<a@firma.cz>",
            "attachments": [{"id": "x", "filename": "nabidka.pdf", "file_path": "C:/tmp/nabidka.pdf", "size": 3}],
        })
    }

    #[test]
    fn draft_survives_reopening_the_encrypted_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("easymail.db");
        let key = easymail_crypto::generate_database_key();
        {
            let db = open_file_db(&path, &key);
            add_account(&db, "acc-1");
            persist_draft(&db, "d-1", &params("první verze")).unwrap();
            let second = persist_draft(&db, "d-1", &params("druhá verze")).unwrap();
            assert_eq!(second.revision, 2, "re-saving the same draft bumps its revision");
        }

        let db = open_file_db(&path, &key);
        let drafts = db.drafts().list_all().unwrap();
        assert_eq!(drafts.len(), 1, "autosaves of one draft never create copies");
        let dto = draft_record_json(&drafts[0]);
        assert_eq!(dto["id"], "d-1");
        assert_eq!(dto["body"], "druhá verze");
        assert_eq!(dto["to"], serde_json::json!(["Eva <eva@firma.cz>"]));
        assert_eq!(dto["bcc"], serde_json::json!(["tajna@firma.cz"]));
        assert_eq!(dto["in_reply_to"], "<a@firma.cz>");
        assert_eq!(dto["attachments"][0]["filename"], "nabidka.pdf");
        assert_eq!(dto["revision"], 2);

        db.drafts().delete("d-1").unwrap();
        assert!(db.drafts().list_all().unwrap().is_empty());
    }

    #[test]
    fn draft_for_unknown_account_is_an_error_not_a_silent_success() {
        let key = easymail_crypto::generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        let err = persist_draft(&db, "d-1", &params("text")).unwrap_err();
        assert_eq!(err.code, "STORAGE_CORRUPT");
        assert!(db.drafts().list_all().unwrap().is_empty());
    }

    #[test]
    fn drafts_are_listed_per_account_and_newest_first() {
        let key = easymail_crypto::generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        add_account(&db, "acc-1");
        persist_draft(&db, "d-old", &params("starý")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        persist_draft(&db, "d-new", &params("nový")).unwrap();
        let ids: Vec<String> = db.drafts().list_by_account("acc-1").unwrap().into_iter().map(|d| d.id).collect();
        assert_eq!(ids, vec!["d-new", "d-old"]);
        assert!(db.drafts().list_by_account("acc-jiny").unwrap().is_empty());
    }
}

#[cfg(test)]
mod outbox_store_tests {
    use super::*;
    use easymail_core::SmtpDeliveryResult;
    use easymail_core::outbox_service::{AttemptOutcome, OutboxService};

    fn store_on(path: &Path, key: &[u8; 32]) -> Arc<DbOutboxStore> {
        let mut db = Database::open(path, key).unwrap();
        db.apply_migrations(easymail_storage::migrations::MIGRATIONS).unwrap();
        if db.accounts().get_by_id("acc-1").unwrap().is_none() {
            let now = chrono::Utc::now().to_rfc3339();
            db.accounts()
                .create(&AccountRecord {
                    id: "acc-1".into(),
                    provider: "seznam".into(),
                    display_name: "Jan".into(),
                    email_address: "jan@seznam.cz".into(),
                    status: "active".into(),
                    auth_method: "password".into(),
                    imap_config: "{}".into(),
                    smtp_config: "{}".into(),
                    sync_preferences: "{}".into(),
                    created_at: now.clone(),
                    updated_at: now,
                })
                .unwrap();
        }
        Arc::new(DbOutboxStore { database: Arc::new(Mutex::new(Some(db))) })
    }

    fn service(store: Arc<DbOutboxStore>) -> OutboxService {
        OutboxService::new(store, Arc::new(|_| {}))
    }

    fn queued_item() -> OutboxItem {
        let mut item = OutboxItem::new(
            "acc-1",
            "jan@seznam.cz",
            vec!["eva@firma.cz".into(), "skryta@firma.cz".into()], // second one is Bcc: only in the envelope
            "Nabídka",
            b"To: eva@firma.cz\r\nSubject: x\r\n\r\nahoj\r\n".to_vec(),
            5,
        );
        item.draft_id = Some("d-1".into());
        item
    }

    #[test]
    fn queued_message_with_bcc_envelope_survives_restart_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (path, key) = (dir.path().join("e.db"), easymail_crypto::generate_database_key());
        let original = service(store_on(&path, &key)).enqueue(queued_item(), None).unwrap();

        let restored = service(store_on(&path, &key));
        assert_eq!(restored.restore().unwrap(), vec![original.id.clone()]);
        let item = restored.get(&original.id).unwrap();
        assert_eq!(item.recipients, vec!["eva@firma.cz", "skryta@firma.cz"]);
        assert_eq!(item.serialized_message, original.serialized_message);
        assert_eq!(item.idempotency_key, original.idempotency_key);
        assert_eq!(item.draft_id.as_deref(), Some("d-1"));
        assert_eq!(item.send_delay_seconds, 5);
    }

    #[test]
    fn crash_during_transmission_is_delivery_unknown_after_restart_and_not_resent() {
        let dir = tempfile::tempdir().unwrap();
        let (path, key) = (dir.path().join("e.db"), easymail_crypto::generate_database_key());
        let first = service(store_on(&path, &key));
        let id = first.enqueue(queued_item(), None).unwrap().id;
        // "Crash" inside the network call: SENDING is stored, the result never is.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            first.attempt(&id, |_| panic!("process died during SMTP DATA"))
        }));

        let second = service(store_on(&path, &key));
        assert!(second.restore().unwrap().is_empty(), "nothing is scheduled for sending");
        assert_eq!(second.get(&id).unwrap().state, OutboxState::DeliveryUnknown);
        let mut sent_again = false;
        assert_eq!(
            second.attempt(&id, |_| {
                sent_again = true;
                SmtpDeliveryResult::Sent
            }),
            AttemptOutcome::Done
        );
        assert!(!sent_again);

        let third = service(store_on(&path, &key));
        third.restore().unwrap();
        assert_eq!(third.get(&id).unwrap().state, OutboxState::DeliveryUnknown, "state is durable");
    }

    #[test]
    fn draft_is_deleted_only_when_the_message_is_confirmed_sent() {
        let dir = tempfile::tempdir().unwrap();
        let (path, key) = (dir.path().join("e.db"), easymail_crypto::generate_database_key());
        let store = store_on(&path, &key);
        store
            .with_db(|db| {
                persist_draft(db, "d-1", &serde_json::json!({"account_id": "acc-1", "body": "text"})).map(|_| ())
            })
            .unwrap();
        let svc = service(store.clone());
        let draft_count = || store.with_db(|db| db.drafts().list_all()).unwrap().len();

        let failed = svc.enqueue(queued_item(), None).unwrap().id;
        svc.attempt(&failed, |_| SmtpDeliveryResult::Permanent("550".into()));
        assert_eq!(draft_count(), 1, "a rejected message keeps its draft");

        let ok = svc.enqueue(queued_item(), None).unwrap().id;
        svc.attempt(&ok, |_| SmtpDeliveryResult::Sent);
        assert_eq!(draft_count(), 0);
    }

    #[test]
    fn enqueue_without_database_fails_instead_of_pretending() {
        let store = Arc::new(DbOutboxStore { database: Arc::new(Mutex::new(None)) });
        let err = service(store).enqueue(queued_item(), None).unwrap_err();
        assert_eq!(err.code, "STORAGE_LOCKED");
    }
}

/// Pending flag changes against a real IMAP server (GreenMail over TLS, see
/// crates/easymail-core/tests/greenmail.rs for the setup):
///   cargo test -p easymail-python --features integration-tests pending_flags_reach -- --nocapture
#[cfg(all(test, feature = "integration-tests"))]
mod pending_flags_integration {
    use super::sync_persistence_tests::db_with_account;
    use super::*;
    use std::time::{Duration, Instant};

    const ACCT: &str = "acc:jan@example.test";

    fn wait(
        core: &EasyMailCore,
        done: impl Fn(&easymail_core::EventEnvelope) -> bool,
    ) -> Vec<easymail_core::EventEnvelope> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            for evt in core.poll_events(100, 100) {
                let stop = done(&evt);
                seen.push(evt);
                if stop {
                    return seen;
                }
            }
        }
        panic!("timed out");
    }

    /// Sync one folder; store its headers like the persistence thread; return the payloads.
    fn sync_folder(core: &EasyMailCore, db: &Database, folder: &str) -> Vec<serde_json::Value> {
        core.execute(CommandDto::with_params("sync.folder", serde_json::json!({"account_id": ACCT, "folder": folder})))
            .unwrap();
        let events = wait(core, |e| e.event_type == "sync.completed" || e.event_type == "sync.failed");
        assert_eq!(events.last().unwrap().event_type, "sync.completed", "{}", events.last().unwrap().payload);
        let mut headers = Vec::new();
        for e in events.iter().filter(|e| e.event_type == "folder.synced") {
            persist_sync_batch(db, ACCT, &e.payload);
            headers.extend(e.payload["messages"].as_array().cloned().unwrap_or_default());
        }
        headers
    }

    #[test]
    fn pending_flags_reach_the_server_when_online_again() {
        let port = |var: &str, d: u16| std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
        let db = db_with_account(ACCT);
        let db_arc = Arc::new(Mutex::new(Some(db)));
        let mut core = EasyMailCore::new(CoreConfig { database_path: ":memory:".to_string() })
            .with_secret_store(Arc::new(easymail_crypto::InMemorySecretStore::new()));
        core.start().unwrap();
        core.execute(CommandDto::with_params(
            "account.create",
            serde_json::json!({
                "id": ACCT, "email_address": "jan@example.test", "username": "jan@example.test",
                "password": "heslo-jan", "register_only": true,
                "imap_host": "localhost", "imap_port": port("EASYMAIL_IT_IMAPS_PORT", 3993), "imap_tls": "ssl",
                "smtp_host": "localhost", "smtp_port": port("EASYMAIL_IT_SMTPS_PORT", 3465), "smtp_tls": "ssl",
            }),
        ))
        .unwrap();
        wait(&core, |e| e.event_type == "account.registered");
        let inner = Arc::new(RwLock::new(core));

        let folder = format!("IT-Pending-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let remote = inner.read().unwrap().create_remote_folder(ACCT, &folder, None).unwrap();
        let msg = |subject: &str| {
            format!("From: eva@example.test\r\nTo: jan@example.test\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n\r\nText\r\n")
                .into_bytes()
        };
        inner
            .read()
            .unwrap()
            .append_messages(ACCT, &remote, &[msg("Offline"), msg("Telefon"), msg("Smazana")], None)
            .unwrap();
        let headers = {
            let guard = db_arc.lock().unwrap();
            sync_folder(&inner.read().unwrap(), guard.as_ref().unwrap(), &remote)
        };
        let id_of = |subject: &str| {
            let h = headers.iter().find(|h| h["subject"] == subject).expect(subject);
            imap_folders::message_id(ACCT, imap_folders::ROLE_FOLDER, &remote, h["uid"].as_u64().unwrap() as u32)
        };
        let (id, phone, gone) = (id_of("Offline"), id_of("Telefon"), id_of("Smazana"));
        // Imported messages are stored as read on the server.
        let lower = |h: &serde_json::Value| -> Vec<String> {
            h["flags"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_ascii_lowercase()).collect()
        };
        assert!(lower(&headers[0]).contains(&"\\seen".to_string()), "{:?}", lower(&headers[0]));

        // Offline: mark unread and add a star; both wait for the connection
        // and are already in the cache.
        inner.read().unwrap().set_offline(true).unwrap();
        assert_eq!(change_flag(&db_arc, &inner, &id, "seen", false).unwrap(), "pending");
        assert_eq!(change_flag(&db_arc, &inner, &id, "flagged", true).unwrap(), "pending");
        assert_eq!(change_flag(&db_arc, &inner, &phone, "seen", false).unwrap(), "pending");
        assert_eq!(change_flag(&db_arc, &inner, &gone, "flagged", true).unwrap(), "pending");
        // Starred and unstarred again offline: nothing to send for it.
        assert_eq!(change_flag(&db_arc, &inner, &phone, "flagged", true).unwrap(), "pending");
        assert_eq!(change_flag(&db_arc, &inner, &phone, "flagged", false).unwrap(), "pending");
        {
            let guard = db_arc.lock().unwrap();
            let db = guard.as_ref().unwrap();
            assert_eq!(load_pending_flags(db).len(), 4);
            let row = message_row_json(&db.messages().get_by_id(&id).unwrap().unwrap());
            assert_eq!(
                (row["is_read"].clone(), row["is_flagged"].clone()),
                (serde_json::json!(false), serde_json::json!(true))
            );
        }

        // Meanwhile another client (a phone) marked one message unread too and
        // deleted another one.
        inner.read().unwrap().set_offline(false).unwrap();
        inner.read().unwrap().set_remote_flag(&phone, "\\Seen", false).unwrap();
        inner.read().unwrap().apply_remote_message_op(&gone, &easymail_core::RemoteMessageOp::Permanent).unwrap();

        // Online again: each change after a look at the server; the deleted
        // message is reported by subject, nothing is written blindly.
        let report = apply_pending_flags(&db_arc, &inner);
        assert_eq!(
            report,
            serde_json::json!({"applied": 2, "already": 1, "failed": 0, "remaining": 0, "conflicts": [
                {"message_id": gone, "subject": "Smazana", "flag": "flagged", "value": true}]})
        );
        {
            let guard = db_arc.lock().unwrap();
            let db = guard.as_ref().unwrap();
            assert!(load_pending_flags(db).is_empty());
            // A fresh look at the server (stored state cleared) shows both flags.
            db.connection().execute("DELETE FROM messages WHERE id = ?1", [&id]).unwrap();
            let again = sync_folder(&inner.read().unwrap(), db, &remote);
            let again: Vec<_> = again.into_iter().filter(|h| h["subject"] == "Offline").collect();
            assert_eq!(again.len(), 1, "only the cleared message is fetched again");
            let flags = lower(&again[0]);
            assert!(!flags.contains(&"\\seen".to_string()) && flags.contains(&"\\flagged".to_string()), "{flags:?}");
        }
        inner.write().unwrap().shutdown(2000).unwrap();
    }
}
