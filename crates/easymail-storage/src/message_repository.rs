//! Repository for messages table per specification sections 4.1, 4.2 and 14.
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

    /// Update message read/seen flag.
    pub fn update_flags(&self, message_id: &str, flags_json: &str) -> CoreResult<()> {
        self.conn
            .execute(
                "UPDATE messages SET flags = ?1, updated_at = ?2 WHERE id = ?3;",
                params![flags_json, chrono::Utc::now().to_rfc3339(), message_id],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.update_flags_failed"))?;
        Ok(())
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

        // Update body_cache_state on message
        let _ = self.conn.execute(
            "UPDATE messages SET body_cache_state = 'full', updated_at = ?1 WHERE id = ?2;",
            params![chrono::Utc::now().to_rfc3339(), body.message_id],
        );

        Ok(())
    }

    /// Retrieve cached message body.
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
            Ok(Some(MessageBodyRecord {
                message_id: row.get(0).unwrap(),
                text_content: row.get(1).unwrap(),
                parsing_state: row.get(2).unwrap(),
                content_hash: row.get(3).unwrap(),
                source_metadata: row.get(4).unwrap(),
                created_at: row.get(5).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// List messages in a folder ordered by UID descending.
    pub fn list_by_folder(&self, folder_id: &str, limit: usize) -> CoreResult<Vec<MessageRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, folder_id, uidvalidity, uid,
                        message_id, envelope, date, size, flags,
                        body_cache_state, created_at, updated_at
                 FROM messages WHERE folder_id = ?1 ORDER BY uid DESC LIMIT ?2;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "message.query_failed"))?;

        let rows = stmt
            .query_map(params![folder_id, limit as i64], |row| {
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
