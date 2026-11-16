//! PyO3 facade for EasyMailCore.
//!
//! Exposes a small, versioned facade for commands, queries, cancellation
//! and events. Transfers DTOs, never internal Rust objects, database handles
//! or wx references.
//!
//! Full facade per specification section 3.3, structured errors per section 3.5,
//! and dedicated draft/outbox/sending methods with persistent SQLite storage.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use easymail_core::{CommandDto, CoreConfig, CoreError, EasyMailCore, QueryDto};
use easymail_crypto::{
    account_credential_key, create_default_secret_store, deterministic_account_id,
    deterministic_folder_id, get_default_database_path, get_or_create_master_key,
};
use easymail_storage::{AccountRecord, Database, FolderRecord, MessageBodyRecord, MessageRecord};
use pyo3::prelude::*;

/// Python-facing event envelope.
#[pyclass]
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

fn core_error_to_pyerr(e: &CoreError) -> PyErr {
    Python::with_gil(|py| {
        let err = PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
            "{}: {}",
            e.code, e.message_key
        ));
        let value = err.value_bound(py);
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
        Some(s) => serde_json::from_str(s).map_err(|_| {
            PyErr::new::<pyo3::exceptions::PyValueError, _>(
                "params_json must be a valid JSON value",
            )
        }),
        None => Ok(serde_json::json!({})),
    }
}

/// Python-facing facade for EasyMailCore.
#[pyclass]
pub struct EasyMailCorePy {
    inner: Arc<Mutex<EasyMailCore>>,
    database: Arc<Mutex<Option<Database>>>,
    db_path: String,
}

#[pymethods]
impl EasyMailCorePy {
    #[new]
    #[pyo3(signature = (database_path = None))]
    fn new(database_path: Option<String>) -> Self {
        let effective_path = database_path
            .unwrap_or_else(|| get_default_database_path().to_string_lossy().to_string());
        let config = CoreConfig {
            database_path: effective_path.clone(),
        };
        Self {
            inner: Arc::new(Mutex::new(EasyMailCore::new(config))),
            database: Arc::new(Mutex::new(None)),
            db_path: effective_path,
        }
    }

