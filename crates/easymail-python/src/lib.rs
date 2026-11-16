//! PyO3 facade for EasyMailCore.
//!
//! Exposes a small, versioned facade for commands, queries, cancellation
//! and events. Transfers DTOs, never internal Rust objects, database handles
//! or wx references.
//!
//! Stage 1 & 3 slice: full facade per specification section 3.3, structured
//! errors per section 3.5, and dedicated draft/outbox/sending methods.

use easymail_core::{CommandDto, CoreConfig, CoreError, EasyMailCore, QueryDto};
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
///
/// Interface contract per specification section 3.3:
///   core = EasyMailCore(config)
///   core.start()
///   request_id = core.execute(command_dto)
///   core.cancel(request_id)
///   events = core.poll_events(max_items=100, timeout_ms=0)
///   result = core.query(query_dto)
///   core.shutdown(timeout_ms=10_000)
#[pyclass]
pub struct EasyMailCorePy {
    inner: EasyMailCore,
}

#[pymethods]
impl EasyMailCorePy {
    #[new]
    #[pyo3(signature = (database_path = None))]
    fn new(database_path: Option<String>) -> Self {
        let config = match database_path {
            Some(path) => CoreConfig { database_path: path },
            None => CoreConfig::default(),
        };
        Self {
            inner: EasyMailCore::new(config),
        }
    }

    fn start(&mut self) -> PyResult<()> {
        self.inner.start().map_err(|e| core_error_to_pyerr(&e))
    }

    #[pyo3(signature = (command_type, params_json = None))]
    fn execute(&mut self, command_type: String, params_json: Option<String>) -> PyResult<String> {
        let params = parse_params(params_json.as_deref())?;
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
        self.inner
            .poll_events(max_items, timeout_ms)
            .into_iter()
            .map(EventEnvelopePy::from)
            .collect()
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

    /// List messages from local database storage for a folder without artificial 250 caps.
    #[pyo3(signature = (folder_id = "INBOX", limit = 50000))]
    fn list_messages(&self, py: Python<'_>, folder_id: &str, limit: usize) -> PyResult<String> {
        let params = serde_json::json!({
            "folder_id": folder_id,
            "limit": limit
        });
        let q = QueryDto {
            query_type: "message.list".to_string(),
            params,
        };
        let result = py.allow_threads(|| self.inner.query(q)).map_err(|e| core_error_to_pyerr(&e))?;
        Ok(result.to_string())
    }

    /// Retrieve message body from cache or fetch directly from IMAP without blocking Python GIL.
    fn get_or_fetch_message_body(&self, py: Python<'_>, message_id: String) -> PyResult<String> {
        let result = py.allow_threads(|| self.inner.get_or_fetch_message_body(&message_id));
        match result {
            Ok(body) => Ok(body),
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
        let result = py.allow_threads(|| self.inner.delete_message(&message_id));
        result.map(|_| true).map_err(|e| core_error_to_pyerr(&e))
    }

    /// Mark message as read/unread on server and in storage without blocking Python GIL.
    fn mark_message_read(&self, py: Python<'_>, message_id: String, is_read: bool) -> PyResult<bool> {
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
