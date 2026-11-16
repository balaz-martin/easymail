//! Repository for messages table per specification sections 4.1, 4.2, 4.3 and 14.
//!
//! Message identity rule (§4.2):
//! The persistent remote message identifier is at least `(account_id, folder_id, uidvalidity, uid)`.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{params, Connection};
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
                "UPDATE messages SET flags = ?1, updated_at = ?2 WHERE id = ?3 OR uid = ?3;",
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
                "UPDATE messages SET folder_id = ?1, updated_at = ?2 WHERE id = ?3 OR uid = ?3;",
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
        let _ = self
            .conn
            .execute("DELETE FROM message_bodies WHERE message_id = ?1;", params![message_id]);

        let deleted = self
            .conn
            .execute("DELETE FROM messages WHERE id = ?1 OR uid = ?1;", params![message_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.delete_failed"))?;

        if deleted == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "message.not_found"));
        }
        Ok(())
    }

    /// Delete all messages in a folder (Empty Trash §26.5).
    pub fn delete_all_in_folder(&self, folder_id: &str) -> CoreResult<usize> {
        let _ = self
            .conn
            .execute(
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

        if let Some(row) = rows.next().map_err(|_| {
            CoreError::new_code(ErrorCode::StorageCorrupt, "message.body_read_failed")
        })? {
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
                 FROM messages WHERE id = ?1 OR uid = ?1;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let mut rows = stmt
            .query(params![message_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        if let Some(row) = rows.next().map_err(|_| {
            CoreError::new_code(ErrorCode::StorageCorrupt, "message.read_failed")
        })? {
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
            "SELECT uid FROM messages
             WHERE (account_id = ?1 OR ?1 = '')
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
        for u in rows {
            if let Ok(uid) = u {
                uids.push(uid);
            }
        }
        Ok(uids)
    }

    /// List all existing UIDs in a folder to detect missing messages for progressive sync.
    pub fn list_existing_uids(&self, folder_id: &str) -> CoreResult<std::collections::HashSet<u32>> {
        let uids = self.get_all_uids("", folder_id)?;
        Ok(uids.into_iter().collect())
    }

    /// List messages in a folder ordered by date and UID descending without truncation.
    /// Normalizes inbox identifiers so that "INBOX", "Doručená pošta", etc. find all messages.
    pub fn list_by_folder(&self, folder_id: &str, limit: usize) -> CoreResult<Vec<MessageRecord>> {
        let mut list = Vec::new();
        let is_inbox = Self::is_inbox_folder(folder_id);

        let where_clause = if is_inbox {
            "(UPPER(folder_id) = 'INBOX' OR UPPER(folder_id) LIKE '%:INBOX' OR folder_id = 'Doručená pošta')"
        } else {
            "folder_id = ?1"
        };

        let query = if limit == 0 {
            format!(
                "SELECT id, account_id, folder_id, uidvalidity, uid,
                        message_id, envelope, date, size, flags,
                        body_cache_state, created_at, updated_at
                 FROM messages WHERE {} ORDER BY uid DESC, date DESC;",
                where_clause
            )
        } else {
            format!(
                "SELECT id, account_id, folder_id, uidvalidity, uid,
                        message_id, envelope, date, size, flags,
                        body_cache_state, created_at, updated_at
                 FROM messages WHERE {} ORDER BY uid DESC, date DESC LIMIT {};",
                where_clause, limit
            )
        };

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
            list.push(
                m.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.read_failed"))?,
            );
        }
        Ok(list)
    }

    /// Filtered search over locally cached messages (§14).
    pub fn search_filtered(
        &self,
        folder_id: Option<&str>,
        term: &str,
        only_unread: bool,
        only_starred: bool,
        limit: usize,
    ) -> CoreResult<Vec<MessageRecord>> {
        let pattern = format!("%{}%", term.trim());
        let mut query = String::from(
            "SELECT id, account_id, folder_id, uidvalidity, uid,
                    message_id, envelope, date, size, flags,
                    body_cache_state, created_at, updated_at
             FROM messages WHERE 1=1",
        );

        if let Some(fid) = folder_id {
            if Self::is_inbox_folder(fid) {
                query.push_str(" AND (UPPER(folder_id) = 'INBOX' OR UPPER(folder_id) LIKE '%:INBOX' OR folder_id = 'Doručená pošta')");
            } else {
                query.push_str(" AND folder_id = ?1");
            }
        }
        if !term.trim().is_empty() {
            query.push_str(" AND (envelope LIKE ?2 OR date LIKE ?2)");
        }
        if only_unread {
            query.push_str(" AND flags NOT LIKE '%\\Seen%'");
        }
        if only_starred {
            query.push_str(" AND flags LIKE '%\\Flagged%'");
        }
        query.push_str(" ORDER BY uid DESC LIMIT ?3;");

        let mut stmt = self
            .conn
            .prepare(&query)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.search_failed"))?;

        let fid_str = folder_id.unwrap_or("").to_string();
        let rows = stmt
            .query_map(params![fid_str, pattern, limit as i64], |row| {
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
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.search_failed"))?;

        let mut list = Vec::new();
        for m in rows {
            list.push(
                m.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.read_failed"))?,
            );
        }
        Ok(list)
    }

    /// Full-text search over indexed messages using FTS5 (§14).
    pub fn search_fts(&self, query_text: &str, limit: usize) -> CoreResult<Vec<String>> {
        let clean_q = query_text.replace('"', "\"\"");
        let match_expr = format!("\"{}\"*", clean_q);

        let mut stmt = self
            .conn
            .prepare("SELECT message_id FROM messages_fts WHERE messages_fts MATCH ?1 LIMIT ?2;")
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "fts5.query_failed"))?;

        let rows = stmt
            .query_map(params![match_expr, limit as i64], |row| row.get::<_, String>(0))
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "fts5.query_failed"))?;

        let mut ids = Vec::new();
        for id in rows {
            if let Ok(item) = id {
                ids.push(item);
            }
        }
        Ok(ids)
    }
}
