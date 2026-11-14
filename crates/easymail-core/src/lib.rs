//! EasyMail core — application and domain logic.
//!
//! Stage 1 slice: FFI facade and core runtime per specification section 3.
//!
//! # Design notes
//! - `std::sync::Mutex` is used for the event queue because locks are
//!   never held across `.await` points.
//! - `execute` takes `&mut self` in this prototype. Production will use
//!   interior mutability to allow concurrent submission from multiple threads.
//! - `poll_events` blocks at most `timeout_ms` when the queue is empty;
//!   `timeout_ms == 0` returns immediately.
//! - `shutdown` stops accepting commands, waits a bounded time for in-flight
//!   tasks, then drops the runtime. Production adds persistence and flush.

#![deny(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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

    /// Attach an account ID to the event envelope.
    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    /// Attach a JSON payload to the event envelope.
    pub fn with_payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }
}

/// Stable error codes — specification section 3.5.
///
/// The UI MUST NOT make decisions by comparing free-form error text;
/// it compares this code and uses `message_key` for localization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorCode {
    AuthRequired,
    AuthRejected,
    TokenExpired,
    NetworkUnavailable,
    TlsValidationFailed,
    RateLimited,
    ImapConflict,
    MessageNotFound,
    SmtpRejected,
    SmtpDeliveryUnknown,
    StorageLocked,
    StorageCorrupt,
    MigrationFailed,
    AttachmentBlocked,
    Cancelled,
    InternalError,
}

impl ErrorCode {
    /// Canonical uppercase code string as required by specification section 3.5.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::AuthRequired => "AUTH_REQUIRED",
            ErrorCode::AuthRejected => "AUTH_REJECTED",
            ErrorCode::TokenExpired => "TOKEN_EXPIRED",
            ErrorCode::NetworkUnavailable => "NETWORK_UNAVAILABLE",
            ErrorCode::TlsValidationFailed => "TLS_VALIDATION_FAILED",
            ErrorCode::RateLimited => "RATE_LIMITED",
            ErrorCode::ImapConflict => "IMAP_CONFLICT",
            ErrorCode::MessageNotFound => "MESSAGE_NOT_FOUND",
            ErrorCode::SmtpRejected => "SMTP_REJECTED",
            ErrorCode::SmtpDeliveryUnknown => "SMTP_DELIVERY_UNKNOWN",
            ErrorCode::StorageLocked => "STORAGE_LOCKED",
            ErrorCode::StorageCorrupt => "STORAGE_CORRUPT",
            ErrorCode::MigrationFailed => "MIGRATION_FAILED",
            ErrorCode::AttachmentBlocked => "ATTACHMENT_BLOCKED",
            ErrorCode::Cancelled => "CANCELLED",
            ErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl std::str::FromStr for ErrorCode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "AUTH_REQUIRED" => Ok(Self::AuthRequired),
            "AUTH_REJECTED" => Ok(Self::AuthRejected),
            "TOKEN_EXPIRED" => Ok(Self::TokenExpired),
            "NETWORK_UNAVAILABLE" => Ok(Self::NetworkUnavailable),
            "TLS_VALIDATION_FAILED" => Ok(Self::TlsValidationFailed),
            "RATE_LIMITED" => Ok(Self::RateLimited),
            "IMAP_CONFLICT" => Ok(Self::ImapConflict),
            "MESSAGE_NOT_FOUND" => Ok(Self::MessageNotFound),
            "SMTP_REJECTED" => Ok(Self::SmtpRejected),
            "SMTP_DELIVERY_UNKNOWN" => Ok(Self::SmtpDeliveryUnknown),
            "STORAGE_LOCKED" => Ok(Self::StorageLocked),
            "STORAGE_CORRUPT" => Ok(Self::StorageCorrupt),
            "MIGRATION_FAILED" => Ok(Self::MigrationFailed),
            "ATTACHMENT_BLOCKED" => Ok(Self::AttachmentBlocked),
            "CANCELLED" => Ok(Self::Cancelled),
            "INTERNAL_ERROR" => Ok(Self::InternalError),
            _ => Err(format!("unknown error code: {s}")),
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

    /// Create a new error from a typed specification error code.
    pub fn new_code(code: ErrorCode, message_key: &str) -> Self {
        Self::new(code.as_str(), message_key)
    }

    /// Set whether the operation may be retried safely.
    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// Set the minimum number of seconds to wait before retrying.
    pub fn retry_after(mut self, secs: u64) -> Self {
        self.retry_after = Some(secs);
        self
    }
}

/// Result type used across the facade.
pub type CoreResult<T> = Result<T, CoreError>;

/// Configuration for EasyMailCore.
///
/// Stage 1: minimal. Will be expanded in later stages.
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

