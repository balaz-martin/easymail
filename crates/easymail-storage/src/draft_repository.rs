//! Repository for drafts table per specification sections 4.1 and 12.
//!
//! Handles safe per-revision autosave of outgoing email messages.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftRecord {
    pub id: String,
    pub account_id: String,
    pub revision: u32,
    pub content: String,
    pub autosave_at: String,
    pub remote_sync_state: String,
    pub updated_at: String,
}

pub struct DraftRepository<'a> {
    conn: &'a Connection,
}

impl<'a> DraftRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Upsert draft record with revision increment (§12).
    pub fn save(&self, draft: &DraftRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO drafts (
                    id, account_id, revision, content, autosave_at, remote_sync_state, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                ON CONFLICT(id) DO UPDATE SET
                    revision = drafts.revision + 1,
                    content = excluded.content,
                    autosave_at = excluded.autosave_at,
                    remote_sync_state = excluded.remote_sync_state,
                    updated_at = excluded.updated_at;",
                params![
                    draft.id,
                    draft.account_id,
                    draft.revision,
                    draft.content,
                    draft.autosave_at,
                    draft.remote_sync_state,
                    draft.updated_at,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.save_failed"))?;
        Ok(())
    }

    /// Retrieve draft by ID.
    pub fn get_by_id(&self, draft_id: &str) -> CoreResult<Option<DraftRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, revision, content, autosave_at, remote_sync_state, updated_at
                 FROM drafts WHERE id = ?1;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.query_failed"))?;

        let mut rows = stmt
            .query(params![draft_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.query_failed"))?;

        if let Some(row) = rows.next().map_err(|_| {
            CoreError::new_code(ErrorCode::StorageCorrupt, "draft.read_failed")
        })? {
            Ok(Some(DraftRecord {
                id: row.get(0).unwrap(),
                account_id: row.get(1).unwrap(),
                revision: row.get(2).unwrap(),
                content: row.get(3).unwrap(),
                autosave_at: row.get(4).unwrap(),
                remote_sync_state: row.get(5).unwrap(),
                updated_at: row.get(6).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// List all drafts for a given account.
    pub fn list_by_account(&self, account_id: &str) -> CoreResult<Vec<DraftRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, revision, content, autosave_at, remote_sync_state, updated_at
                 FROM drafts WHERE account_id = ?1 ORDER BY updated_at DESC;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.query_failed"))?;

        let rows = stmt
            .query_map(params![account_id], |row| {
                Ok(DraftRecord {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    revision: row.get(2)?,
                    content: row.get(3)?,
                    autosave_at: row.get(4)?,
                    remote_sync_state: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.query_failed"))?;

        let mut list = Vec::new();
        for d in rows {
            list.push(d.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.read_failed"))?);
        }
        Ok(list)
    }

    /// Delete draft after successful sending or discard.
    pub fn delete(&self, draft_id: &str) -> CoreResult<()> {
        self.conn
            .execute("DELETE FROM drafts WHERE id = ?1;", params![draft_id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.delete_failed"))?;
        Ok(())
    }
}
