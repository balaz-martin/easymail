//! PyO3 facade for EasyMailCore.
//!
//! Exposes a small, versioned facade for commands, queries, cancellation
//! and events. Transfers DTOs, never internal Rust objects, database handles
//! or wx references.
//!
//! Stage 1 & 3 slice: full facade per specification section 3.3, structured
//! errors per section 3.5, and dedicated draft/outbox/sending methods.

use std::path::Path;
use std::sync::{Arc, Mutex};

use easymail_core::{CommandDto, CoreConfig, CoreError, EasyMailCore, QueryDto};
use easymail_crypto::{account_credential_key, create_default_secret_store, get_or_create_master_key};
use easymail_storage::{AccountRecord, Database, MessageBodyRecord, MessageRecord};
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

/// Convert a CoreError into a Python exception carrying the stable fields
/// from specification section 3.5, so the UI never compares free-form text.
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

/// Parse optional JSON params; `None` means empty params.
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
    inner: EasyMailCore,
    database: Arc<Mutex<Option<Database>>>,
    db_path: Option<String>,
}

#[pymethods]
impl EasyMailCorePy {
    #[new]
    #[pyo3(signature = (database_path = None))]
    fn new(database_path: Option<String>) -> Self {
        let config = match database_path.as_deref() {
            Some(path) => CoreConfig { database_path: path.to_string() },
            None => CoreConfig::default(),
        };
        Self {
            inner: EasyMailCore::new(config),
            database: Arc::new(Mutex::new(None)),
            db_path: database_path,
        }
    }

    fn start(&mut self) -> PyResult<()> {
        // Open persistent database with master key from secret store if path is provided
        if let Some(ref path_str) = self.db_path {
            if path_str != ":memory:" {
                let db_path = Path::new(path_str);
                if let Some(parent) = db_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let secret_store = create_default_secret_store();
                if let Ok(key) = get_or_create_master_key(secret_store.as_ref()) {
                    if let Ok(mut db) = Database::open(db_path, &key) {
                        let _ = db.apply_migrations(easymail_storage::migrations::MIGRATIONS);
                        if let Ok(accounts) = db.accounts().list() {
                            for acc in accounts {
                                let imap_cfg: serde_json::Value = serde_json::from_str(&acc.imap_config).unwrap_or(serde_json::json!({}));
                                let smtp_cfg: serde_json::Value = serde_json::from_str(&acc.smtp_config).unwrap_or(serde_json::json!({}));
                                
                                // Retrieve password from secure store to populate EasyMailCore runtime state
                                let cred_key = account_credential_key(&acc.id);
                                let pwd_str = secret_store
                                    .retrieve(&cred_key)
                                    .unwrap_or(None)
                                    .map(|b| String::from_utf8_lossy(&b).to_string())
                                    .unwrap_or_default();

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
                                let _ = self.inner.execute(CommandDto {
                                    command_type: "account.create".to_string(),
                                    params,
                                });
                            }
                        }
                        *self.database.lock().unwrap() = Some(db);
                    }
                }
            }
        }
        self.inner.start().map_err(|e| core_error_to_pyerr(&e))
    }

    #[pyo3(signature = (command_type, params_json = None))]
    fn execute(&mut self, command_type: String, params_json: Option<String>) -> PyResult<String> {
        let mut params = parse_params(params_json.as_deref())?;

        // If command is sync.all or sync.account, inject current local bounds for INBOX
        if command_type == "sync.all" || command_type == "sync.account" {
            if let Ok(guard) = self.database.lock() {
                if let Some(ref db) = *guard {
                    if let Ok((min_u, max_u, cnt)) = db.messages().get_uid_bounds("", "INBOX") {
                        if let Some(obj) = params.as_object_mut() {
                            obj.insert(
                                "bounds".to_string(),
                                serde_json::json!({
                                    "min_uid": min_u,
                                    "max_uid": max_u,
                                    "count": cnt,
                                }),
                            );
                        }
                    }
                }
            }
        }

        let cmd = CommandDto {
            command_type,
            params,
        };
        self.inner.execute(cmd).map_err(|e| core_error_to_pyerr(&e))
    }

    fn cancel(&mut self, request_id: String) -> PyResult<()> {
        self.inner.cancel(&request_id).map_err(|e| core_error_to_pyerr(&e))
    }

    fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelopePy> {
        let events = self.inner.poll_events(max_items, timeout_ms);
        // Persist accounts and synced message headers into local SQLite vault using fast batch operations
        if let Ok(mut db_guard) = self.database.lock() {
            if let Some(ref mut db) = *db_guard {
                for evt in &events {
                    if evt.event_type == "folder.synced" || evt.event_type == "account.created" {
                        let acct_id = evt.account_id.as_deref().unwrap_or("");
                        if let Some(msgs_val) = evt.payload.get("messages").and_then(|v| v.as_array()) {
                            let mut records = Vec::with_capacity(msgs_val.len());
                            for m in msgs_val {
                                let uid = m.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                if uid > 0 {
                                    let now = chrono::Utc::now().to_rfc3339();
                                    let flags_json = m.get("flags").map(|v| v.to_string()).unwrap_or_else(|| "[]".to_string());
                                    let env = serde_json::json!({
                                        "from": m.get("sender").and_then(|v| v.as_str()).unwrap_or(""),
                                        "subject": m.get("subject").and_then(|v| v.as_str()).unwrap_or(""),
                                    }).to_string();
                                    let date = m.get("date").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                    let size = m.get("size").and_then(|v| v.as_u64()).unwrap_or(1024) as u32;
                                    records.push(MessageRecord {
                                        id: format!("{}:{}", acct_id, uid),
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
                                // Execute batch upsert inside a single quick transaction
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
                        let id = evt.payload.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let email = evt.payload.get("email_address").and_then(|v| v.as_str()).unwrap_or("");
                        let name = evt.payload.get("display_name").and_then(|v| v.as_str()).unwrap_or(email);
                        let provider = evt.payload.get("provider").and_then(|v| v.as_str()).unwrap_or("custom");
                        let now = chrono::Utc::now().to_rfc3339();
                        let rec = AccountRecord {
                            id: id.to_string(),
                            provider: provider.to_string(),
                            display_name: name.to_string(),
                            email_address: email.to_string(),
                            status: "active".to_string(),
                            auth_method: "password".to_string(),
                            imap_config: "{}".to_string(),
                            smtp_config: "{}".to_string(),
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
        let q = QueryDto {
            query_type,
            params,
        };
        let result = self.inner.query(q).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(result.to_string())
    }

    /// List messages from local database storage for a folder without artificial caps.
    #[pyo3(signature = (folder_id = "INBOX", limit = 50000))]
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

    /// Retrieve message body from local SQLite cache first; if not present, fetch via IMAP and cache permanently.
    fn get_or_fetch_message_body(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        // Step a: Check local SQLite storage first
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

        // Step b: Fall back to IMAP fetch via core
        let msg_id_c = message_id.clone();
        let result = py.allow_threads(|| self.inner.get_or_fetch_message_body(&msg_id_c));
        match result {
            Ok(body) => {
                // Permanently cache the downloaded body into SQLite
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

    /// Build RFC 5322 MIME message and send immediately via SMTP enforcing TLS without blocking Python GIL.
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
        let result = py.allow_threads(|| {
            self.inner.send_composed_message(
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

    /// List incoming message attachments as JSON string.
    fn list_message_attachments(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        let result = py.allow_threads(|| self.inner.list_message_attachments(&message_id));
        match result {
            Ok(list) => Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    /// Save incoming message attachment to disk safely.
    fn save_message_attachment(
        &self,
        py: Python<'_>,
        message_id: String,
        attachment_index: usize,
        target_path: String,
    ) -> PyResult<bool> {
        let path = std::path::PathBuf::from(target_path);
        let result = py.allow_threads(|| {
            self.inner
                .save_message_attachment(&message_id, attachment_index, &path)
        });
        match result {
            Ok(saved) => Ok(saved),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    /// Convenience shortcut for saving drafts per Stage 3 (§12).
    fn save_draft(&mut self, draft_json: String) -> PyResult<String> {
        self.execute("composer.save_draft".to_string(), Some(draft_json))
    }

    /// Convenience shortcut for deleting drafts (§12).
    fn delete_draft(&mut self, draft_id: String) -> PyResult<String> {
        let params = serde_json::json!({ "draft_id": draft_id });
        self.execute("composer.delete_draft".to_string(), Some(params.to_string()))
    }

    /// Convenience shortcut for queuing outgoing message to outbox (§7.1, §7.2).
    fn enqueue_outbox(&mut self, message_json: String) -> PyResult<String> {
        self.execute("outbox.enqueue".to_string(), Some(message_json))
    }

    /// Convenience shortcut for cancelling sending within undo-send delay (§7.2).
    fn cancel_outbox(&mut self, outbox_id: String) -> PyResult<String> {
        let params = serde_json::json!({ "outbox_id": outbox_id });
        self.execute("outbox.cancel_send".to_string(), Some(params.to_string()))
    }

    /// Delete message on server and in storage without blocking Python GIL.
    fn delete_message(&self, py: Python<'_>, message_id: String) -> PyResult<bool> {
        let msg_id_c = message_id.clone();
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                let _ = db.messages().delete_permanent(&msg_id_c);
            }
        }
        let result = py.allow_threads(|| self.inner.delete_message(&message_id));
        result.map(|_| true).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Mark message as read/unread on server and in storage without blocking Python GIL.
    fn mark_message_read(&self, py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
        let flags_json = if is_read { "[\"\\\\Seen\"]" } else { "[]" };
        if let Ok(guard) = self.database.lock() {
            if let Some(ref db) = *guard {
                let _ = db.messages().update_flags(&message_id, flags_json);
            }
        }
        let result = py.allow_threads(|| self.inner.mark_message_read(&message_id, is_read));
        result.map(|_| true).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Search messages by query matching subject, sender, and body without blocking Python GIL.
    fn search_messages(&self, py: Python<'_>, account_id: String, query: String) -> PyResult<String> {
        let result = py.allow_threads(|| self.inner.search_messages(&account_id, &query));
        match result {
            Ok(messages) => Ok(serde_json::to_string(&messages).unwrap_or_else(|_| "[]".to_string())),
            Err(e) => Err(core_error_to_pyerr(&e)),
        }
    }

    fn shutdown(&mut self, timeout_ms: u64) -> PyResult<()> {
        self.inner.shutdown(timeout_ms).map_err(|e| core_error_to_pyerr(&e))
    }
}

/// Python module.
#[pymodule]
fn easymail_python(m: &Bound<'_, pyo3::types::PyModule>) -> PyResult<()> {
    m.add_class::<EasyMailCorePy>()?;
    m.add_class::<EventEnvelopePy>()?;
    Ok(())
}