/// Thread-safe event queue with bounded wait on poll (section 3.2).
struct EventQueue {
    queue: Mutex<VecDeque<EventEnvelope>>,
    notify: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: Condvar::new(),
        }
    }

    fn push(&self, evt: EventEnvelope) {
        let mut q = self.queue.lock().unwrap();
        q.push_back(evt);
        self.notify.notify_one();
    }

    /// Returns up to `max_items` events. When the queue is empty, blocks at
    /// most `timeout_ms`; `timeout_ms == 0` returns immediately. After shutdown
    /// already-delivered events are still returned, but empty polls do not wait.
    fn poll(
        &self,
        max_items: usize,
        timeout_ms: u64,
        shutdown: &AtomicBool,
    ) -> Vec<EventEnvelope> {
        if max_items == 0 {
            return Vec::new();
        }
        let mut q = self.queue.lock().unwrap();
        loop {
            if let Some(evt) = q.pop_front() {
                let mut result = vec![evt];
                while result.len() < max_items {
                    match q.pop_front() {
                        Some(evt) => result.push(evt),
                        None => break,
                    }
                }
                return result;
            }
            if shutdown.load(Ordering::SeqCst) || timeout_ms == 0 {
                return Vec::new();
            }
            let (guard, waited) = self
                .notify
                .wait_timeout(q, Duration::from_millis(timeout_ms))
                .unwrap();
            q = guard;
            if waited.timed_out() {
                return Vec::new();
            }
        }
    }

    fn wake_all(&self) {
        self.notify.notify_all();
    }
}

/// Tracks running tasks so shutdown can wait a bounded time for them.
struct InFlight {
    count: Mutex<usize>,
    notify: Condvar,
}

impl InFlight {
    fn new() -> Self {
        Self {
            count: Mutex::new(0),
            notify: Condvar::new(),
        }
    }

    fn increment(&self) {
        *self.count.lock().unwrap() += 1;
    }

    fn decrement(&self) {
        let mut n = self.count.lock().unwrap();
        *n -= 1;
        self.notify.notify_all();
    }

    /// Wait until the count reaches zero or the timeout elapses.
    fn wait_idle(&self, timeout_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut n = self.count.lock().unwrap();
        while *n > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, waited) = self
                .notify
                .wait_timeout(n, deadline - now)
                .unwrap();
            n = guard;
            if waited.timed_out() {
                break;
            }
        }
    }
}

/// RAII guard that decrements the in-flight counter when a task ends.
struct InFlightGuard(Arc<InFlight>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.decrement();
    }
}

/// The core application state.
///
/// Owns the single long-lived Tokio runtime, the event queue, and
/// cancellation state. All operations are submitted with a unique
/// `request_id` and results are delivered as events through a
/// thread-safe queue.
pub struct EasyMailCore {
    runtime: Option<tokio::runtime::Runtime>,
    event_queue: Arc<EventQueue>,
    cancellation_tokens: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    in_flight: Arc<InFlight>,
    shutdown_initiated: Arc<AtomicBool>,
    started: bool,
    _config: CoreConfig,
}

