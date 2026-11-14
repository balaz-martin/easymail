//! EasyMail core — application and domain logic.
//!
//! Stage 0 prototype: proves safe event delivery and shutdown
//! per specification sections 3.2–3.4.
//!
//! # Design notes
//! - `std::sync::Mutex` is used for the event queue because locks are
//!   never held across `.await` points.
//! - `execute` takes `&mut self` in this prototype. Production will use
//!   interior mutability to allow concurrent submission from multiple threads.
//! - `shutdown` drops the Tokio runtime. Production will need graceful
//!   shutdown with bounded wait for in-flight tasks.
//! - `poll_events` ignores `timeout_ms` in this prototype. Production will
//!   block up to the timeout waiting for events.

#![deny(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod dto;
pub mod logging;
pub use dto::{CommandDto, QueryDto};

/// Event envelope — specification section 3.4.
///
/// Every event contains these fields. Events MUST NOT contain passwords,
/// OAuth tokens, complete message bodies or sensitive raw server responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: u32,
    pub event_id: String,
    pub request_id: Option<String>,
    pub account_id: Option<String>,
    pub occurred_at: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: serde_json::Value,
}

impl EventEnvelope {
    /// Create a new event envelope with schema_version 1.
    pub fn new(event_type: impl Into<String>, request_id: Option<String>) -> Self {
        Self {
            schema_version: 1,
            event_id: Uuid::new_v4().to_string(),
            request_id,
            account_id: None,
            occurred_at: chrono::Utc::now().to_rfc3339(),
            event_type: event_type.into(),
            payload: serde_json::json!({}),
        }
    }
}

/// Error model — specification section 3.5.
///
/// Errors contain a stable `code`, localization key `message_key`,
/// `retryable` flag, optional `retry_after`, `correlation_id`,
/// and safe supplemental parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreError {
    pub code: String,
    pub message_key: String,
    pub retryable: bool,
    pub retry_after: Option<u64>,
    pub correlation_id: String,
}

impl CoreError {
    /// Create a new error with the given code and localization key.
    pub fn new(code: &str, message_key: &str) -> Self {
        Self {
            code: code.to_string(),
            message_key: message_key.to_string(),
            retryable: false,
            retry_after: None,
            correlation_id: Uuid::new_v4().to_string(),
        }
    }
}

/// Result type used across the facade.
pub type CoreResult<T> = Result<T, CoreError>;

/// Configuration for EasyMailCore.
///
/// Stage 0: minimal. Will be expanded in later stages.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Path to the encrypted database.
    pub database_path: String,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            database_path: ":memory:".to_string(),
        }
    }
}

/// The core application state.
///
/// Owns the Tokio runtime, the event queue, and cancellation state.
/// All operations are submitted with a unique `request_id` and results
/// are delivered as events through a thread-safe queue.
pub struct EasyMailCore {
    runtime: Option<tokio::runtime::Runtime>,
    event_queue: Arc<Mutex<VecDeque<EventEnvelope>>>,
    cancellation_tokens: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    shutdown_initiated: Arc<AtomicBool>,
    started: bool,
    _config: CoreConfig,
}

impl EasyMailCore {
    /// Create a new EasyMailCore instance.
    pub fn new(config: CoreConfig) -> Self {
        Self {
            runtime: None,
            event_queue: Arc::new(Mutex::new(VecDeque::new())),
            cancellation_tokens: Arc::new(Mutex::new(HashMap::new())),
            shutdown_initiated: Arc::new(AtomicBool::new(false)),
            started: false,
            _config: config,
        }
    }

    /// Create the Tokio runtime. Must be called before execute.
    pub fn start(&mut self) -> CoreResult<()> {
        if self.started {
            return Ok(());
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|_| CoreError::new("INTERNAL_ERROR", "core.start_failed"))?;
        self.runtime = Some(runtime);
        self.started = true;
        Ok(())
    }

    /// Submit a command. Returns immediately with a request_id.
    /// MUST NOT wait for network operations.
    pub fn execute(&mut self, command: CommandDto) -> CoreResult<String> {
        if self.shutdown_initiated.load(Ordering::SeqCst) {
            return Err(CoreError::new(
                "INTERNAL_ERROR",
                "core.shutdown_in_progress",
            ));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            CoreError::new("INTERNAL_ERROR", "core.not_started")
        })?;

        let request_id = Uuid::new_v4().to_string();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancellation_tokens
            .lock()
            .unwrap()
            .insert(request_id.clone(), cancel_flag.clone());

        let event_queue = self.event_queue.clone();
        let handle = runtime.handle().clone();
        let command_type = command.command_type.clone();
        // Clone request_id for use inside the spawned task, so the
        // original can still be returned to the caller below.
        let request_id_task = request_id.clone();

        handle.spawn(async move {
            // Simulate async work. In production this would be IMAP/SMTP/etc.
            tokio::time::sleep(Duration::from_millis(10)).await;

            if cancel_flag.load(Ordering::SeqCst) {
                let evt = EventEnvelope::new(
                    "command.cancelled",
                    Some(request_id_task.clone()),
                );
                let _ = event_queue.lock().unwrap().push_back(evt);
                return;
            }

            let evt = EventEnvelope::new(
                format!("{}.completed", command_type),
                Some(request_id_task.clone()),
            );
            let _ = event_queue.lock().unwrap().push_back(evt);
        });

        Ok(request_id)
    }

    /// Cancel a running operation by request_id.
    pub fn cancel(&mut self, request_id: &str) -> CoreResult<()> {
        let tokens = self.cancellation_tokens.lock().unwrap();
        if let Some(flag) = tokens.get(request_id) {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        } else {
            Err(CoreError::new(
                "INTERNAL_ERROR",
                "core.request_not_found",
            ))
        }
    }

    /// Poll events from the queue. Returns up to `max_items` events.
    ///
    /// Note: `timeout_ms` is accepted for interface compatibility but
    /// ignored in this prototype. Production will block up to the timeout.
    pub fn poll_events(&self, max_items: usize, _timeout_ms: u64) -> Vec<EventEnvelope> {
        let mut queue = self.event_queue.lock().unwrap();
        let mut result = Vec::new();
        for _ in 0..max_items {
            if let Some(evt) = queue.pop_front() {
                result.push(evt);
            } else {
                break;
            }
        }
        result
    }

    /// Run a short, bounded query.
    ///
    /// Note: returns empty result in this prototype.
    pub fn query(&self, _query: QueryDto) -> CoreResult<serde_json::Value> {
        Ok(serde_json::json!({}))
    }

    /// Shutdown: stop accepting commands, persist state, close connections,
    /// flush DB, stop workers within bounded time.
    ///
    /// Note: this prototype drops the runtime. Production will need
    /// graceful shutdown with bounded wait for in-flight tasks.
    pub fn shutdown(&mut self, _timeout_ms: u64) -> CoreResult<()> {
        self.shutdown_initiated.store(true, Ordering::SeqCst);

        if let Some(rt) = self.runtime.take() {
            drop(rt);
        }

        self.cancellation_tokens.lock().unwrap().clear();
        self.started = false;

        Ok(())
    }
}

impl Default for EasyMailCore {
    fn default() -> Self {
        Self::new(CoreConfig::default())
    }
}
