//! Repository for outbox queue per specification sections 4.1 and 7.1.
//!
//! Stores exact serialized RFC 5322 bytes and protects against duplicate sending.
//! `envelope` (migration 0005) holds the SMTP envelope and queue metadata as
//! JSON — sender, all recipients including Bcc (which are not in the message
//! bytes), subject for the queue view, undo-send delay and source draft.

use easymail_core::{CoreError, CoreResult, ErrorCode, OutboxState};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutboxRecord {
    pub id: String,
    pub account_id: String,
    pub serialized_message: Vec<u8>,
    pub state: String,
    pub attempt_count: u32,
    pub next_retry_at: Option<String>,
    pub idempotency_key: String,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// JSON object; `{}` for rows written before migration 0005.
    pub envelope: String,
}

pub struct OutboxRepository<'a> {
    conn: &'a Connection,
}

const SELECT_COLUMNS: &str = "SELECT id, account_id, serialized_message, state, attempt_count,
        next_retry_at, idempotency_key, last_error, created_at, updated_at, envelope
     FROM outbox";

fn read_row(row: &Row<'_>) -> rusqlite::Result<OutboxRecord> {
    Ok(OutboxRecord {
        id: row.get(0)?,
        account_id: row.get(1)?,
        serialized_message: row.get(2)?,
        state: row.get(3)?,
        attempt_count: row.get(4)?,
        next_retry_at: row.get(5)?,
        idempotency_key: row.get(6)?,
        last_error: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
        envelope: row.get(10)?,
    })
}

impl<'a> OutboxRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert a newly queued outbox item (§7.1). Fails if the id or the
    /// idempotency key already exists, so a message can never be queued twice.
    pub fn enqueue(&self, record: &OutboxRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO outbox (
                    id, account_id, serialized_message, state, attempt_count,
                    next_retry_at, idempotency_key, last_error, created_at, updated_at, envelope
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
                params![
                    record.id,
                    record.account_id,
                    record.serialized_message,
                    record.state,
                    record.attempt_count,
                    record.next_retry_at,
                    record.idempotency_key,
                    record.last_error,
                    record.created_at,
                    record.updated_at,
                    record.envelope,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.enqueue_failed"))?;
        Ok(())
    }

    /// Insert or update an item's queue state. The message bytes, account and
    /// idempotency key of an existing row are never changed: retries must send
    /// exactly what was queued (§7.1).
    pub fn save(&self, record: &OutboxRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO outbox (
                    id, account_id, serialized_message, state, attempt_count,
                    next_retry_at, idempotency_key, last_error, created_at, updated_at, envelope
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                ON CONFLICT(id) DO UPDATE SET
                    state = excluded.state,
                    attempt_count = excluded.attempt_count,
                    next_retry_at = excluded.next_retry_at,
                    last_error = excluded.last_error,
                    updated_at = excluded.updated_at,
                    envelope = excluded.envelope;",
                params![
                    record.id,
                    record.account_id,
                    record.serialized_message,
                    record.state,
                    record.attempt_count,
                    record.next_retry_at,
                    record.idempotency_key,
                    record.last_error,
                    record.created_at,
                    record.updated_at,
                    record.envelope,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.save_failed"))?;
        Ok(())
    }

    /// Update status of an outbox item.
    pub fn update_state(
        &self,
        id: &str,
        state: OutboxState,
        last_error: Option<&str>,
        attempt_count: u32,
        next_retry_at: Option<&str>,
    ) -> CoreResult<()> {
        let now = chrono::Utc::now().to_rfc3339();
        self.conn
            .execute(
                "UPDATE outbox SET
                    state = ?1,
                    last_error = ?2,
                    attempt_count = ?3,
                    next_retry_at = ?4,
                    updated_at = ?5
                 WHERE id = ?6;",
                params![state.as_str(), last_error, attempt_count, next_retry_at, now, id],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.update_failed"))?;
        Ok(())
    }

    /// Retrieve an outbox record by ID.
    pub fn get_by_id(&self, id: &str) -> CoreResult<Option<OutboxRecord>> {
        let list = self.query(&format!("{SELECT_COLUMNS} WHERE id = ?1;"), &[&id])?;
        Ok(list.into_iter().next())
    }

    /// List all messages ready for sending.
    pub fn list_pending(&self) -> CoreResult<Vec<OutboxRecord>> {
        self.query(
            &format!("{SELECT_COLUMNS} WHERE state IN ('QUEUED', 'FAILED_RETRYABLE') ORDER BY created_at ASC;"),
            &[],
        )
    }

    /// Every stored item, oldest first (startup recovery and the queue view).
    pub fn list_all(&self) -> CoreResult<Vec<OutboxRecord>> {
        self.query(&format!("{SELECT_COLUMNS} ORDER BY created_at ASC;"), &[])
    }

    /// Remove an item the user discarded.
    pub fn delete(&self, id: &str) -> CoreResult<()> {
        self.conn
            .execute("DELETE FROM outbox WHERE id = ?1;", params![id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.delete_failed"))?;
        Ok(())
    }

    fn query(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> CoreResult<Vec<OutboxRecord>> {
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;
        let rows = stmt
            .query_map(args, read_row)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.read_failed"))
    }
}