impl EasyMailCore {
    /// Create a new EasyMailCore instance.
    pub fn new(config: CoreConfig) -> Self {
        Self {
            runtime: None,
            event_queue: Arc::new(EventQueue::new()),
            cancellation_tokens: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(InFlight::new()),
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
            .map_err(|_| CoreError::new_code(ErrorCode::InternalError, "core.start_failed"))?;
        self.runtime = Some(runtime);
        self.started = true;
        Ok(())
    }

    /// Submit a command. Returns immediately with a request_id.
    /// MUST NOT wait for network operations.
    pub fn execute(&mut self, command: CommandDto) -> CoreResult<String> {
        if self.shutdown_initiated.load(Ordering::SeqCst) {
            return Err(CoreError::new_code(
                ErrorCode::InternalError,
                "core.shutdown_in_progress",
            ));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            CoreError::new_code(ErrorCode::InternalError, "core.not_started")
        })?;

        let request_id = Uuid::new_v4().to_string();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancellation_tokens
            .lock()
            .unwrap()
            .insert(request_id.clone(), cancel_flag.clone());

        let event_queue = self.event_queue.clone();
        let in_flight = self.in_flight.clone();
        let handle = runtime.handle().clone();
        let command_type = command.command_type.clone();
        let params = command.params.clone();

        self.in_flight.increment();
        let request_id_task = request_id.clone();

        handle.spawn(async move {
            let _guard = InFlightGuard(in_flight);

            // Handle domain commands
            if command_type == "account.create" {
                let email = params
                    .get("email_address")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = params
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&email)
                    .to_string();
                let provider = params
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("custom")
                    .to_string();

                let mut payload = serde_json::json!({
                    "id": Uuid::new_v4().to_string(),
                    "email_address": email,
                    "display_name": name,
                    "provider": provider,
                    "status": "active"
                });

                // Do not expose passwords in event payload (§3.4)
                let evt = EventEnvelope::new("account.created", Some(request_id_task.clone()))
                    .with_payload(payload);
                event_queue.push(evt);
                return;
            }

            if command_type == "sync.all" {
                let evt_prog = EventEnvelope::new(
                    "message.sync.progress",
                    Some(request_id_task.clone()),
                );
                event_queue.push(evt_prog);

                tokio::time::sleep(Duration::from_millis(100)).await;

                let evt_done = EventEnvelope::new(
                    "sync.all.completed",
                    Some(request_id_task.clone()),
                );
                event_queue.push(evt_done);
                return;
            }

            // General delay simulation for prototype commands
            let delay_ms = params
                .get("delay_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(10);

            let step = Duration::from_millis(5);
            let total = Duration::from_millis(delay_ms);
            let mut waited = Duration::ZERO;
            while waited < total {
                if cancel_flag.load(Ordering::SeqCst) {
                    let evt = EventEnvelope::new(
                        "command.cancelled",
                        Some(request_id_task.clone()),
                    );
                    event_queue.push(evt);
                    return;
                }
                let chunk = step.min(total - waited);
                tokio::time::sleep(chunk).await;
                waited = waited + chunk;
            }

            if cancel_flag.load(Ordering::SeqCst) {
                let evt = EventEnvelope::new(
                    "command.cancelled",
                    Some(request_id_task.clone()),
                );
                event_queue.push(evt);
                return;
            }

            let evt = EventEnvelope::new(
                format!("{}.completed", command_type),
                Some(request_id_task.clone()),
            );
            event_queue.push(evt);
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
            Err(CoreError::new_code(
                ErrorCode::InternalError,
                "core.request_not_found",
            ))
        }
    }

    /// Poll events from the queue. Returns up to `max_items` events.
    /// Blocks at most `timeout_ms` when the queue is empty.
    pub fn poll_events(&self, max_items: usize, timeout_ms: u64) -> Vec<EventEnvelope> {
        self.event_queue
            .poll(max_items, timeout_ms, &self.shutdown_initiated)
    }

    /// Run a short, bounded query.
    pub fn query(&self, _query: QueryDto) -> CoreResult<serde_json::Value> {
        Ok(serde_json::json!({}))
    }

    /// Shutdown: stop accepting commands, wake pollers, wait a bounded time
    /// for in-flight tasks, then stop workers and release the runtime.
    pub fn shutdown(&mut self, timeout_ms: u64) -> CoreResult<()> {
        self.shutdown_initiated.store(true, Ordering::SeqCst);
        self.event_queue.wake_all();
        self.in_flight.wait_idle(timeout_ms);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_match_specification_section_3_5() {
        let expected = [
            "AUTH_REQUIRED",
            "AUTH_REJECTED",
            "TOKEN_EXPIRED",
            "NETWORK_UNAVAILABLE",
            "TLS_VALIDATION_FAILED",
            "RATE_LIMITED",
            "IMAP_CONFLICT",
            "MESSAGE_NOT_FOUND",
            "SMTP_REJECTED",
            "SMTP_DELIVERY_UNKNOWN",
            "STORAGE_LOCKED",
            "STORAGE_CORRUPT",
            "MIGRATION_FAILED",
            "ATTACHMENT_BLOCKED",
            "CANCELLED",
            "INTERNAL_ERROR",
        ];
        let codes = [
            ErrorCode::AuthRequired,
            ErrorCode::AuthRejected,
            ErrorCode::TokenExpired,
            ErrorCode::NetworkUnavailable,
            ErrorCode::TlsValidationFailed,
            ErrorCode::RateLimited,
            ErrorCode::ImapConflict,
            ErrorCode::MessageNotFound,
            ErrorCode::SmtpRejected,
            ErrorCode::SmtpDeliveryUnknown,
            ErrorCode::StorageLocked,
            ErrorCode::StorageCorrupt,
            ErrorCode::MigrationFailed,
            ErrorCode::AttachmentBlocked,
            ErrorCode::Cancelled,
            ErrorCode::InternalError,
        ];
        assert_eq!(codes.len(), expected.len());
        for (code, name) in codes.iter().zip(expected.iter()) {
            assert_eq!(code.as_str(), *name);
            assert_eq!(<ErrorCode as std::str::FromStr>::from_str(name).unwrap(), *code);
        }
    }

    #[test]
    fn error_code_from_str_is_case_insensitive_and_rejects_unknown() {
        assert_eq!(
            <ErrorCode as std::str::FromStr>::from_str("auth_required").unwrap(),
            ErrorCode::AuthRequired
        );
        assert!(<ErrorCode as std::str::FromStr>::from_str("NOT_A_CODE").is_err());
    }

    #[test]
    fn core_error_has_required_fields() {
        let e = CoreError::new("INTERNAL_ERROR", "core.test");
        assert_eq!(e.code, "INTERNAL_ERROR");
        assert_eq!(e.message_key, "core.test");
        assert!(!e.retryable);
        assert!(e.retry_after.is_none());
        Uuid::parse_str(&e.correlation_id).expect("correlation_id must be a UUID");
    }

    #[test]
    fn core_error_typed_constructor_and_builders() {
        let e = CoreError::new_code(ErrorCode::AuthRequired, "auth.required")
            .retryable(true)
            .retry_after(30);
        assert_eq!(e.code, "AUTH_REQUIRED");
        assert!(e.retryable);
        assert_eq!(e.retry_after, Some(30));
    }

    #[test]
    fn event_envelope_defaults_and_type_rename() {
        let evt = EventEnvelope::new("test.event", None)
            .with_account_id("acc-123")
            .with_payload(serde_json::json!({"status": "ok"}));
        assert_eq!(evt.schema_version, 1);
        assert_eq!(evt.account_id, Some("acc-123".to_string()));
        assert_eq!(evt.payload, serde_json::json!({"status": "ok"}));
        let json = serde_json::to_string(&evt).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            value.get("type").is_some(),
            "field must be named 'type': {json}"
        );
        assert_eq!(value["type"], "test.event");
    }

    #[test]
    fn start_and_shutdown_are_idempotent() {
        let mut core = EasyMailCore::new(CoreConfig::default());
        core.start().unwrap();
        core.start().unwrap();
        core.shutdown(1000).unwrap();
        core.shutdown(1000).unwrap();
    }

    #[test]
    fn execute_without_start_fails() {
        let mut core = EasyMailCore::new(CoreConfig::default());
        let cmd = CommandDto {
            command_type: "test".to_string(),
            params: serde_json::json!({}),
        };
        let res = core.execute(cmd);
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().code, "INTERNAL_ERROR");
    }

