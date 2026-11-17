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
    deterministic_folder_id, get_default_database_path, get_easymail_app_dir,
    get_or_create_master_key, migrate_legacy_secret_files, store_verified, SecretStore,
    SecretStoreError,
};
use easymail_storage::{AccountRecord, Database, FolderRecord, MessageBodyRecord, MessageRecord};
use pyo3::prelude::*;
use uuid::Uuid;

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

fn secret_error(e: SecretStoreError) -> CoreError {
    CoreError::new(&e.code, &e.message_key)
}

/// Store an account credential under both the id and the e-mail key, verified.
fn store_account_credential(
    store: &dyn SecretStore,
    account_id: &str,
    email: &str,
    secret: &str,
) -> Result<(), SecretStoreError> {
    store_verified(store, &account_credential_key(account_id), secret.as_bytes())?;
    let email_lower = email.trim().to_ascii_lowercase();
    if !email_lower.is_empty() {
        store_verified(store, &account_credential_key(&email_lower), secret.as_bytes())?;
    }
    Ok(())
}

/// Whether the secret store holds a credential for the account (id or e-mail key).
fn account_has_credential(store: &dyn SecretStore, account_id: &str, email: &str) -> bool {
    let present = |k: &str| {
        !k.is_empty()
            && matches!(store.retrieve(&account_credential_key(k)), Ok(Some(ref v)) if !v.is_empty())
    };
    let has_oauth_grant = !account_id.trim().is_empty()
        && matches!(
            store.retrieve(&easymail_core::oauth::oauth_grant_key(account_id.trim())),
            Ok(Some(ref v)) if !v.is_empty()
        );
    has_oauth_grant || present(account_id.trim()) || present(&email.trim().to_ascii_lowercase())
}

/// Unlock the encrypted database (§5):
/// 1. move secrets from legacy files into the OS credential store (one-time),
/// 2. read the master key from the OS store (never regenerated on store errors),
/// 3. open the SQLCipher database,
/// 4. move legacy database passwords into the OS store, verified,
/// 5. only then apply migrations (0003 drops the legacy password storage).
///
/// Any failure aborts before legacy copies are removed.
pub(crate) fn open_encrypted_storage_with(
    store: &dyn SecretStore,
    data_dir: &Path,
    db_path: &Path,
) -> Result<Database, CoreError> {
    migrate_legacy_secret_files(store, data_dir).map_err(secret_error)?;
    let key = get_or_create_master_key(store).map_err(secret_error)?;

    if let Some(parent) = db_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut db = Database::open(db_path, &key)?;

    let legacy = db.legacy_account_passwords()?;
    for entry in &legacy {
        store_account_credential(store, &entry.account_id, &entry.email_address, &entry.password)
            .map_err(secret_error)?;
    }

    let applied_before = db.get_applied_versions()?;
    db.apply_migrations(easymail_storage::migrations::MIGRATIONS)?;
    if !applied_before.contains(&3) {
        // Compact pages freed by the dropped password column (best effort).
        let _ = db.vacuum();
    }
    let _ = db.deduplicate_accounts();
    Ok(db)
}

