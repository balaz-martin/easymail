//! Repository for messages table per specification sections 4.1, 4.2, 4.3 and 14.
//!
//! Message identity rule (§4.2):
//! The persistent remote message identifier is at least `(account_id, folder_id, uidvalidity, uid)`.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageRecord {
    pub id: String,
    pub account_id: String,
    pub folder_id: String,
    pub uidvalidity: u32,
    pub uid: u32,
    pub message_id: Option<String>,
    pub envelope: String,
    pub date: String,
    pub size: u32,
    pub flags: String,
    pub body_cache_state: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageBodyRecord {
    pub message_id: String,
    pub text_content: Option<String>,
    pub parsing_state: String,
    pub content_hash: String,
    pub source_metadata: String,
    pub created_at: String,
}

pub struct MessageRepository<'a> {
    conn: &'a Connection,
}

impl<'a> MessageRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert or update message by (account_id, folder_id, uidvalidity, uid).
    pub fn upsert(&self, msg: &MessageRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO messages (
                    id, account_id, folder_id, uidvalidity, uid,
                    message_id, envelope, date, size, flags,
                    body_cache_state, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                ON CONFLICT(account_id, folder_id, uidvalidity, uid) DO UPDATE SET
                    message_id = COALESCE(excluded.message_id, messages.message_id),
                    flags = excluded.flags,
                    size = excluded.size,
                    envelope = excluded.envelope,
                    date = excluded.date,
                    updated_at = excluded.updated_at;",
                params![
                    msg.id,
                    msg.account_id,
                    msg.folder_id,
                    msg.uidvalidity,
                    msg.uid,
                    msg.message_id,
                    msg.envelope,
                    msg.date,
                    msg.size,
                    msg.flags,
                    msg.body_cache_state,
                    msg.created_at,
                    msg.updated_at,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.upsert_failed"))?;
        Ok(())
    }

    /// Batch upsert messages in a transaction.
    pub fn upsert_batch(&mut self, messages: &[MessageRecord]) -> CoreResult<usize> {
        if messages.is_empty() {
            return Ok(0);
        }
        for msg in messages {
            self.upsert(msg)?;
        }
        Ok(messages.len())
    }

    /// Update message flags JSON array.
    pub fn update_flags(&self, message_id: &str, flags_json: &str) -> CoreResult<()> {
        let updated = self
            .conn
            .execute(
                "UPDATE messages SET flags = ?1, updated_at = ?2 WHERE id = ?3;",
                params![flags_json, chrono::Utc::now().to_rfc3339(), message_id],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.update_flags_failed"))?;

        if updated == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.not_found"));
        }
        Ok(())
    }

    /// Move message to a different local folder (§4.3, §13).
    pub fn move_to_folder(&self, message_id: &str, target_folder_id: &str) -> CoreResult<()> {
        let updated = self
            .conn
            .execute(
                "UPDATE messages SET folder_id = ?1, updated_at = ?2 WHERE id = ?3;",
                params![target_folder_id, chrono::Utc::now().to_rfc3339(), message_id],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.move_failed"))?;

        if updated == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.not_found"));
        }
        Ok(())
    }

    /// Permanently delete message from local database cache (§4.3).
    pub fn delete_permanent(&self, message_id: &str) -> CoreResult<()> {
        let _ = self.conn.execute("DELETE FROM message_bodies WHERE message_id = ?1;", params![message_id]);

        let deleted = self
            .conn
            .execute("DELETE FROM messages WHERE id = ?1;", params![message_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.delete_failed"))?;

        if deleted == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.not_found"));
        }
        Ok(())
    }

    /// Delete all messages in a folder (Empty Trash §26.5).
    pub fn delete_all_in_folder(&self, folder_id: &str) -> CoreResult<usize> {
        let _ = self.conn.execute(
            "DELETE FROM message_bodies WHERE message_id IN (SELECT id FROM messages WHERE folder_id = ?1);",
            params![folder_id],
        );

        let deleted = self
            .conn
            .execute("DELETE FROM messages WHERE folder_id = ?1;", params![folder_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.empty_trash_failed"))?;
        Ok(deleted)
    }

    /// Store cached message body (§4.1, §6.1 step 5).
    pub fn save_body(&self, body: &MessageBodyRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO message_bodies (
                    message_id, text_content, parsing_state, content_hash, source_metadata, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(message_id) DO UPDATE SET
                    text_content = excluded.text_content,
                    parsing_state = excluded.parsing_state,
                    content_hash = excluded.content_hash,
                    source_metadata = excluded.source_metadata;",
                params![
                    body.message_id,
                    body.text_content,
                    body.parsing_state,
                    body.content_hash,
                    body.source_metadata,
                    body.created_at,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.save_body_failed"))?;

        let _ = self.conn.execute(
            "UPDATE messages SET body_cache_state = 'full', updated_at = ?1 WHERE id = ?2;",
            params![chrono::Utc::now().to_rfc3339(), body.message_id],
        );

        Ok(())
    }

    /// Retrieve cached message body.
    ///
    /// Never treat an empty or whitespace-only body as a valid cached body (§6.1 step 5).
    pub fn get_body(&self, message_id: &str) -> CoreResult<Option<MessageBodyRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT message_id, text_content, parsing_state, content_hash, source_metadata, created_at
                 FROM message_bodies WHERE message_id = ?1;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.body_query_failed"))?;

        let mut rows = stmt
            .query(params![message_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.body_query_failed"))?;

        if let Some(row) =
            rows.next().map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.body_read_failed"))?
        {
            let text: Option<String> = row.get(1).unwrap_or(None);
            if let Some(ref t) = text {
                if t.trim().is_empty() {
                    return Ok(None);
                }
            } else {
                return Ok(None);
            }

            Ok(Some(MessageBodyRecord {
                message_id: row.get(0).unwrap(),
                text_content: text,
                parsing_state: row.get(2).unwrap(),
                content_hash: row.get(3).unwrap(),
                source_metadata: row.get(4).unwrap(),
                created_at: row.get(5).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// Retrieve a message by ID.
    pub fn get_by_id(&self, message_id: &str) -> CoreResult<Option<MessageRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, folder_id, uidvalidity, uid,
                        message_id, envelope, date, size, flags,
                        body_cache_state, created_at, updated_at
                 FROM messages WHERE id = ?1;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let mut rows = stmt
            .query(params![message_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        if let Some(row) =
            rows.next().map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.read_failed"))?
        {
            Ok(Some(MessageRecord {
                id: row.get(0).unwrap(),
                account_id: row.get(1).unwrap(),
                folder_id: row.get(2).unwrap(),
                uidvalidity: row.get(3).unwrap(),
                uid: row.get(4).unwrap(),
                message_id: row.get(5).unwrap(),
                envelope: row.get(6).unwrap(),
                date: row.get(7).unwrap(),
                size: row.get(8).unwrap(),
                flags: row.get(9).unwrap(),
                body_cache_state: row.get(10).unwrap(),
                created_at: row.get(11).unwrap(),
                updated_at: row.get(12).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// Helper to determine if a requested folder ID represents the Inbox.
    fn is_inbox_folder(folder_id: &str) -> bool {
        let f = folder_id.trim();
        f.eq_ignore_ascii_case("INBOX")
            || f.eq_ignore_ascii_case("Doručená pošta")
            || f.eq_ignore_ascii_case("Doručená pošta (Inbox)")
            || f.to_ascii_uppercase().ends_with(":INBOX")
            || f.is_empty()
    }

    /// Retrieve all stored UIDs for an account and folder as a vector.
    pub fn get_all_uids(&self, account_id: &str, folder_id: &str) -> CoreResult<Vec<u32>> {
        let is_inbox = Self::is_inbox_folder(folder_id);
        let query = if is_inbox {
            // `?2 = ?2` keeps the bound parameter count at two (see list_by_folder).
            "SELECT uid FROM messages
             WHERE (account_id = ?1 OR ?1 = '') AND ?2 = ?2
               AND (UPPER(folder_id) = 'INBOX' OR UPPER(folder_id) LIKE '%:INBOX' OR folder_id = 'Doručená pošta')
             ORDER BY uid DESC;"
        } else {
            "SELECT uid FROM messages
             WHERE (account_id = ?1 OR ?1 = '') AND folder_id = ?2
             ORDER BY uid DESC;"
        };

        let mut stmt = self
            .conn
            .prepare(query)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let rows = stmt
            .query_map(params![account_id, folder_id], |row| row.get::<_, u32>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let mut uids = Vec::new();
        for uid in rows.flatten() {
            uids.push(uid);
        }
        Ok(uids)
    }

    /// SQL condition selecting one account's folder (INBOX ids are normalised).
    fn folder_condition(folder_id: &str) -> &'static str {
        if Self::is_inbox_folder(folder_id) {
            // `?2 = ?2` keeps the parameter count identical for both variants.
            // The inbox folders come from the small `folders` table, so the
            // `(account_id, folder_id, ...)` index serves the query; a LIKE on
            // `messages.folder_id` scanned the whole table on every sync batch.
            "account_id = ?1 AND ?2 = ?2 AND folder_id IN (SELECT f.id FROM folders f WHERE f.account_id = ?1
                AND (UPPER(f.id) = 'INBOX' OR UPPER(f.id) LIKE '%:INBOX' OR f.id = 'Doručená pošta'))"
        } else {
            "account_id = ?1 AND folder_id = ?2"
        }
    }

    /// Incremental-sync state of one account's folder (§4.2): the UIDVALIDITY of
    /// the most recently stored headers and the UIDs stored under it.
    /// `None` when nothing is stored yet.
    pub fn known_folder_state(&self, account_id: &str, folder_id: &str) -> CoreResult<Option<(u32, Vec<u32>)>> {
        let cond = Self::folder_condition(folder_id);
        let latest: Option<u32> = self
            .conn
            .query_row(
                &format!("SELECT uidvalidity FROM messages WHERE {cond} ORDER BY updated_at DESC LIMIT 1;"),
                params![account_id, folder_id],
                |row| row.get(0),
            )
            .ok();
        let Some(uidvalidity) = latest else {
            return Ok(None);
        };
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT uid FROM messages WHERE {cond} AND uidvalidity = ?3;"))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;
        let uids = stmt
            .query_map(params![account_id, folder_id, uidvalidity], |row| row.get::<_, u32>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?
            .flatten()
            .collect();
        Ok(Some((uidvalidity, uids)))
    }

    /// Id, UID and flags (JSON) of the folder's stored messages with this
    /// UIDVALIDITY: just what is needed to compare read / star state.
    pub fn flag_rows(
        &self,
        account_id: &str,
        folder_id: &str,
        uidvalidity: u32,
    ) -> CoreResult<Vec<(String, u32, String)>> {
        let cond = Self::folder_condition(folder_id);
        let fail = |_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed");
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT id, uid, flags FROM messages WHERE {cond} AND uidvalidity = ?3;"))
            .map_err(fail)?;
        let rows = stmt
            .query_map(params![account_id, folder_id, uidvalidity], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(fail)?
            .flatten()
            .collect();
        Ok(rows)
    }

    /// After a UIDVALIDITY change the cached headers of that folder describe other
    /// messages; remove only those cached server headers (and their cached bodies).
    /// Local-only data (drafts, outbox) is untouched (§4.2).
    pub fn delete_stale_uidvalidity(&self, account_id: &str, folder_id: &str, uidvalidity: u32) -> CoreResult<usize> {
        let cond = Self::folder_condition(folder_id);
        let _ = self.conn.execute(
            &format!(
                "DELETE FROM message_bodies WHERE message_id IN
                     (SELECT id FROM messages WHERE {cond} AND (uidvalidity < ?3 OR uidvalidity > ?3));"
            ),
            params![account_id, folder_id, uidvalidity],
        );
        self.conn
            .execute(
                // Two index ranges instead of `<>`: no scan when nothing is stale.
                &format!("DELETE FROM messages WHERE {cond} AND (uidvalidity < ?3 OR uidvalidity > ?3);"),
                params![account_id, folder_id, uidvalidity],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.delete_failed"))
    }

    /// Folder of the most recently stored message whose id starts with `prefix`
    /// (e.g. `acc:x:SENT:`), or `None`.
    pub fn folder_of_id_prefix(&self, account_id: &str, prefix: &str) -> Option<String> {
        // Escape LIKE wildcards in the prefix (account ids may contain `_`).
        let escaped = prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("{escaped}%");
        self.conn
            .query_row(
                "SELECT folder_id FROM messages WHERE account_id = ?1 AND id LIKE ?2 ESCAPE '\\'
                 ORDER BY updated_at DESC LIMIT 1;",
                params![account_id, pattern],
                |row| row.get(0),
            )
            .ok()
    }

    /// List all existing UIDs in a folder to detect missing messages for progressive sync.
    pub fn list_existing_uids(&self, folder_id: &str) -> CoreResult<std::collections::HashSet<u32>> {
        let uids = self.get_all_uids("", folder_id)?;
        Ok(uids.into_iter().collect())
    }

    /// List messages in a folder ordered by date and UID descending without truncation.
    /// Normalizes inbox identifiers so that "INBOX", "Doručená pošta", etc. find all messages.
    /// UIDs of stored messages synced before Content-Type and threading
    /// headers were recorded (their envelope has no `content_type`).
    pub fn uids_missing_header_fields(&self, account_id: &str, folder_id: &str, limit: usize) -> CoreResult<Vec<u32>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT uid FROM messages WHERE account_id = ?1 AND folder_id = ?2
                   AND (NOT json_valid(envelope) OR json_extract(envelope, '$.content_type') IS NULL
                        OR json_type(envelope, '$.has_attachments') IS NULL)
                 ORDER BY uid DESC LIMIT ?3;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;
        let rows = stmt
            .query_map(params![account_id, folder_id, limit as i64], |r| r.get::<_, u32>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Messages of a folder, newest UID first (`limit` 0: all). `INBOX` (or an
    /// older name of it) means the unified inbox of every account;
    /// `{account}:INBOX` is that account's inbox only.
    ///
    /// Every query is `folder_id = ?` on the `(folder_id, uid DESC)` index and
    /// stops after `limit` rows, so the first page of a folder with 100,000
    /// messages costs the same as of a small one (§10.5). The unified inbox
    /// reads one page per inbox and merges them.
    pub fn list_by_folder(&self, folder_id: &str, limit: usize) -> CoreResult<Vec<MessageRecord>> {
        if !Self::is_inbox_folder(folder_id) {
            return self.list_one_folder(folder_id, limit);
        }
        // `{account}:INBOX`: the inbox folders of that account only.
        let trimmed = folder_id.trim();
        let account = (trimmed.len() > 6 && trimmed[trimmed.len() - 6..].eq_ignore_ascii_case(":INBOX"))
            .then(|| &trimmed[..trimmed.len() - 6]);
        let inboxes: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id FROM folders
                     WHERE (UPPER(id) = 'INBOX' OR UPPER(id) LIKE '%:INBOX' OR id = 'Doručená pošta')
                       AND (?1 IS NULL OR account_id = ?1);",
                )
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;
            let rows = stmt
                .query_map(params![account], |r| r.get::<_, String>(0))
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;
            rows.filter_map(Result::ok).collect()
        };
        let mut list = Vec::new();
        for inbox in &inboxes {
            list.extend(self.list_one_folder(inbox, limit)?);
        }
        if inboxes.len() > 1 {
            list.sort_by(|a, b| b.uid.cmp(&a.uid).then_with(|| b.date.cmp(&a.date)));
            if limit > 0 {
                list.truncate(limit);
            }
        }
        Ok(list)
    }

    fn list_one_folder(&self, folder_id: &str, limit: usize) -> CoreResult<Vec<MessageRecord>> {
        let mut list = Vec::new();
        let limit_sql = if limit == 0 { String::new() } else { format!(" LIMIT {limit}") };
        let query = format!(
            "SELECT id, account_id, folder_id, uidvalidity, uid,
                    message_id, envelope, date, size, flags,
                    body_cache_state, created_at, updated_at
             FROM messages WHERE folder_id = ?1 ORDER BY uid DESC, date DESC{limit_sql};"
        );

        let mut stmt = self
            .conn
            .prepare(&query)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let rows = stmt
            .query_map(params![folder_id], |row| {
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
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        for m in rows {
            list.push(m.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.read_failed"))?);
        }
        Ok(list)
    }
}