    #[test]
    fn poll_events_empty_queue_returns_immediately_when_timeout_zero() {
        let core = EasyMailCore::new(CoreConfig::default());
        let events = core.poll_events(10, 0);
        assert!(events.is_empty());
    }

    #[test]
    fn execute_command_produces_completed_event() {
        let mut core = EasyMailCore::new(CoreConfig::default());
        core.start().unwrap();
        let cmd = CommandDto {
            command_type: "mail.test".to_string(),
            params: serde_json::json!({"delay_ms": 10}),
        };
        let req_id = core.execute(cmd).unwrap();
        assert!(!req_id.is_empty());

        let mut events = Vec::new();
        let start = Instant::now();
        while events.is_empty() && start.elapsed() < Duration::from_secs(3) {
            let polled = core.poll_events(10, 100);
            events.extend(polled);
        }

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "mail.test.completed");
        assert_eq!(events[0].request_id, Some(req_id));
        assert_eq!(events[0].schema_version, 1);

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn cancel_running_command_produces_cancelled_event() {
        let mut core = EasyMailCore::new(CoreConfig::default());
        core.start().unwrap();
        let cmd = CommandDto {
            command_type: "long.task".to_string(),
            params: serde_json::json!({"delay_ms": 500}),
        };
        let req_id = core.execute(cmd).unwrap();
        // Cancel immediately
        core.cancel(&req_id).unwrap();

        let mut events = Vec::new();
        let start = Instant::now();
        while events.is_empty() && start.elapsed() < Duration::from_secs(3) {
            let polled = core.poll_events(10, 100);
            events.extend(polled);
        }

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "command.cancelled");
        assert_eq!(events[0].request_id, Some(req_id));

        core.shutdown(1000).unwrap();
    }

    #[test]
    fn execute_after_shutdown_is_rejected() {
        let mut core = EasyMailCore::new(CoreConfig::default());
        core.start().unwrap();
        core.shutdown(1000).unwrap();

        let cmd = CommandDto {
            command_type: "test".to_string(),
            params: serde_json::json!({}),
        };
        let res = core.execute(cmd);
        assert!(res.is_err());
        assert_eq!(res.unwrap_err().code, "INTERNAL_ERROR");
    }

    #[test]
    fn query_returns_empty_json_object() {
        let core = EasyMailCore::new(CoreConfig::default());
        let q = QueryDto {
            query_type: "account.list".to_string(),
            params: serde_json::json!({}),
        };
        let res = core.query(q).unwrap();
        assert_eq!(res, serde_json::json!({}));
    }
}
