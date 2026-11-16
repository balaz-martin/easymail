//! Repository for accounts table per specification sections 4.1, 5 and 27.5.

use easymail_core::{CoreError, CoreResult, ErrorCode};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

/// Account entity per specification section 4.1.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: String,
    pub provider: String,
    pub display_name: String,
    pub email_address: String,
    pub status: String,
    pub auth_method: String,
    pub imap_config: String,
    pub smtp_config: String,
    pub sync_preferences: String,
    #[serde(default)]
    pub password: String,
    pub created_at: String,
    pub updated_at: String,
}

pub struct AccountRepository<'a> {
    conn: &'a Connection,
}

impl<'a> AccountRepository<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Insert or update an account record into the database.
    pub fn create(&self, account: &AccountRecord) -> CoreResult<()> {
        let has_pwd_col = self.has_password_column();
        if has_pwd_col {
            self.conn
                .execute(
                    "INSERT INTO accounts (
                        id, provider, display_name, email_address, status,
                        auth_method, imap_config, smtp_config, sync_preferences,
                        password, created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                    ON CONFLICT(id) DO UPDATE SET
                        provider = excluded.provider,
                        display_name = excluded.display_name,
                        email_address = excluded.email_address,
                        status = excluded.status,
                        auth_method = excluded.auth_method,
                        imap_config = excluded.imap_config,
                        smtp_config = excluded.smtp_config,
                        sync_preferences = excluded.sync_preferences,
                        password = CASE WHEN excluded.password != '' THEN excluded.password ELSE accounts.password END,
                        updated_at = excluded.updated_at;",
                    params![
                        account.id,
                        account.provider,
                        account.display_name,
                        account.email_address,
                        account.status,
                        account.auth_method,
                        account.imap_config,
                        account.smtp_config,
                        account.sync_preferences,
                        account.password,
                        account.created_at,
                        account.updated_at,
                    ],
                )
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.insert_failed"))?;
        } else {
            self.conn
                .execute(
                    "INSERT INTO accounts (
                        id, provider, display_name, email_address, status,
                        auth_method, imap_config, smtp_config, sync_preferences,
                        created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                    ON CONFLICT(id) DO UPDATE SET
                        provider = excluded.provider,
                        display_name = excluded.display_name,
                        email_address = excluded.email_address,
                        status = excluded.status,
                        auth_method = excluded.auth_method,
                        imap_config = excluded.imap_config,
                        smtp_config = excluded.smtp_config,
                        sync_preferences = excluded.sync_preferences,
                        updated_at = excluded.updated_at;",
                    params![
                        account.id,
                        account.provider,
                        account.display_name,
                        account.email_address,
                        account.status,
                        account.auth_method,
                        account.imap_config,
                        account.smtp_config,
                        account.sync_preferences,
                        account.created_at,
                        account.updated_at,
                    ],
                )
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.insert_failed"))?;
        }
        Ok(())
    }

    /// Update an existing account record.
    pub fn update(&self, account: &AccountRecord) -> CoreResult<()> {
        let has_pwd_col = self.has_password_column();
        let updated = if has_pwd_col {
            self.conn
                .execute(
                    "UPDATE accounts SET
                        provider = ?2,
                        display_name = ?3,
                        email_address = ?4,
                        status = ?5,
                        auth_method = ?6,
                        imap_config = ?7,
                        smtp_config = ?8,
                        sync_preferences = ?9,
                        password = CASE WHEN ?10 != '' THEN ?10 ELSE password END,
                        updated_at = ?11
                     WHERE id = ?1;",
                    params![
                        account.id,
                        account.provider,
                        account.display_name,
                        account.email_address,
                        account.status,
                        account.auth_method,
                        account.imap_config,
                        account.smtp_config,
                        account.sync_preferences,
                        account.password,
                        account.updated_at,
                    ],
                )
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.update_failed"))?
        } else {
            self.conn
                .execute(
                    "UPDATE accounts SET
                        provider = ?2,
                        display_name = ?3,
                        email_address = ?4,
                        status = ?5,
                        auth_method = ?6,
                        imap_config = ?7,
                        smtp_config = ?8,
                        sync_preferences = ?9,
                        updated_at = ?10
                     WHERE id = ?1;",
                    params![
                        account.id,
                        account.provider,
                        account.display_name,
                        account.email_address,
                        account.status,
                        account.auth_method,
                        account.imap_config,
                        account.smtp_config,
                        account.sync_preferences,
                        account.updated_at,
                    ],
                )
                .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.update_failed"))?
        };

        if updated == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }
        Ok(())
    }

    fn has_password_column(&self) -> bool {
        let mut stmt = match self.conn.prepare("PRAGMA table_info(accounts);") {
            Ok(s) => s,
            Err(_) => return false,
        };
        let rows = stmt.query_map([], |row| row.get::<_, String>(1));
        if let Ok(iter) = rows {
            for col in iter.flatten() {
                if col.eq_ignore_ascii_case("password") {
                    return true;
                }
            }
        }
        false
    }

    /// Retrieve an account by its unique ID.
    pub fn get_by_id(&self, id: &str) -> CoreResult<Option<AccountRecord>> {
        let has_pwd = self.has_password_column();
        let query = if has_pwd {
            "SELECT id, provider, display_name, email_address, status,
                    auth_method, imap_config, smtp_config, sync_preferences,
                    password, created_at, updated_at
             FROM accounts WHERE id = ?1;"
        } else {
            "SELECT id, provider, display_name, email_address, status,
                    auth_method, imap_config, smtp_config, sync_preferences,
                    '', created_at, updated_at
             FROM accounts WHERE id = ?1;"
        };

        let mut stmt = self
            .conn
            .prepare(query)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.query_failed"))?;

        let mut rows = stmt
            .query(params![id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.query_failed"))?;

        if let Some(row) = rows.next().map_err(|_| {
            CoreError::new_code(ErrorCode::StorageCorrupt, "account.read_failed")
        })? {
            Ok(Some(AccountRecord {
                id: row.get(0).unwrap(),
                provider: row.get(1).unwrap(),
                display_name: row.get(2).unwrap(),
                email_address: row.get(3).unwrap(),
                status: row.get(4).unwrap(),
                auth_method: row.get(5).unwrap(),
                imap_config: row.get(6).unwrap(),
                smtp_config: row.get(7).unwrap(),
                sync_preferences: row.get(8).unwrap(),
                password: row.get(9).unwrap_or_default(),
                created_at: row.get(10).unwrap(),
                updated_at: row.get(11).unwrap(),
            }))
        } else {
            Ok(None)
        }
    }

    /// List all registered accounts.
    pub fn list(&self) -> CoreResult<Vec<AccountRecord>> {
        let has_pwd = self.has_password_column();
        let query = if has_pwd {
            "SELECT id, provider, display_name, email_address, status,
                    auth_method, imap_config, smtp_config, sync_preferences,
                    password, created_at, updated_at
             FROM accounts ORDER BY created_at ASC;"
        } else {
            "SELECT id, provider, display_name, email_address, status,
                    auth_method, imap_config, smtp_config, sync_preferences,
                    '', created_at, updated_at
             FROM accounts ORDER BY created_at ASC;"
        };

        let mut stmt = self
            .conn
            .prepare(query)
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.query_failed"))?;

        let rows = stmt
            .query_map([], |row| {
                Ok(AccountRecord {
                    id: row.get(0)?,
                    provider: row.get(1)?,
                    display_name: row.get(2)?,
                    email_address: row.get(3)?,
                    status: row.get(4)?,
                    auth_method: row.get(5)?,
                    imap_config: row.get(6)?,
                    smtp_config: row.get(7)?,
                    sync_preferences: row.get(8)?,
                    password: row.get(9).unwrap_or_default(),
                    created_at: row.get(10)?,
                    updated_at: row.get(11)?,
                })
            })
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.query_failed"))?;

        let mut accounts = Vec::new();
        for acct in rows {
            accounts.push(
                acct.map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.read_failed"))?,
            );
        }
        Ok(accounts)
    }

    /// Delete an account by ID. Cascades to folders and messages in database schema.
    pub fn delete(&self, id: &str) -> CoreResult<()> {
        let deleted = self
            .conn
            .execute("DELETE FROM accounts WHERE id = ?1;", params![id])
            .map_err(|_| CoreError::new_code(ErrorCode::StorageCorrupt, "account.delete_failed"))?;

        if deleted == 0 {
            return Err(CoreError::new_code(ErrorCode::MessageNotFound, "account.not_found"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::MIGRATIONS;
    use crate::Database;
    use easymail_crypto::generate_database_key;

    #[test]
    fn account_crud_operations_work_in_encrypted_database() {
        let key = generate_database_key();
        let mut db = Database::open_in_memory(&key).unwrap();
        db.apply_migrations(MIGRATIONS).unwrap();

        let repo = db.accounts();
        assert!(repo.list().unwrap().is_empty());

        let now = chrono::Utc::now().to_rfc3339();
        let acct = AccountRecord {
            id: "acct-uuid-1".to_string(),
            provider: "seznam".to_string(),
            display_name: "Tester".to_string(),
            email_address: "test@seznam.cz".to_string(),
            status: "active".to_string(),
            auth_method: "password".to_string(),
            imap_config: r#"{"host":"imap.seznam.cz","port":993,"tls":"ssl_tls"}"#.to_string(),
            smtp_config: r#"{"host":"smtp.seznam.cz","port":465,"tls":"ssl_tls"}"#.to_string(),
            sync_preferences: r#"{"interval_minutes":10}"#.to_string(),
            password: "SecretPassword".to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };

        repo.create(&acct).unwrap();

        let fetched = repo.get_by_id("acct-uuid-1").unwrap().expect("must exist");
        assert_eq!(fetched, acct);
        assert_eq!(fetched.password, "SecretPassword");

        let list = repo.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].email_address, "test@seznam.cz");

        // Update
        let mut updated_acct = acct.clone();
        updated_acct.display_name = "Nový Tester".to_string();
        repo.update(&updated_acct).unwrap();

        let fetched_updated = repo.get_by_id("acct-uuid-1").unwrap().unwrap();
        assert_eq!(fetched_updated.display_name, "Nový Tester");

        // Delete
        repo.delete("acct-uuid-1").unwrap();
        assert!(repo.get_by_id("acct-uuid-1").unwrap().is_none());
        assert!(repo.list().unwrap().is_empty());
    }
}
