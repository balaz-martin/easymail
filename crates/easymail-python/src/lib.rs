//! PyO3 facade for EasyMailCore.
//!
//! Exposes a small, versioned facade for commands, queries, cancellation
//! and events. Transfers DTOs, never internal Rust objects, database handles
//! or wx references.
//!
//! Stage 0 prototype: proves safe event delivery and shutdown.

use easymail_core::{CommandDto, CoreConfig, EasyMailCore, QueryDto};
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
    fn new() -> Self {
        Self {
            inner: EasyMailCore::new(CoreConfig::default()),
        }
    }

    fn start(&mut self) -> PyResult<()> {
        self.inner.start().map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "{}: {}",
                e.code, e.message_key
            ))
        })
    }

    fn execute(&mut self, command_type: String) -> PyResult<String> {
        let cmd = CommandDto::new(command_type);
        self.inner.execute(cmd).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "{}: {}",
                e.code, e.message_key
            ))
        })
    }

    fn cancel(&mut self, request_id: String) -> PyResult<()> {
        self.inner.cancel(&request_id).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "{}: {}",
                e.code, e.message_key
            ))
        })
    }

    fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelopePy> {
        self.inner
            .poll_events(max_items, timeout_ms)
            .into_iter()
            .map(EventEnvelopePy::from)
            .collect()
    }

    fn query(&self, query_type: String) -> PyResult<String> {
        let q = QueryDto::new(query_type);
        let result = self.inner.query(q).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "{}: {}",
                e.code, e.message_key
            ))
        })?;
        Ok(result.to_string())
    }

    fn shutdown(&mut self, timeout_ms: u64) -> PyResult<()> {
        self.inner.shutdown(timeout_ms).map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "{}: {}",
                e.code, e.message_key
            ))
        })
    }
}

/// Python module.
#[pymodule]
fn easymail_python(m: &Bound<'_, pyo3::types::PyModule>) -> PyResult<()> {
    m.add_class::<EasyMailCorePy>()?;
    m.add_class::<EventEnvelopePy>()?;
    Ok(())
}
