//! Repository for outbox queue per specification sections 4.1 and 7.1.
//!
//! Stores exact serialized RFC 5322 bytes and protects against duplicate sending.

use easymail_core::{CoreError, CoreResult, ErrorCode, OutboxState};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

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
}

pub struct OutboxRepository<'a> {
    conn: &'a Connection,
}

impl<'a> OutboxRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert a newly queued outbox item (§7.1).
    pub fn enqueue(&self, record: &OutboxRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO outbox (
                    id, account_id, serialized_message, state, attempt_count,
                    next_retry_at, idempotency_key, last_error, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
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
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.enqueue_failed"))?;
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
                params![
                    state.as_str(),
                    last_error,
                    attempt_count,
                    next_retry_at,
                    now,
                    id,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.update_failed"))?;
        Ok(())
    }

    /// Retrieve an outbox record by ID.
    pub fn get_by_id(&self, id: &str) -> CoreResult<Option<OutboxRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, serialized_message, state, attempt_count,
                        next_retry_at, idempotency_key, last_error, created_at, updated_at
                 FROM outbox WHERE id = ?1;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;

        let mut rows = stmt
            .query(params![id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;

        if let Some(row) = rows.next().map_err(|_| {
            CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.read_failed")
        })? {
            Ok(Some(OutboxRecord {
                id: row.get(0).unwrap(),
                account_id: row.get(1).unwrap(),
                serialized_message: row.get(2).unwrap(),
                state: row.get(3).unwrap(),
                attempt_count: row.get(4).unwrap(),
                next_retry_at: row.get(5).unwrap(),
                idempotency_key: row.get(6).unwrap(),
                last_error: row.get(7).unwrap(),
                created_at: row.get(8).unwrap(),
                updated_at: row.get(9).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// List all messages ready for sending.
    pub fn list_pending(&self) -> CoreResult<Vec<OutboxRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, serialized_message, state, attempt_count,
                        next_retry_at, idempotency_key, last_error, created_at, updated_at
                 FROM outbox WHERE state IN ('QUEUED', 'FAILED_RETRYABLE') ORDER BY created_at ASC;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;

        let rows = stmt
            .query_map([], |row| {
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
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.query_failed"))?;

        let mut list = Vec::new();
        for item in rows {
            list.push(
                item.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "outbox.read_failed"))?,
            );
        }
        Ok(list)
    }
}