fn open_encrypted_storage(db_path: &str) -> Result<Database, CoreError> {
    let store = create_default_secret_store();
    open_encrypted_storage_with(store.as_ref(), &get_easymail_app_dir(), Path::new(db_path))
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

    /// Start the backend: unlock the encrypted database and start the runtime.
    ///
    /// Raises `RuntimeError` (with `code` / `message_key` attributes) when the OS
    /// credential store or the encrypted database cannot be used. There is no
    /// silent fallback (§5.1, §5.4).
    fn start(&self, py: Python<'_>) -> PyResult<()> {
        if self.db_path == ":memory:" {
            return self.inner.lock().unwrap().start().map_err(|e| core_error_to_pyerr(&e));
        }

        let db_path = self.db_path.clone();
        let opened = py.allow_threads(|| open_encrypted_storage(&db_path));
        let db = opened.map_err(|e| core_error_to_pyerr(&e))?;
        let accounts = db.accounts().list().unwrap_or_default();
        *self.database.lock().unwrap() = Some(db);

        // The runtime must run before commands are accepted (`core.not_started`).
        self.inner.lock().unwrap().start().map_err(|e| core_error_to_pyerr(&e))?;

        // Load persisted accounts into the core (credentials stay in the OS store).
        let core = self.inner.lock().unwrap();
        for acc in accounts {
            let imap_cfg: serde_json::Value =
                serde_json::from_str(&acc.imap_config).unwrap_or(serde_json::json!({}));
            let smtp_cfg: serde_json::Value =
                serde_json::from_str(&acc.smtp_config).unwrap_or(serde_json::json!({}));
            // No password here: the core reads it from the OS credential store.
            let params = serde_json::json!({
                "id": acc.id,
                "email_address": acc.email_address,
                "display_name": acc.display_name,
                "provider": acc.provider,
                "auth_method": acc.auth_method,
                "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("imap.seznam.cz"),
                "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                "imap_tls": imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or(""),
                "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or("smtp.seznam.cz"),
                "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                "smtp_tls": smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or(""),
                "username": imap_cfg.get("username").and_then(|v| v.as_str()).unwrap_or(""),
            });
            let _ = core.execute(CommandDto {
                command_type: "account.create".to_string(),
                params,
            });
        }
        Ok(())
    }

    /// Delete account and clean up database, credentials (OS store, via core) and core state.
    pub fn delete_account(&self, py: Python<'_>, account_id: String) -> PyResult<bool> {
        let acc_id = account_id.trim().to_string();
        let db_opt = self.database.clone();

        // 1. Delete from SQLite database
        py.allow_threads(|| {
            if let Ok(guard) = db_opt.lock() {
                if let Some(ref db) = *guard {
                    let _ = db.delete_account(&acc_id);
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

    /// Whether a credential is stored for the account (by id or e-mail).
    /// The secret itself never crosses the FFI boundary (§3.1, §5.2).
    pub fn has_account_credential(&self, account_id_or_email: &str) -> bool {
        let trimmed = account_id_or_email.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut email = trimmed.to_string();
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                if let Ok(Some(acc)) = db.accounts().get_by_id(trimmed) {
                    email = acc.email_address;
                }
            }
        }
        let store = create_default_secret_store();
        account_has_credential(store.as_ref(), trimmed, &email)
    }

    #[pyo3(signature = (command_type, params_json = None))]
    fn execute(&self, command_type: String, params_json: Option<String>) -> PyResult<String> {
        let mut params = parse_params(params_json.as_deref())?;

        if command_type == "account.delete" || command_type == "account.remove" {
            let acct_id = params.get("id").or_else(|| params.get("account_id")).and_then(|v| v.as_str()).unwrap_or("");
            if !acct_id.is_empty() {
                if let Ok(guard) = self.database.lock() {
                    if let Some(ref db) = *guard {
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
                    if evt.event_type == "account.updated" {
                        // Persist edited non-secret settings (servers, ports, TLS, name).
                        let id = evt.payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        if let Ok(Some(mut rec)) = db.accounts().get_by_id(id) {
                            let text = |k: &str| evt.payload.get(k).and_then(|v| v.as_str()).map(str::to_string);
                            if let Some(v) = text("display_name") {
                                rec.display_name = v;
                            }
                            if let Some(cfg) = evt.payload.get("imap_config") {
                                rec.imap_config = cfg.to_string();
                            }
                            if let Some(cfg) = evt.payload.get("smtp_config") {
                                rec.smtp_config = cfg.to_string();
                            }
                            rec.updated_at = chrono::Utc::now().to_rfc3339();
                            let _ = db.accounts().update(&rec);
                        }
                    }
                    if evt.event_type == "account.created" {
                        let email = evt.payload.get("email_address").and_then(|v| v.as_str()).unwrap_or("");
                        let email_lower = email.to_ascii_lowercase();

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
                            auth_method: match evt.payload.get("auth_method").and_then(|v| v.as_str()) {
                                Some("oauth2") => "oauth2".to_string(),
                                _ => "password".to_string(),
                            },
                            imap_config: imap_cfg_str,
                            smtp_config: smtp_cfg_str,
                            sync_preferences: "{}".to_string(),
                            created_at: now.clone(),
                            updated_at: now,
                        };
                        let _ = db.accounts().create(&rec);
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
                            let store = create_default_secret_store();
                            let mut accs = Vec::new();
                            for r in records {
                                let imap_cfg: serde_json::Value =
                                    serde_json::from_str(&r.imap_config).unwrap_or(serde_json::json!({}));
                                let smtp_cfg: serde_json::Value =
                                    serde_json::from_str(&r.smtp_config).unwrap_or(serde_json::json!({}));

                                // Never return the secret; only whether one exists.
                                let has_credential =
                                    account_has_credential(store.as_ref(), &r.id, &r.email_address);

                                accs.push(serde_json::json!({
                                    "id": r.id,
                                    "provider": r.provider,
                                    "display_name": r.display_name,
                                    "email_address": r.email_address,
                                    "has_credential": has_credential,
                                    "status": r.status,
                                    "auth_method": r.auth_method,
                                    "imap_host": imap_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                                    "imap_port": imap_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(993),
                                    "imap_tls": imap_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                                    "smtp_host": smtp_cfg.get("host").and_then(|v| v.as_str()).unwrap_or(""),
                                    "smtp_port": smtp_cfg.get("port").and_then(|v| v.as_u64()).unwrap_or(465),
                                    "smtp_tls": smtp_cfg.get("tls").and_then(|v| v.as_str()).unwrap_or("ssl_tls"),
                                    "username": imap_cfg.get("username").and_then(|v| v.as_str()).unwrap_or(""),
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

#[cfg(test)]
mod storage_unlock_tests {
    use super::*;
    use easymail_crypto::{
        write_legacy_secret_file_for_tests, InMemorySecretStore, MASTER_KEY_NAME,
    };
    use std::collections::HashMap;

    struct ReadOnlyStore(InMemorySecretStore);
    impl SecretStore for ReadOnlyStore {
        fn store(&self, _: &str, _: &[u8]) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
        fn retrieve(&self, k: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
            self.0.retrieve(k)
        }
        fn delete(&self, _: &str) -> Result<(), SecretStoreError> {
            Err(SecretStoreError::new("STORAGE_LOCKED", "crypto.os_store_unavailable"))
        }
    }

    /// Build the on-disk state left by earlier revisions: XOR credentials file,
    /// plaintext db.key and a database (migrations 0001+0002) with a password column.
    fn legacy_fixture(dir: &Path) -> [u8; 32] {
        let key = easymail_crypto::generate_database_key();
        let mut entries = HashMap::new();
        entries.insert(MASTER_KEY_NAME.to_string(), key.to_vec());
        write_legacy_secret_file_for_tests(&dir.join("credentials.json"), &entries);
        std::fs::write(dir.join("db.key"), key).unwrap();

        let mut db = Database::open(&dir.join("easymail.db"), &key).unwrap();
        db.apply_migrations(&easymail_storage::migrations::MIGRATIONS[..2]).unwrap();
        db.connection()
            .execute_batch(
                "INSERT INTO accounts (id, provider, display_name, email_address, status,
                     auth_method, imap_config, smtp_config, sync_preferences, password,
                     created_at, updated_at)
                 VALUES ('acc:jan@seznam.cz', 'seznam', 'Jan', 'Jan@seznam.cz', 'active',
                     'password', '{}', '{}', '{}', 'legacy-secret', '2026-01-01', '2026-01-01');",
            )
            .unwrap();
        key
    }

    #[test]
    fn legacy_secrets_move_to_secret_store_and_database_drops_password_column() {
        let dir = tempfile::tempdir().unwrap();
        let key = legacy_fixture(dir.path());
        let store = InMemorySecretStore::new();

        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db"))
            .unwrap();

        assert_eq!(store.retrieve(MASTER_KEY_NAME).unwrap(), Some(key.to_vec()));
        for k in ["acc:jan@seznam.cz", "jan@seznam.cz"] {
            assert_eq!(
                store.retrieve(&account_credential_key(k)).unwrap(),
                Some(b"legacy-secret".to_vec()),
                "credential for {k}"
            );
        }
        assert!(!dir.path().join("credentials.json").exists());
        assert!(!dir.path().join("db.key").exists());
        assert_eq!(db.get_applied_versions().unwrap(), vec![1, 2, 3]);
        assert!(db.legacy_account_passwords().unwrap().is_empty());
        assert_eq!(db.accounts().list().unwrap().len(), 1);
        drop(db);

        // Second start: everything comes from the secret store only.
        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db"))
            .unwrap();
        assert_eq!(db.accounts().list().unwrap().len(), 1);
        assert!(account_has_credential(&store, "acc:jan@seznam.cz", "Jan@seznam.cz"));
    }

    #[test]
    fn unavailable_secret_store_fails_safely_and_keeps_legacy_copies() {
        let dir = tempfile::tempdir().unwrap();
        legacy_fixture(dir.path());
        let store = ReadOnlyStore(InMemorySecretStore::new());

        let err = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db"))
            .err()
            .expect("must fail");
        assert_eq!(err.code, "STORAGE_LOCKED");
        assert!(dir.path().join("credentials.json").exists());
        assert!(dir.path().join("db.key").exists());
    }

    #[test]
    fn fresh_install_creates_key_in_store_and_writes_no_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = InMemorySecretStore::new();
        let db = open_encrypted_storage_with(&store, dir.path(), &dir.path().join("easymail.db"))
            .unwrap();
        assert_eq!(db.get_applied_versions().unwrap(), vec![1, 2, 3]);
        assert!(store.retrieve(MASTER_KEY_NAME).unwrap().is_some());
        assert!(!dir.path().join("db.key").exists());
        assert!(!dir.path().join("credentials.json").exists());
    }
}
