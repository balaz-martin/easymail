//! Repository for folders table per specification sections 4.1, 4.2 and 6.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderRecord {
    pub id: String,
    pub account_id: String,
    pub parent_id: Option<String>,
    pub remote_name: String,
    pub special_use: Option<String>,
    pub uidvalidity: Option<u32>,
    pub sync_state: String,
    pub created_at: String,
    pub updated_at: String,
}

pub struct FolderRepository<'a> {
    conn: &'a Connection,
}

impl<'a> FolderRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Upsert folder by (account_id, remote_name).
    pub fn upsert(&self, folder: &FolderRecord) -> CoreResult<()> {
        self.conn
            .execute(
                "INSERT INTO folders (
                    id, account_id, parent_id, remote_name, special_use,
                    uidvalidity, sync_state, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(account_id, remote_name) DO UPDATE SET
                    parent_id = excluded.parent_id,
                    special_use = excluded.special_use,
                    uidvalidity = excluded.uidvalidity,
                    sync_state = excluded.sync_state,
                    updated_at = excluded.updated_at;",
                params![
                    folder.id,
                    folder.account_id,
                    folder.parent_id,
                    folder.remote_name,
                    folder.special_use,
                    folder.uidvalidity,
                    folder.sync_state,
                    folder.created_at,
                    folder.updated_at,
                ],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.upsert_failed"))?;
        Ok(())
    }

    /// Retrieve folder by account_id and remote_name.
    pub fn get_by_name(&self, account_id: &str, remote_name: &str) -> CoreResult<Option<FolderRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, parent_id, remote_name, special_use,
                        uidvalidity, sync_state, created_at, updated_at
                 FROM folders WHERE account_id = ?1 AND remote_name = ?2;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.query_failed"))?;

        let mut rows = stmt
            .query(params![account_id, remote_name])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.query_failed"))?;

        if let Some(row) =
            rows.next().map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.read_failed"))?
        {
            Ok(Some(FolderRecord {
                id: row.get(0).unwrap(),
                account_id: row.get(1).unwrap(),
                parent_id: row.get(2).unwrap(),
                remote_name: row.get(3).unwrap(),
                special_use: row.get(4).unwrap(),
                uidvalidity: row.get(5).unwrap(),
                sync_state: row.get(6).unwrap(),
                created_at: row.get(7).unwrap(),
                updated_at: row.get(8).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// List all folders for a given account.
    pub fn list_by_account(&self, account_id: &str) -> CoreResult<Vec<FolderRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, account_id, parent_id, remote_name, special_use,
                        uidvalidity, sync_state, created_at, updated_at
                 FROM folders WHERE account_id = ?1 ORDER BY remote_name ASC;",
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.query_failed"))?;

        let rows = stmt
            .query_map(params![account_id], |row| {
                Ok(FolderRecord {
                    id: row.get(0)?,
                    account_id: row.get(1)?,
                    parent_id: row.get(2)?,
                    remote_name: row.get(3)?,
                    special_use: row.get(4)?,
                    uidvalidity: row.get(5)?,
                    sync_state: row.get(6)?,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.query_failed"))?;

        let mut folders = Vec::new();
        for f in rows {
            folders.push(f.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.read_failed"))?);
        }
        Ok(folders)
    }

    /// Update folder UIDVALIDITY.
    pub fn update_uidvalidity(&self, folder_id: &str, uidvalidity: u32) -> CoreResult<()> {
        self.conn
            .execute(
                "UPDATE folders SET uidvalidity = ?1, updated_at = ?2 WHERE id = ?3;",
                params![uidvalidity, chrono::Utc::now().to_rfc3339(), folder_id],
            )
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "folder.update_failed"))?;
        Ok(())
    }
}
