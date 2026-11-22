//! Repository for drafts table per specification sections 4.1 and 12.
//!
//! Handles safe per-revision autosave of outgoing email messages including
//! recipients, subject, body, attachment metadata, and threading headers.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DraftRecord {
    pub id: String,
    pub account_id: String,
    pub revision: u32,
    pub to_addresses: String,  // JSON array string
    pub cc_addresses: String,  // JSON array string
    pub bcc_addresses: String, // JSON array string
    pub subject: String,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub in_reply_to: Option<String>,
    pub references_header: Option<String>,
    pub attachments_json: String, // JSON array string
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
                    serde_json::to_string(draft).unwrap_or_default(),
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

        if let Some(row) =
            rows.next().map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.read_failed"))?
        {
            let db_revision: u32 = row.get(2).unwrap();
            let content_str: String = row.get(3).unwrap_or_default();
            if let Ok(mut rec) = serde_json::from_str::<DraftRecord>(&content_str) {
                rec.revision = db_revision;
                Ok(Some(rec))
            } else {
                Ok(Some(DraftRecord {
                    id: row.get(0).unwrap(),
                    account_id: row.get(1).unwrap(),
                    revision: db_revision,
                    to_addresses: "[]".to_string(),
                    cc_addresses: "[]".to_string(),
                    bcc_addresses: "[]".to_string(),
                    subject: String::new(),
                    body_plain: content_str,
                    body_html: None,
                    in_reply_to: None,
                    references_header: None,
                    attachments_json: "[]".to_string(),
                    autosave_at: row.get(4).unwrap(),
                    remote_sync_state: row.get(5).unwrap(),
                    updated_at: row.get(6).unwrap(),
                }))
            }
        } else {
            Ok(None)
        }
    }

    /// List all drafts for a given account, newest first.
    pub fn list_by_account(&self, account_id: &str) -> CoreResult<Vec<DraftRecord>> {
        self.list_where("WHERE account_id = ?1", &[&account_id])
    }

    /// List the drafts of every account, newest first (drafts folder view, §12).
    pub fn list_all(&self) -> CoreResult<Vec<DraftRecord>> {
        self.list_where("", &[])
    }

    fn list_where(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> CoreResult<Vec<DraftRecord>> {
        let sql = format!(
            "SELECT id, account_id, revision, content, autosave_at, remote_sync_state, updated_at
             FROM drafts {filter} ORDER BY updated_at DESC;"
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "draft.query_failed"))?;

        let rows = stmt
            .query_map(args, |row| {
                let id: String = row.get(0)?;
                let account_id: String = row.get(1)?;
                let revision: u32 = row.get(2)?;
                let content_str: String = row.get(3)?;
                let autosave_at: String = row.get(4)?;
                let remote_sync_state: String = row.get(5)?;
                let updated_at: String = row.get(6)?;

                if let Ok(mut rec) = serde_json::from_str::<DraftRecord>(&content_str) {
                    rec.revision = revision;
                    Ok(rec)
                } else {
                    Ok(DraftRecord {
                        id,
                        account_id,
                        revision,
                        to_addresses: "[]".to_string(),
                        cc_addresses: "[]".to_string(),
                        bcc_addresses: "[]".to_string(),
                        subject: String::new(),
                        body_plain: content_str,
                        body_html: None,
                        in_reply_to: None,
                        references_header: None,
                        attachments_json: "[]".to_string(),
                        autosave_at,
                        remote_sync_state,
                        updated_at,
                    })
                }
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