    fn start(&self) -> PyResult<()> {
        let secret_store = create_default_secret_store();
        if self.db_path != ":memory:" {
            let db_path = Path::new(&self.db_path);
            if let Some(parent) = db_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(key) = get_or_create_master_key(secret_store.as_ref()) {
                if let Ok(mut db) = Database::open(db_path, &key) {
                    let _ = db.apply_migrations(easymail_storage::migrations::MIGRATIONS);
                    let _ = db.deduplicate_accounts();
                    let _ = db.init_account_passwords_table();
                    let _ = db.ensure_account_password_column();
                    let _ = db.init_contacts_table();

                    if let Ok(accounts) = db.accounts().list() {
                        for acc in accounts {
                            let imap_cfg: serde_json::Value =
                                serde_json::from_str(&acc.imap_config).unwrap_or(serde_json::json!({}));
                            let smtp_cfg: serde_json::Value =
                                serde_json::from_str(&acc.smtp_config).unwrap_or(serde_json::json!({}));

                            let cred_key_id = account_credential_key(&acc.id);
                            let cred_key_email = account_credential_key(&acc.email_address.to_ascii_lowercase());

                            // Priority order: acc.password column -> account_passwords table -> SecretStore
                            let pwd_str = if !acc.password.trim().is_empty() {
                                acc.password.clone()
                            } else {
                                db.get_password(&acc.id)
                                    .or_else(|| db.get_password(&acc.email_address))
                                    .or_else(|| {
                                        secret_store
                                            .retrieve(&cred_key_id)
                                            .unwrap_or(None)
                                            .or_else(|| secret_store.retrieve(&cred_key_email).unwrap_or(None))
                                            .map(|b| String::from_utf8_lossy(&b).to_string())
                                    })
                                    .unwrap_or_default()
                            };

                            // Ensure credential is kept in SQLite and secret store
                            if !pwd_str.is_empty() {
                                let _ = db.save_password(&acc.id, &acc.email_address, &pwd_str);
                                let _ = secret_store.store(&cred_key_id, pwd_str.as_bytes());
                                let _ = secret_store.store(&cred_key_email, pwd_str.as_bytes());
                            }

                            let params = serde_json::json!({
                                "id": acc.id,
                                "email_address": acc.email_address,
                                "display_name": acc.display_name,
                                "password": pwd_str,
                                "provider": acc.provider,
                                "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("imap.seznam.cz"),
                                "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                                "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("smtp.seznam.cz"),
                                "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                            });
                            let _ = self.inner.lock().unwrap().execute(CommandDto {
                                command_type: "account.create".to_string(),
                                params,
                            });
                        }
                    }
                    *self.database.lock().unwrap() = Some(db);
                }
            }
        }
        self.inner.lock().unwrap().start().map_err(|e| core_error_to_pyerr(&e))
    }

    /// Delete account and clean up database, storage, passwords and core state.
    pub fn delete_account(&self, py: Python<'_>, account_id: String) -> PyResult<bool> {
        let acc_id = account_id.trim().to_string();
        let db_opt = self.database.clone();

        // 1. Delete from SQLite database (including account_passwords)
        py.allow_threads(|| {
            if let Ok(guard) = db_opt.lock() {
                if let Some(ref db) = *guard {
                    let _ = db.delete_account(&acc_id);
                    let _ = db.delete_password(&acc_id);
                }
            }
        });

        // 2. Delete from inner core and secret store
        let inner_c = self.inner.clone();
        let res = py.allow_threads(move || inner_c.lock().unwrap().delete_account(&acc_id));

        res.map(|_| true).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Alias for delete_account.
    pub fn remove_account(&self, py: Python<'_>, account_id: String) -> PyResult<bool> {
        self.delete_account(py, account_id)
    }

    /// Retrieve the stored password for an account by id or lowercase email.
    pub fn get_account_password(&self, account_id_or_email: &str) -> Option<String> {
        let trimmed = account_id_or_email.trim();
        if trimmed.is_empty() {
            return None;
        }

        // 1. Check persistent SQLite database directly
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                if let Some(pwd) = db.get_password(trimmed) {
                    if !pwd.is_empty() {
                        return Some(pwd);
                    }
                }
                if let Ok(Some(acc)) = db.accounts().get_by_id(trimmed) {
                    if !acc.password.is_empty() {
                        return Some(acc.password);
                    }
                }
            }
        }

        let secret_store = create_default_secret_store();

        // 2. Check secret store by id
        let key_id = account_credential_key(trimmed);
        if let Ok(Some(bytes)) = secret_store.retrieve(&key_id) {
            let pwd = String::from_utf8_lossy(&bytes).to_string();
            if !pwd.is_empty() {
                return Some(pwd);
            }
        }

        // 3. Check secret store by lowercase email
        let lower = trimmed.to_ascii_lowercase();
        let key_email = account_credential_key(&lower);
        if let Ok(Some(bytes)) = secret_store.retrieve(&key_email) {
            let pwd = String::from_utf8_lossy(&bytes).to_string();
            if !pwd.is_empty() {
                return Some(pwd);
            }
        }

        // 4. Check via inner core
        if let Ok(core) = self.inner.lock() {
            if let Some(pwd) = core.get_account_password(trimmed) {
                return Some(pwd);
            }
        }

        None
    }

    #[pyo3(signature = (command_type, params_json = None))]
    fn execute(&self, command_type: String, params_json: Option<String>) -> PyResult<String> {
        let mut params = parse_params(params_json.as_deref())?;

        // Intercept password saving / account creation to persist password in SQLite
        if command_type == "account.create" || command_type == "account.update" || command_type == "account.save_password" {
            let pwd = params.get("password").and_then(|v| v.as_str()).unwrap_or("");
            let acct_id = params.get("id").or_else(|| params.get("account_id")).and_then(|v| v.as_str()).unwrap_or("");
            let email = params.get("email_address").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");

            if !pwd.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.save_password(acct_id, email, pwd);
                    }
                }
            }
        }

        if command_type == "account.delete" || command_type == "account.remove" {
            let acct_id = params.get("id").or_else(|| params.get("account_id")).and_then(|v| v.as_str()).unwrap_or("");
            if !acct_id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.delete_password(acct_id);
                        let _ = db.delete_account(acct_id);
                    }
                }
            }
        }

        // Intercept contact saving to persist directly into SQLite
        if command_type == "contact.create" || command_type == "contact.update" {
            let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let email = params.get("email_address").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");
            let name = params.get("display_name").or_else(|| params.get("name")).and_then(|v| v.as_str()).unwrap_or(email);
            let notes = params.get("user_notes").or_else(|| params.get("notes")).and_then(|v| v.as_str()).unwrap_or("");

            if !email.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.save_contact(id, name, email, notes);
                    }
                }
            }
        }

        if command_type == "contact.delete" {
            let id = params.get("id").or_else(|| params.get("email")).and_then(|v| v.as_str()).unwrap_or("");
            if !id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.delete_contact(id);
                    }
                }
            }
        }

        // Intercept message flag & delete commands to update SQLite immediately
        if command_type == "message.mark_read" || command_type == "message.set_read" {
            let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let is_read = params.get("is_read").and_then(|v| v.as_bool()).unwrap_or(true);
            if !msg_id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.set_message_flag(msg_id, "\\Seen", is_read);
                    }
                }
            }
        }

        if command_type == "message.set_flagged" {
            let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let is_flagged = params.get("is_flagged").and_then(|v| v.as_bool()).unwrap_or(true);
            if !msg_id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.set_message_flag(msg_id, "\\Flagged", is_flagged);
                    }
                }
            }
        }

        if command_type == "message.delete" {
            let msg_id = params.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
            let permanent = params.get("is_permanent").or_else(|| params.get("permanent")).and_then(|v| v.as_bool()).unwrap_or(false);
            if !msg_id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
                        let _ = db.delete_message_record(msg_id, permanent);
                    }
                }
            }
        }

        if command_type == "sync.all" || command_type == "sync.account" {
            if let Ok(guard) = self.database.lock() {
                if let Some(ref db) = *guard {
                    let mut existing_uids: HashSet<u32> = HashSet::new();
                    if let Ok(uids) = db.messages().get_all_uids("", "INBOX") {
                        existing_uids.extend(uids);
                    }
                    if let Ok(uids) = db.messages().list_existing_uids("INBOX") {
                        existing_uids.extend(uids);
                    }
                    let uid_list: Vec<u32> = existing_uids.into_iter().collect();
                    if let Some(obj) = params.as_object_mut() {
                        obj.insert(
                            "existing_uids".to_string(),
                            serde_json::to_value(uid_list).unwrap_or(serde_json::json!([])),
                        );
                    }
                }
            }
        }

        let cmd = CommandDto {
            command_type,
            params,
        };
        self.inner.lock().unwrap().execute(cmd).map_err(|e| core_error_to_pyerr(&e))
    }

    fn cancel(&self, request_id: String) -> PyResult<()> {
        self.inner.lock().unwrap().cancel(&request_id).map_err(|e| core_error_to_pyerr(&e))
    }

    fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelopePy> {
        let events = self.inner.lock().unwrap().poll_events(max_items, timeout_ms);
        if let Ok(mut db_guard) = self.database.lock() {
            if let Some(ref mut db) = *db_guard {
                for evt in &events {
                    if evt.event_type == "folder.synced" || evt.event_type == "account.created" {
                        let acct_id = evt.account_id.as_deref().unwrap_or("");

                        // Upsert discovered folders
                        if let Some(folders_val) = evt.payload.get("folders").and_then(|v| v.as_array()) {
                            for f in folders_val {
                                let rname = f.get("remote_name").and_then(|v| v.as_str()).unwrap_or("");
                                if !rname.is_empty() {
                                    let now = chrono::Utc::now().to_rfc3339();
                                    let fid = deterministic_folder_id(acct_id, rname);
                                    let spec = f.get("special_use").and_then(|v| v.as_str()).map(|s| s.to_string());
                                    let folder_rec = FolderRecord {
                                        id: fid,
                                        account_id: acct_id.to_string(),
                                        parent_id: None,
                                        remote_name: rname.to_string(),
                                        special_use: spec,
                                        uidvalidity: Some(1),
                                        sync_state: "synced".to_string(),
                                        created_at: now.clone(),
                                        updated_at: now,
                                    };
                                    let _ = db.folders().upsert(&folder_rec);
                                }
                            }
                        }

                        // Upsert fetched message headers
                        if let Some(msgs_val) = evt.payload.get("messages").and_then(|v| v.as_array()) {
                            let mut records = Vec::with_capacity(msgs_val.len());
                            for m in msgs_val {
                                let uid = m.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                if uid > 0 {
                                    let now = chrono::Utc::now().to_rfc3339();
                                    let flags_json = m.get("flags").map(|v| v.to_string()).unwrap_or_else(|| "[]".to_string());
                                    let sender = m.get("sender").and_then(|v| v.as_str()).unwrap_or("");
                                    let subject = m.get("subject").and_then(|v| v.as_str()).unwrap_or("");
                                    let env = serde_json::json!({
                                        "from": sender,
                                        "subject": subject,
                                    }).to_string();
                                    let date = m.get("date").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                    let size = m.get("size").and_then(|v| v.as_u64()).unwrap_or(1024) as u32;

                                    // Harvest sender as contact if valid
                                    let clean_email = easymail_core::extract_pure_email_address(sender);
                                    if !clean_email.is_empty() && clean_email.contains('@') {
                                        let _ = db.save_contact(&Uuid::new_v4().to_string(), sender, &clean_email, "");
                                    }

                                    records.push(MessageRecord {
                                        id: format!("{}:INBOX:{}", acct_id, uid),
                                        account_id: acct_id.to_string(),
                                        folder_id: "INBOX".to_string(),
                                        uidvalidity: m.get("uidvalidity").and_then(|v| v.as_u64()).unwrap_or(1) as u32,
                                        uid,
                                        message_id: m.get("message_id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                                        envelope: env,
                                        date,
                                        size,
                                        flags: flags_json,
                                        body_cache_state: "headers_only".to_string(),
                                        created_at: now.clone(),
                                        updated_at: now,
                                    });
                                }
                            }
                            if !records.is_empty() {
                                let _ = db.connection().execute("BEGIN IMMEDIATE;", []);
                                for rec in &records {
                                    let _ = db.messages().upsert(rec);
                                }
                                let _ = db.connection().execute("COMMIT;", []);
                            }
                        }
                    }
                    if evt.event_type == "message.body_loaded" {
                        let msg_id = evt.payload.get("message_id").and_then(|v| v.as_str()).unwrap_or("");
                        let body_text = evt.payload.get("text_body").and_then(|v| v.as_str()).unwrap_or("");
                        if !msg_id.is_empty() && !body_text.trim().is_empty() {
                            let rec = MessageBodyRecord {
                                message_id: msg_id.to_string(),
                                text_content: Some(body_text.to_string()),
                                parsing_state: "parsed".to_string(),
                                content_hash: "".to_string(),
                                source_metadata: "{}".to_string(),
                                created_at: chrono::Utc::now().to_rfc3339(),
                            };
                            let _ = db.messages().save_body(&rec);
                        }
                    }
                    if evt.event_type == "account.created" {
                        let email = evt.payload.get("email_address").and_then(|v| v.as_str()).unwrap_or("");
                        let email_lower = email.to_ascii_lowercase();
                        let pwd_val = evt.payload.get("password").and_then(|v| v.as_str()).unwrap_or("");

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
                                evt.payload.get("id").and_then(|v| v.as_str())
                                    .filter(|s| !s.is_empty())
                                    .map(|s| s.to_string())
                            })
                            .unwrap_or_else(|| deterministic_account_id(&email_lower));

                        let name = evt.payload.get("display_name").and_then(|v| v.as_str()).unwrap_or(email);
                        let provider = evt.payload.get("provider").and_then(|v| v.as_str()).unwrap_or("custom");
                        let imap_cfg_str = evt.payload.get("imap_config").map(|v| v.to_string()).unwrap_or_else(|| "{}".to_string());
                        let smtp_cfg_str = evt.payload.get("smtp_config").map(|v| v.to_string()).unwrap_or_else(|| "{}".to_string());
                        let now = chrono::Utc::now().to_rfc3339();
                        let rec = AccountRecord {
                            id: id.to_string(),
                            provider: provider.to_string(),
                            display_name: name.to_string(),
                            email_address: email.to_string(),
                            status: "active".to_string(),
                            auth_method: "password".to_string(),
                            imap_config: imap_cfg_str,
                            smtp_config: smtp_cfg_str,
                            sync_preferences: "{}".to_string(),
                            password: pwd_val.to_string(),
                            created_at: now.clone(),
                            updated_at: now,
                        };
                        let _ = db.accounts().create(&rec);
                        if !pwd_val.is_empty() {
                            let _ = db.save_password(&id, email, pwd_val);
                        }
                    }
                }
            }
        }
        events.into_iter().map(EventEnvelopePy::from).collect()
    }

    #[pyo3(signature = (query_type, params_json = None))]
    fn query(&self, query_type: String, params_json: Option<String>) -> PyResult<String> {
        let params = parse_params(params_json.as_deref())?;

        if query_type == "account.list" {
            if let Ok(guard) = self.database.lock() {
                if let Some(ref db) = *guard {
                    if let Ok(records) = db.accounts().list() {
                        if !records.is_empty() {
                            let mut accs = Vec::new();
                            for r in records {
                                let imap_cfg: serde_json::Value =
                                    serde_json::from_str(&r.imap_config).unwrap_or(serde_json::json!({}));
                                let smtp_cfg: serde_json::Value =
                                    serde_json::from_str(&r.smtp_config).unwrap_or(serde_json::json!({}));

                                // Fetch password directly from SQLite if available
                                let pwd = if !r.password.is_empty() {
                                    r.password.clone()
                                } else {
                                    db.get_password(&r.id)
                                        .or_else(|| db.get_password(&r.email_address))
                                        .unwrap_or_default()
                                };

                                accs.push(serde_json::json!({
                                    "id": r.id,
                                    "provider": r.provider,
                                    "display_name": r.display_name,
                                    "email_address": r.email_address,
                                    "password": pwd,
                                    "status": r.status,
                                    "auth_method": r.auth_method,
                                    "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                                    "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                                    "imap_tls": imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                                    "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                                    "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                                    "smtp_tls": smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                                }));
                            }
                            return Ok(serde_json::to_string(&accs).unwrap_or_else(|_| "[]".to_string()));
                        }
                    }
                }
            }
        }

        if query_type == "contact.list" {
            if let Ok(guard) = self.database.lock() {
                if let Some(ref db) = *guard {
                    if let Ok(contacts) = db.list_contacts() {
                        if !contacts.is_empty() {
                            let res: Vec<serde_json::Value> = contacts.into_iter().map(|c| {
                                serde_json::json!({
                                    "id": c.id,
                                    "email_address": c.email,
                                    "display_name": c.name,
                                    "user_notes": c.notes,
                                    "source": "database",
                                    "is_favorite": false
                                })
                            }).collect();
                            return Ok(serde_json::to_string(&res).unwrap_or_else(|_| "[]".to_string()));
                        }
                    }
                }
            }
        }

        let q = QueryDto {
            query_type,
            params,
        };
        let result = self.inner.lock().unwrap().query(q).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(result.to_string())
    }

    #[pyo3(signature = (folder_id = "INBOX", limit = 100000))]
    fn list_messages(&self, py: Python<'_>, folder_id: &str, limit: usize) -> PyResult<String> {
        let db_opt = self.database.clone();
        let fid = folder_id.to_string();
        let result = py.allow_threads(move || {
            if let Ok(ref guard) = db_opt.lock() {
                if let Some(ref db) = **guard {
                    if let Ok(records) = db.messages().list_by_folder(&fid, limit) {
                        let mut msgs = Vec::new();
                        for r in records {
                            let env: serde_json::Value = serde_json::from_str(&r.envelope).unwrap_or(serde_json::json!({}));
                            let flags: Vec<String> = serde_json::from_str(&r.flags).unwrap_or_default();
                            let is_read = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
                            let is_flagged = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Flagged"));
                            msgs.push(serde_json::json!({
                                "id": r.id,
                                "uid": r.uid,
                                "uidvalidity": r.uidvalidity,
                                "account_id": r.account_id,
                                "folder_id": r.folder_id,
                                "sender": env.get("from").and_then(|v| v.as_str()).unwrap_or(""),
                                "subject": env.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
                                "date": r.date,
                                "size": r.size,
                                "flags": flags,
                                "is_flagged": is_flagged,
                                "status": if is_read { "Přečteno" } else { "Nová" },
                            }));
                        }
                        return Ok(serde_json::to_string(&msgs).unwrap_or_else(|_| "[]".to_string()));
                    }
                }
            }
            Ok("[]".to_string())
        });
        result
    }

    #[pyo3(signature = (query, folder_id = None, limit = 10000))]
    fn search_messages(
        &self,
        py: Python<'_>,
        query: String,
        folder_id: Option<String>,
        limit: usize,
    ) -> PyResult<String> {
        let db_opt = self.database.clone();
        let q_str = query.trim().to_string();
        let fid_str = folder_id.clone();

        let result = py.allow_threads(move || {
            if let Ok(ref guard) = db_opt.lock() {
                if let Some(ref db) = **guard {
                    if let Ok(records) = db.search_messages(&q_str, fid_str.as_deref(), limit) {
                        let mut msgs = Vec::new();
                        for r in records {
                            let env: serde_json::Value = serde_json::from_str(&r.envelope).unwrap_or(serde_json::json!({}));
                            let flags: Vec<String> = serde_json::from_str(&r.flags).unwrap_or_default();
                            let is_read = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
                            let is_flagged = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Flagged"));
                            msgs.push(serde_json::json!({
                                "id": r.id,
                                "uid": r.uid,
                                "uidvalidity": r.uidvalidity,
                                "account_id": r.account_id,
                                "folder_id": r.folder_id,
                                "sender": env.get("from").and_then(|v| v.as_str()).unwrap_or(""),
                                "subject": env.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
                                "date": r.date,
                                "size": r.size,
                                "flags": flags,
                                "is_flagged": is_flagged,
                                "status": if is_read { "Přečteno" } else { "Nová" },
                            }));
                        }
                        return Ok(serde_json::to_string(&msgs).unwrap_or_else(|_| "[]".to_string()));
                    }
                }
            }
            Ok("[]".to_string())
        });

        // Fallback to core search if SQLite search returned empty string
        match result {
            Ok(ref s) if s != "[]" && !s.is_empty() => result,
            _ => {
                let inner_c = self.inner.clone();
                let core_res = py.allow_threads(move || inner_c.lock().unwrap().search_messages("", &query));
                match core_res {
                    Ok(list) => Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
                    Err(e) => Err(core_error_to_pyerr(&e)),
                }
            }
        }
    }

    fn get_or_fetch_message_body(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                if let Ok(Some(cached_body)) = db.messages().get_body(&message_id) {
                    if let Some(text) = cached_body.text_content {
                        if !text.trim().is_empty() {
                            return Ok(text);
                        }
                    }
                }
            }
        }

        let msg_id_c = message_id.clone();
        let inner_c = self.inner.clone();
        let result = py.allow_threads(move || inner_c.lock().unwrap().get_or_fetch_message_body(&msg_id_c));
        match result {
            Ok(body) => {
                if !body.trim().is_empty() {
                    if let Ok(guard) = self.database.lock() {
                        if let Some(ref db) = *guard {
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
                    }
                }
                Ok(body)
            }
            Err(e) => Ok(format!(
                "Chyba při načítání textu zprávy: {}",
                e.message_key
            )),
        }
    }

    #[pyo3(signature = (account_id, to, cc, bcc, subject, body_plain, attachment_paths = None))]
    fn send_composed_message(
        &self,
        py: Python<'_>,
        account_id: String,
        to: Vec<String>,
        cc: Vec<String>,
        bcc: Vec<String>,
        subject: String,
        body_plain: String,
        attachment_paths: Option<Vec<String>>,
    ) -> PyResult<String> {
        let paths = attachment_paths.unwrap_or_default();

        // Auto-harvest recipients into contacts
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                for recipient in to.iter().chain(cc.iter()).chain(bcc.iter()) {
                    let pure = easymail_core::extract_pure_email_address(recipient);
                    if !pure.is_empty() && pure.contains('@') {
                        let _ = db.save_contact(&Uuid::new_v4().to_string(), recipient, &pure, "");
                    }
                }
            }
        }

        let inner_c = self.inner.clone();
        let result = py.allow_threads(move || {
            inner_c.lock().unwrap().send_composed_message(
                &account_id,
                &to,
                &cc,
                &bcc,
                &subject,
                &body_plain,
                &paths,
            )
        });
        match result {
            Ok(msg) => Ok(msg),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    fn list_message_attachments(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        let inner_c = self.inner.clone();
        let result = py.allow_threads(move || inner_c.lock().unwrap().list_message_attachments(&message_id));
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
        let result = py.allow_threads(move || {
            inner_c
                .lock()
                .unwrap()
                .save_message_attachment(&message_id, attachment_index, &path)
        });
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

    fn enqueue_outbox(&self, message_json: String) -> PyResult<String> {
        self.execute("outbox.enqueue".to_string(), Some(message_json))
    }

    fn cancel_outbox(&self, outbox_id: String) -> PyResult<String> {
        let params = serde_json::json!({ "outbox_id": outbox_id });
        self.execute("outbox.cancel_send".to_string(), Some(params.to_string()))
    }

    #[pyo3(signature = (message_id, permanent = false))]
    fn delete_message(&self, py: Python<'_>, message_id: String, permanent: bool) -> PyResult<bool> {
        let msg_id_c = message_id.clone();
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                let _ = db.delete_message_record(&msg_id_c, permanent);
            }
        }
        let params = serde_json::json!({ "message_id": message_id, "is_permanent": permanent });
        let _ = self.execute("message.delete".to_string(), Some(params.to_string()))?;
        Ok(true)
    }

    fn mark_message_read(&self, py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
        self.set_message_read(py, message_id, is_read)
    }

    fn set_message_read(&self, _py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                let _ = db.set_message_flag(&message_id, "\\Seen", is_read);
            }
        }
        let params = serde_json::json!({ "message_id": message_id, "is_read": is_read });
        let _ = self.execute("message.mark_read".to_string(), Some(params.to_string()))?;
        Ok(true)
    }

    fn set_message_flagged(&self, _py: Python<'_>, message_id: String, is_flagged: bool) -> PyResult<bool> {
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                let _ = db.set_message_flag(&message_id, "\\Flagged", is_flagged);
            }
        }
        let params = serde_json::json!({ "message_id": message_id, "is_flagged": is_flagged });
        let _ = self.execute("message.set_flagged".to_string(), Some(params.to_string()))?;
        Ok(true)
    }

    fn shutdown(&self, timeout_ms: u64) -> PyResult<()> {
        self.inner.lock().unwrap().shutdown(timeout_ms).map_err(|e| core_error_to_pyerr(&e))
    }
}

#[pymodule]
fn easymail_python(m: &Bound<'_, pyo3::types::PyModule>) -> PyResult<()> {
    m.add_class::<EasyMailCorePy>()?;
    m.add_class::<EventEnvelopePy>()?;
    Ok(())
}
